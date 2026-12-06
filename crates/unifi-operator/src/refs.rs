//! Cross-resource references and desired/observed comparison, both on JSON values so one
//! implementation serves every kind.
//!
//! The `Spec*` types generated in `unifi-api` carry `…Ref`/`…Refs` fields next to the API's
//! `…Id`/`…Ids` fields. [`resolve_refs`] replaces each reference with the referenced
//! resource's console id, producing JSON the API's own type accepts.

use std::future::Future;

use serde_json::{Map, Value};

use crate::reconcile::Error;

/// Kinds a reference field can point at, derived from the field's name. Displays as the
/// Kubernetes kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, strum::Display)]
pub enum RefKind {
    Network,
    FirewallZone,
    FirewallPolicy,
    TrafficMatchingList,
    AclRule,
}

/// Which kind a `…Ref(s)` key refers to. `zoneRef` and `sourceFirewallZoneRef` are zones,
/// `networkRefs` and `bridgingNetworkRefs` networks, `afterSystemDefinedRefs` (a firewall
/// policy ordering list) policies, `orderedAclRuleRefs` ACL rules.
pub fn kind_for(key: &str) -> Option<RefKind> {
    let k = key.to_ascii_lowercase();
    if k.contains("trafficmatchinglist") {
        Some(RefKind::TrafficMatchingList)
    } else if k.contains("aclrule") {
        Some(RefKind::AclRule)
    } else if k.contains("firewallpolicy") || k.contains("systemdefined") {
        Some(RefKind::FirewallPolicy)
    } else if k.contains("zone") {
        Some(RefKind::FirewallZone)
    } else if k.contains("network") {
        Some(RefKind::Network)
    } else {
        None
    }
}

/// Looks up the console id of a referenced resource.
pub trait Resolver: Sync {
    fn resolve(
        &self,
        kind: RefKind,
        name: &str,
    ) -> impl Future<Output = Result<Option<String>, Error>> + Send;
}

struct Pending {
    pointer: String,
    key: String,
    kind: RefKind,
    names: Vec<String>,
    plural: bool,
}

/// Replace every `…Ref`/`…Refs` field under `value` with the referenced ids.
pub async fn resolve_refs(value: &mut Value, resolver: &impl Resolver) -> Result<(), Error> {
    let mut pending = Vec::new();
    collect(value, String::new(), &mut pending)?;
    for p in pending {
        let mut ids = Vec::with_capacity(p.names.len());
        for name in &p.names {
            match resolver.resolve(p.kind, name).await? {
                Some(id) => ids.push(id),
                None => {
                    return Err(Error::UnresolvedRef {
                        kind: p.kind,
                        name: name.clone(),
                    });
                }
            }
        }
        let object = value
            .pointer_mut(&p.pointer)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| Error::Invalid(format!("reference parent {} vanished", p.pointer)))?;
        object.remove(&p.key);
        let base = p
            .key
            .trim_end_matches(if p.plural { "Refs" } else { "Ref" });
        if p.plural {
            let target = plural_target(object, base);
            let list = object
                .entry(target)
                .or_insert_with(|| Value::Array(Vec::new()));
            let Value::Array(items) = list else {
                return Err(Error::Invalid(format!("{base}Ids is not a list")));
            };
            for id in ids {
                if !items.iter().any(|v| v.as_str() == Some(&id)) {
                    items.push(Value::String(id));
                }
            }
        } else {
            object.insert(format!("{base}Id"), Value::String(ids.remove(0)));
        }
    }
    Ok(())
}

/// Every `(kind, name)` referenced under `value`, for finding dependents of a resource.
pub fn references(value: &Value) -> Vec<(RefKind, String)> {
    let mut pending = Vec::new();
    // Malformed references are reported by `resolve_refs`; here they just do not count.
    if collect(value, String::new(), &mut pending).is_err() {
        return Vec::new();
    }
    pending
        .into_iter()
        .flat_map(|p| p.names.into_iter().map(move |n| (p.kind, n)))
        .collect()
}

/// Id list a plural reference feeds: `fooIds` when the object has it (or has neither), else
/// `foo` for lists that already carry ids in their own name (`afterSystemDefined`).
fn plural_target(object: &Map<String, Value>, base: &str) -> String {
    let with_suffix = format!("{base}Ids");
    if object.contains_key(&with_suffix) || !object.contains_key(base) {
        with_suffix
    } else {
        base.to_string()
    }
}

fn collect(value: &Value, pointer: String, out: &mut Vec<Pending>) -> Result<(), Error> {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                let child = child_pointer(&pointer, key);
                if (key.ends_with("Refs") || key.ends_with("Ref"))
                    && let Some(kind) = kind_for(key)
                {
                    let plural = key.ends_with("Refs");
                    let names = ref_names(v, plural)
                        .ok_or_else(|| Error::Invalid(format!("{key}: expected {{name}}")))?;
                    if !names.is_empty() {
                        out.push(Pending {
                            pointer: pointer.clone(),
                            key: key.clone(),
                            kind,
                            names,
                            plural,
                        });
                    }
                    continue;
                }
                collect(v, child, out)?;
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

/// JSON pointer of `key` under `pointer`.
pub(crate) fn child_pointer(pointer: &str, key: &str) -> String {
    format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"))
}

fn ref_names(v: &Value, plural: bool) -> Option<Vec<String>> {
    let name_of = |r: &Value| r.get("name").and_then(Value::as_str).map(str::to_owned);
    match (plural, v) {
        (_, Value::Null) => Some(vec![]),
        (true, Value::Array(items)) => items.iter().map(name_of).collect(),
        (false, Value::Object(_)) => name_of(v).map(|n| vec![n]),
        _ => None,
    }
}

/// Paths at which `observed` does not match `desired`. Only fields present in `desired` are
/// compared, so server-managed fields in the observed object (ids, metadata, counters) never
/// count as drift. Lists are compared in order except the [`UNORDERED_LISTS`], which the console
/// stores in an order of its own.
pub fn diff(desired: &Value, observed: &Value) -> Vec<String> {
    let mut out = Vec::new();
    diff_into(desired, observed, String::new(), &mut out);
    out
}

/// Scalar lists whose order carries no meaning and is not kept by the console: a WiFi
/// broadcast's bands come back as `[5.0, 2.4]` whatever was sent, and a zone's networks are a
/// set. Compared as multisets so a reordering is not drift (which, with Update allowed, would
/// be re-sent on every reconcile and never converge).
const UNORDERED_LISTS: &[&str] = &["broadcastingFrequenciesGHz", "networkIds"];

/// The field name a path ends in: `a.b[2].c` is `c`, `a.b` is `b`.
fn last_key(path: &str) -> &str {
    let segment = path.rsplit('.').next().unwrap_or(path);
    segment.split('[').next().unwrap_or(segment)
}

/// Whether two scalar lists hold the same values, order aside. Numbers compare as f64 like the
/// positional case, so `5` and `5.0` are the same value.
fn same_multiset(a: &[Value], b: &[Value]) -> bool {
    fn key(v: &Value) -> String {
        match v {
            Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |f| f.to_string()),
            other => other.to_string(),
        }
    }
    let mut a: Vec<String> = a.iter().map(key).collect();
    let mut b: Vec<String> = b.iter().map(key).collect();
    a.sort();
    b.sort();
    a == b
}

fn diff_into(desired: &Value, observed: &Value, path: String, out: &mut Vec<String>) {
    match (desired, observed) {
        (Value::Object(d), Value::Object(o)) => {
            for (k, dv) in d {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match o.get(k) {
                    Some(ov) => diff_into(dv, ov, p, out),
                    None if dv.is_null() => {}
                    None => out.push(p),
                }
            }
        }
        (Value::Array(d), Value::Array(o)) => {
            if d.len() != o.len() {
                out.push(format!("{path}[len {} != {}]", d.len(), o.len()));
                return;
            }
            let scalars = d.iter().chain(o).all(|v| !v.is_object() && !v.is_array());
            if scalars && UNORDERED_LISTS.contains(&last_key(&path)) {
                if !same_multiset(d, o) {
                    out.push(path);
                }
                return;
            }
            for (i, (dv, ov)) in d.iter().zip(o).enumerate() {
                diff_into(dv, ov, format!("{path}[{i}]"), out);
            }
        }
        (Value::Number(d), Value::Number(o)) => {
            if d.as_f64() != o.as_f64() {
                out.push(path);
            }
        }
        (d, o) => {
            if d != o {
                out.push(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Table(Vec<(RefKind, &'static str, &'static str)>);
    impl Resolver for Table {
        async fn resolve(&self, kind: RefKind, name: &str) -> Result<Option<String>, Error> {
            Ok(self
                .0
                .iter()
                .find(|(k, n, _)| *k == kind && *n == name)
                .map(|(_, _, id)| id.to_string()))
        }
    }

    #[test]
    fn kinds_from_key_names() {
        assert_eq!(kind_for("zoneRef"), Some(RefKind::FirewallZone));
        assert_eq!(
            kind_for("sourceFirewallZoneRef"),
            Some(RefKind::FirewallZone)
        );
        assert_eq!(kind_for("networkRefs"), Some(RefKind::Network));
        assert_eq!(kind_for("bridgingNetworkRefs"), Some(RefKind::Network));
        assert_eq!(
            kind_for("afterSystemDefinedRefs"),
            Some(RefKind::FirewallPolicy)
        );
        assert_eq!(
            kind_for("trafficMatchingListRef"),
            Some(RefKind::TrafficMatchingList)
        );
        assert_eq!(kind_for("orderedAclRuleRefs"), Some(RefKind::AclRule));
        assert_eq!(kind_for("deviceRef"), None);
    }

    #[tokio::test]
    async fn resolves_singular_plural_and_nested() {
        let table = Table(vec![
            (RefKind::FirewallZone, "iot", "z1"),
            (RefKind::Network, "lan", "n1"),
            (RefKind::Network, "iot", "n2"),
            (RefKind::FirewallPolicy, "allow-dns", "p1"),
        ]);
        let mut v = json!({
            "name": "x",
            "networkIds": ["n0"],
            "networkRefs": [{"name": "lan"}, {"name": "iot"}],
            "source": {"zoneRef": {"name": "iot"}},
            "orderedFirewallPolicyIds": {
                "afterSystemDefined": [],
                "afterSystemDefinedRefs": [{"name": "allow-dns"}],
                "beforeSystemDefined": [], "beforeSystemDefinedRefs": []
            }
        });
        resolve_refs(&mut v, &table).await.unwrap();
        assert_eq!(
            v,
            json!({
                "name": "x",
                "networkIds": ["n0", "n1", "n2"],
                "source": {"zoneId": "z1"},
                "orderedFirewallPolicyIds": {
                    "afterSystemDefined": ["p1"],
                    "beforeSystemDefined": [], "beforeSystemDefinedRefs": []
                }
            })
        );
    }

    #[tokio::test]
    async fn unresolved_reference_is_an_error() {
        let mut v = json!({"zoneRef": {"name": "missing"}});
        let err = resolve_refs(&mut v, &Table(vec![])).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "FirewallZone \"missing\" not found or has no external name yet"
        );
        assert!(
            matches!(err, Error::UnresolvedRef { kind: RefKind::FirewallZone, name } if name == "missing")
        );
    }

    #[test]
    fn diff_reports_only_desired_fields() {
        let desired =
            json!({"name": "a", "enabled": true, "ids": [1, 2], "nested": {"x": 1}, "opt": null});
        let observed = json!({"id": "server", "name": "b", "enabled": true, "ids": [1, 3], "nested": {"x": 1.0, "y": 2}});
        assert_eq!(diff(&desired, &observed), vec!["ids[1]", "name"]);
        assert!(diff(&desired, &desired).is_empty());
        assert_eq!(
            diff(&json!({"l": [1]}), &json!({"l": []})),
            vec!["l[len 1 != 0]"]
        );
    }

    #[test]
    fn unordered_lists_are_compared_as_sets() {
        let desired = json!({"broadcastingFrequenciesGHz": [2.4, 5.0], "networkIds": ["a", "b"]});
        let observed = json!({"broadcastingFrequenciesGHz": [5, 2.4], "networkIds": ["b", "a"]});
        assert!(diff(&desired, &observed).is_empty());
        let observed = json!({"broadcastingFrequenciesGHz": [6.0, 2.4], "networkIds": ["b", "b"]});
        assert_eq!(
            diff(&desired, &observed),
            vec!["broadcastingFrequenciesGHz", "networkIds"]
        );
        // Nested under a path, still by field name; other lists stay positional.
        assert!(
            diff(
                &json!({"source": {"networkIds": ["a", "b"]}, "orderedIds": ["a", "b"]}),
                &json!({"source": {"networkIds": ["b", "a"]}, "orderedIds": ["a", "b"]}),
            )
            .is_empty()
        );
        assert_eq!(
            diff(
                &json!({"orderedIds": ["a", "b"]}),
                &json!({"orderedIds": ["b", "a"]})
            ),
            vec!["orderedIds[0]", "orderedIds[1]"]
        );
        assert_eq!(last_key("a.b[2].c"), "c");
        assert_eq!(last_key("networkIds"), "networkIds");
    }
}
