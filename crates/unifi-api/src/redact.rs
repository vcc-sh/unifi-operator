//! Secret-valued strings: the [`Secret`] type the generated types carry, and redaction of
//! secrets in exported JSON.

use expunge::Expunge;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use zeroize::Zeroizing;

/// Replacement written in place of a secret.
pub const REDACTED: &str = "<redacted>";

/// A secret-valued string of the API document: a WiFi passphrase, a pre-shared key, a hotspot
/// guest's WiFi password. `build.rs` gives every such property this type, so an operation or a
/// generated type can derive `Debug` without being able to print the value.
///
/// `Debug` prints `<expunged>`, as [`ApiKey`](crate::ApiKey) does; serde reads and writes the
/// plain value, since the wire and the files `unifictl` writes with `--include-secrets` need it;
/// [`Expunge::expunge`] replaces the value with [`REDACTED`], what an export writes in its place;
/// the memory is zeroized on drop. Reading the value is a deliberate [`Secret::expose`].
#[derive(Clone, Expunge)]
pub struct Secret(#[expunge(as = Zeroizing::new(REDACTED.to_string()))] Zeroizing<String>);

impl Secret {
    /// Wrap a value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// The value itself. Every caller is a hand-off to where the secret must go: a request
    /// body, a Secret manifest the user asked for; never a log or a message.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(feature = "schemars")]
impl schemars::JsonSchema for Secret {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Secret".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({ "type": "string", "format": "password" })
    }
}

/// Whether a JSON key names a secret. Matches the key names the Network API uses for
/// WiFi passphrases, pre-shared keys and RADIUS shared secrets, plus the generic spellings.
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("passphrase")
        || k.contains("password")
        || k.contains("secret")
        || k.contains("presharedkey")
        || k == "psk"
}

/// Replace every string under a secret key with [`REDACTED`], zeroizing the memory it occupied.
/// Returns how many were replaced.
pub fn redact(value: &mut Value) -> usize {
    match value {
        Value::Object(map) => {
            let mut n = 0;
            for (key, v) in map.iter_mut() {
                if is_secret_key(key) && v.is_string() {
                    if let Value::String(s) = std::mem::replace(v, Value::String(REDACTED.into())) {
                        drop(Zeroizing::new(s));
                    }
                    n += 1;
                } else {
                    n += redact(v);
                }
            }
            n
        }
        Value::Array(items) => items.iter_mut().map(redact).sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn redacts_nested_and_listed_secrets() {
        let mut v = json!({
            "name": "guest",
            "securityConfiguration": {
                "passphrase": "hunter2",
                "presharedKeys": [{"password": "a", "networkId": "x"}],
                "radiusConfiguration": {"authenticationServers": [{"secret": "s"}]}
            }
        });
        assert_eq!(redact(&mut v), 3);
        assert_eq!(v["name"], "guest");
        assert_eq!(v["securityConfiguration"]["passphrase"], REDACTED);
        assert_eq!(
            v["securityConfiguration"]["presharedKeys"][0]["password"],
            REDACTED
        );
        assert_eq!(
            v["securityConfiguration"]["presharedKeys"][0]["networkId"],
            "x"
        );
        assert_eq!(
            v["securityConfiguration"]["radiusConfiguration"]["authenticationServers"][0]["secret"],
            REDACTED
        );
    }

    #[test]
    fn secret_debug_prints_the_marker_not_the_value() {
        let shown = format!("{:?}", Secret::new("hunter2"));
        assert_eq!(shown, "<expunged>");
    }

    #[test]
    fn secret_is_plain_on_the_wire() {
        let secret: Secret = serde_json::from_str("\"hunter2\"").unwrap();
        assert_eq!(secret.expose(), "hunter2");
        assert_eq!(serde_json::to_string(&secret).unwrap(), "\"hunter2\"");
    }

    #[test]
    fn expunging_a_secret_replaces_the_value() {
        use expunge::Expunge;
        assert_eq!(Secret::new("hunter2").expunge().expose(), REDACTED);
    }

    #[test]
    fn leaves_non_string_values_under_secret_keys() {
        let mut v = json!({"passwordRequired": true});
        assert_eq!(redact(&mut v), 0);
        assert_eq!(v["passwordRequired"], true);
    }
}
