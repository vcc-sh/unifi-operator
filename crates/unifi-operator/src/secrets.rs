//! `…SecretRef` fields: secrets read from Kubernetes Secrets at reconcile time.
//!
//! The `Spec*` types carry a `…SecretRef` next to every secret-valued API field (`passphrase`
//! and `passphraseSecretRef`). [`resolve_secret_refs`] reads each referenced Secret and puts
//! the value where the API expects it, so the custom resource never holds the secret. From then
//! on the desired state lives in a [`Sensitive`] guard that redacts on `Debug` and zeroizes on
//! drop.

use std::{fmt, future::Future, ops::Deref};

use expunge::Expunge;
use k8s_openapi::api::core::v1::Secret;
use kube::Api;
use serde_json::Value;
use unifi_api::redact;
use zeroize::Zeroizing;

use crate::{reconcile::Error, refs::child_pointer};

const SUFFIX: &str = "SecretRef";

/// A value read from a Secret. `Debug` prints `<expunged>` and the memory is zeroized on drop.
#[derive(Clone, Expunge)]
pub struct SecretValue(#[expunge(as = Zeroizing::new("<expunged>".to_string()))] Zeroizing<String>);

impl SecretValue {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// The value itself. Every caller is a deliberate hand-off to where the secret must go
    /// (a request body, a Secret manifest the user asked for); never a log or a message.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Moves the value out so that exactly one copy exists.
    fn into_string(mut self) -> String {
        std::mem::take(&mut *self.0)
    }
}

/// Writes the plain value: this is how a secret reaches a Secret manifest the user asked for.
/// Nothing else formats a [`SecretValue`]; there is deliberately no `Debug` or `Display`.
impl serde::Serialize for SecretValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

/// Reads one key of a Secret.
pub trait SecretResolver: Sync {
    fn secret_value(
        &self,
        name: &str,
        key: &str,
    ) -> impl Future<Output = Result<Option<SecretValue>, Error>> + Send;
}

struct Pending {
    pointer: String,
    field: String,
    name: String,
    key: String,
}

/// Replace every `…SecretRef` under `value` with the Secret's value, under the field's own name
/// (`passphraseSecretRef` becomes `passphrase`). Wrap the result in a [`Sensitive`].
pub async fn resolve_secret_refs(
    value: &mut Value,
    resolver: &impl SecretResolver,
) -> Result<(), Error> {
    let mut pending = Vec::new();
    collect(value, String::new(), &mut pending)?;
    for p in pending {
        let secret = resolver
            .secret_value(&p.name, &p.key)
            .await?
            .ok_or_else(|| Error::UnresolvedSecret {
                name: p.name.clone(),
                key: p.key.clone(),
            })?;
        let object = value
            .pointer_mut(&p.pointer)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| Error::Invalid(format!("secret parent {} vanished", p.pointer)))?;
        object.remove(&p.field);
        let base = p.field.trim_end_matches(SUFFIX);
        object.insert(base.to_string(), Value::String(secret.into_string()));
    }
    Ok(())
}

fn collect(value: &Value, pointer: String, out: &mut Vec<Pending>) -> Result<(), Error> {
    match value {
        Value::Object(map) => {
            for (field, v) in map {
                if field.ends_with(SUFFIX) && field.len() > SUFFIX.len() {
                    if v.is_null() {
                        continue;
                    }
                    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
                    let (Some(name), Some(key)) = (text("name"), text("key")) else {
                        return Err(Error::Invalid(format!("{field}: expected {{name, key}}")));
                    };
                    out.push(Pending {
                        pointer: pointer.clone(),
                        field: field.clone(),
                        name,
                        key,
                    });
                    continue;
                }
                collect(v, child_pointer(&pointer, field), out)?;
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                collect(v, format!("{pointer}/{i}"), out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Reads Secrets in one namespace.
pub struct KubeSecretResolver {
    api: Api<Secret>,
}

impl KubeSecretResolver {
    pub fn new(kube: kube::Client, namespace: &str) -> Self {
        Self {
            api: Api::namespaced(kube, namespace),
        }
    }
}

impl SecretResolver for KubeSecretResolver {
    async fn secret_value(&self, name: &str, key: &str) -> Result<Option<SecretValue>, Error> {
        let Some(mut secret) = self.api.get_opt(name).await? else {
            return Ok(None);
        };
        let Some(mut data) = secret.data.take() else {
            return Ok(None);
        };
        let wanted = data.remove(key);
        // The other keys were fetched along with the one asked for; wipe them too.
        for other in data.values_mut() {
            drop(Zeroizing::new(std::mem::take(&mut other.0)));
        }
        let Some(bytes) = wanted else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes.0)
            .map_err(|_| Error::Invalid(format!("Secret {name:?} key {key:?} is not UTF-8")))?;
        Ok(Some(SecretValue::new(text)))
    }
}

/// Desired state once secrets are filled in. Derefs to the JSON, prints redacted, and zeroizes
/// every secret field when dropped. [`Sensitive::to_value`] hands out an unguarded copy for a
/// request body: the generated API types and the request bytes cannot zeroize, the same limit
/// the API key has once it is a header value.
pub struct Sensitive(Value);

impl Sensitive {
    pub fn new(value: Value) -> Self {
        Self(value)
    }

    pub fn to_value(&self) -> Value {
        self.0.clone()
    }
}

impl Deref for Sensitive {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.0
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = self.0.clone();
        redact::redact(&mut shown);
        fmt::Debug::fmt(&shown, f)
    }
}

impl Drop for Sensitive {
    fn drop(&mut self) {
        redact::redact(&mut self.0);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Table(Vec<(&'static str, &'static str, &'static str)>);
    impl SecretResolver for Table {
        async fn secret_value(&self, name: &str, key: &str) -> Result<Option<SecretValue>, Error> {
            Ok(self
                .0
                .iter()
                .find(|(n, k, _)| *n == name && *k == key)
                .map(|(_, _, v)| SecretValue::new(v.to_string())))
        }
    }

    #[tokio::test]
    async fn resolves_top_level_and_nested_in_lists() {
        let table = Table(vec![
            ("wifi", "home", "hunter2"),
            ("wifi", "iot", "hunter3"),
        ]);
        let mut v = json!({
            "name": "Home",
            "securityConfiguration": {
                "type": "WPA2_WPA3_PERSONAL",
                "passphraseSecretRef": {"name": "wifi", "key": "home"},
                "presharedKeys": [
                    {"network": {"type": "NATIVE"}, "passphraseSecretRef": {"name": "wifi", "key": "iot"}},
                    {"network": {"type": "NATIVE"}, "passphrase": "plain", "passphraseSecretRef": null}
                ]
            }
        });
        resolve_secret_refs(&mut v, &table).await.unwrap();
        assert_eq!(
            v,
            json!({
                "name": "Home",
                "securityConfiguration": {
                    "type": "WPA2_WPA3_PERSONAL",
                    "passphrase": "hunter2",
                    "presharedKeys": [
                        {"network": {"type": "NATIVE"}, "passphrase": "hunter3"},
                        {"network": {"type": "NATIVE"}, "passphrase": "plain", "passphraseSecretRef": null}
                    ]
                }
            })
        );
    }

    #[tokio::test]
    async fn missing_secret_or_key_is_an_error() {
        let table = Table(vec![("wifi", "home", "hunter2")]);
        let mut v = json!({"passphraseSecretRef": {"name": "wifi", "key": "guest"}});
        let err = resolve_secret_refs(&mut v, &table).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "Secret \"wifi\" not found or has no key \"guest\""
        );
        assert!(
            matches!(err, Error::UnresolvedSecret { name, key } if name == "wifi" && key == "guest")
        );

        let mut v = json!({"passphraseSecretRef": {"name": "wifi"}});
        let err = resolve_secret_refs(&mut v, &table).await.unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
    }

    #[test]
    fn generated_spec_types_carry_the_secret_reference() {
        use unifi_api::types::SpecWifiSecurityConfigurationDetailObject as Security;
        let spec: Security = serde_json::from_value(json!({
            "type": "WPA2_WPA3_PERSONAL",
            "passphraseSecretRef": {"name": "wifi", "key": "home"}
        }))
        .unwrap();
        let back = serde_json::to_value(&spec).unwrap();
        assert_eq!(back["passphraseSecretRef"]["key"], "home");
        assert!(back.get("passphrase").is_none_or(Value::is_null), "{back}");
    }

    #[test]
    fn sensitive_prints_redacted_and_values_are_expunged() {
        let guarded = Sensitive::new(
            json!({"name": "Home", "securityConfiguration": {"passphrase": "hunter2"}}),
        );
        let shown = format!("{guarded:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains(redact::REDACTED), "{shown}");
        assert_eq!(guarded["securityConfiguration"]["passphrase"], "hunter2");
        assert_eq!(guarded.to_value()["name"], "Home");

        assert_eq!(
            format!("{:?}", SecretValue::new("hunter2".into())),
            "<expunged>"
        );
        assert_eq!(SecretValue::new("hunter2".into()).into_string(), "hunter2");
    }
}
