//! Turn a `unifictl export` directory into custom resources that adopt the console's objects.
//!
//! Each exported object becomes one resource of the matching kind, named after its export file,
//! with the `crossplane.io/external-name` annotation set to the console id so the operator
//! adopts by id. Fields holding ids of other exported objects become `…Ref`/`…Refs` fields
//! naming those resources; secret-valued fields become `…SecretRef`s into one Secret, whose
//! values are collected when the export carried them. Every resource is validated through the
//! kind's own types before it is returned.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};
use unifi_api::redact::{REDACTED, is_secret_key, redact};
use uuid::Uuid;

use crate::{
    annotations,
    crd::ManagementPolicies,
    kinds::{
        AclRule, AclRuleOrdering, DnsPolicy, FirewallPolicy, FirewallPolicyOrdering, FirewallZone,
        Network, TrafficMatchingList, WifiBroadcast,
    },
    reconcile::External,
    refs::{RefKind, kind_for},
    secrets::SecretValue,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: not YAML: {source}")]
    Yaml {
        path: PathBuf,
        #[source]
        source: serde_yaml_ng::Error,
    },
    #[error("{path}: not a valid {kind}: {source}")]
    Invalid {
        path: PathBuf,
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path}: has no console id")]
    NoExternalName { path: PathBuf },
}

/// How the resources are shaped.
#[derive(Clone, Debug)]
pub struct Options {
    /// `metadata.namespace`, or none to leave it to the applier.
    pub namespace: Option<String>,
    /// `spec.providerConfigRef.name`, or none for the default.
    pub provider_config: Option<String>,
    pub policies: ManagementPolicies,
    /// Kinds whose console-made objects (`metadata.origin` other than `USER_DEFINED`:
    /// system-defined and derived) are imported as well. Other kinds import only what the user
    /// made. The built-in zones and the default network are the usual case: once they are
    /// resources, whatever points at them references them by name instead of by id.
    pub include_system: BTreeSet<Kind>,
    /// Secret every `…SecretRef` points at.
    pub secret_name: String,
}

/// One resource, ready to write.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// The export file it came from.
    pub source: PathBuf,
    /// Manifest file the resource belongs in, one per collection (`firewall-zones.yaml`).
    pub file: &'static str,
    pub kind: &'static str,
    pub manifest: Value,
}

/// Values for the Secret the `…SecretRef`s point at: expunged from any debug output, zeroized
/// when dropped.
pub type SecretData = BTreeMap<String, SecretValue>;

#[derive(Default)]
pub struct Import {
    pub resources: Vec<Imported>,
    /// Secret data collected from an export made with secrets included, keyed as the
    /// `…SecretRef`s expect. Empty for a redacted export.
    pub secrets: SecretData,
    /// Export files left out, with the reason.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Secret values never reach a log or a panic message, only their count.
impl std::fmt::Debug for Import {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Import")
            .field("resources", &self.resources)
            .field("secrets", &format_args!("<{} values>", self.secrets.len()))
            .field("skipped", &self.skipped)
            .finish()
    }
}

/// Export sub-directories as `unifictl export` writes them, the kind each holds and the
/// manifest file its resources go to.
const COLLECTIONS: &[(&str, Kind, &str)] = &[
    ("networks", Kind::Network, "networks.yaml"),
    ("wifi", Kind::WifiBroadcast, "wifi.yaml"),
    ("firewall/zones", Kind::FirewallZone, "firewall-zones.yaml"),
    (
        "firewall/policies",
        Kind::FirewallPolicy,
        "firewall-policies.yaml",
    ),
    (
        "firewall/ordering",
        Kind::FirewallPolicyOrdering,
        "firewall-ordering.yaml",
    ),
    ("dns", Kind::DnsPolicy, "dns.yaml"),
    ("acl/rules", Kind::AclRule, "acl-rules.yaml"),
    (
        "traffic-matching-lists",
        Kind::TrafficMatchingList,
        "traffic-matching-lists.yaml",
    ),
];
/// The one ordering object of a site, exported as a single file.
const ACL_ORDERING: (&str, &str) = ("acl/ordering.yaml", "acl-ordering.yaml");

/// A resource kind the import produces; the CLI name is the kebab-case of the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum, strum::Display)]
#[strum(serialize_all = "kebab-case")]
pub enum Kind {
    Network,
    WifiBroadcast,
    FirewallZone,
    FirewallPolicy,
    FirewallPolicyOrdering,
    DnsPolicy,
    AclRule,
    AclRuleOrdering,
    TrafficMatchingList,
}

impl Kind {
    /// What a reference to one of these resolves to, for kinds other resources can reference.
    fn referenced_as(self) -> Option<RefKind> {
        match self {
            Kind::Network => Some(RefKind::Network),
            Kind::FirewallZone => Some(RefKind::FirewallZone),
            Kind::FirewallPolicy => Some(RefKind::FirewallPolicy),
            Kind::TrafficMatchingList => Some(RefKind::TrafficMatchingList),
            Kind::AclRule => Some(RefKind::AclRule),
            Kind::WifiBroadcast
            | Kind::FirewallPolicyOrdering
            | Kind::DnsPolicy
            | Kind::AclRuleOrdering => None,
        }
    }
}

struct Exported {
    path: PathBuf,
    stem: String,
    kind: Kind,
    file: &'static str,
    value: Value,
}

/// Convert everything under `export_dir` (one site's directory).
pub fn import(export_dir: &Path, options: &Options) -> Result<Import, Error> {
    let mut out = Import::default();
    let mut objects = Vec::new();
    for (dir, kind, file) in COLLECTIONS {
        let dir_path = export_dir.join(dir);
        let Ok(entries) = fs::read_dir(&dir_path) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
            .collect();
        paths.sort();
        for path in paths {
            let value = load(&path)?;
            if !options.include_system.contains(kind)
                && let Some(origin) = origin(&value)
                && origin != "USER_DEFINED"
            {
                out.skipped.push((
                    path,
                    format!("{origin}: not user-defined; pass --include-system {kind}"),
                ));
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            objects.push(Exported {
                path,
                stem,
                kind: *kind,
                file,
                value,
            });
        }
    }
    let acl_ordering = export_dir.join(ACL_ORDERING.0);
    if acl_ordering.is_file() {
        objects.push(Exported {
            value: load(&acl_ordering)?,
            path: acl_ordering,
            stem: "ordering".into(),
            kind: Kind::AclRuleOrdering,
            file: ACL_ORDERING.1,
        });
    }

    // Console id -> resource name, for the kinds that can be referenced.
    let index: BTreeMap<(RefKind, Uuid), String> = objects
        .iter()
        .filter_map(|o| {
            let kind = o.kind.referenced_as()?;
            let id = o.value.get("id")?.as_str()?.parse().ok()?;
            Some(((kind, id), o.stem.clone()))
        })
        .collect();

    for mut object in objects {
        let imported = match object.kind {
            Kind::Network => convert::<Network>(&object, &index, options, &mut out.secrets),
            Kind::WifiBroadcast => {
                convert::<WifiBroadcast>(&object, &index, options, &mut out.secrets)
            }
            Kind::FirewallZone => {
                convert::<FirewallZone>(&object, &index, options, &mut out.secrets)
            }
            Kind::FirewallPolicy => {
                convert::<FirewallPolicy>(&object, &index, options, &mut out.secrets)
            }
            Kind::FirewallPolicyOrdering => {
                convert::<FirewallPolicyOrdering>(&object, &index, options, &mut out.secrets)
            }
            Kind::DnsPolicy => convert::<DnsPolicy>(&object, &index, options, &mut out.secrets),
            Kind::AclRule => convert::<AclRule>(&object, &index, options, &mut out.secrets),
            Kind::AclRuleOrdering => {
                convert::<AclRuleOrdering>(&object, &index, options, &mut out.secrets)
            }
            Kind::TrafficMatchingList => {
                convert::<TrafficMatchingList>(&object, &index, options, &mut out.secrets)
            }
        };
        // The loaded file may hold passphrases; wipe them rather than leave them to the drop.
        redact(&mut object.value);
        out.resources.push(imported?);
    }
    Ok(out)
}

fn load(path: &Path) -> Result<Value, Error> {
    let text = fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    serde_yaml_ng::from_str(&text).map_err(|source| Error::Yaml {
        path: path.to_path_buf(),
        source,
    })
}

fn origin(value: &Value) -> Option<&str> {
    value.get("metadata")?.get("origin")?.as_str()
}

fn convert<K: External>(
    object: &Exported,
    index: &BTreeMap<(RefKind, Uuid), String>,
    options: &Options,
    secrets: &mut SecretData,
) -> Result<Imported, Error> {
    let kind: &'static str = K::kind(&()).into_owned().leak();
    // Kinds that only ever exist on the console (orderings) are named by what they order, which
    // the controller derives from the resolved spec; an annotation would only repeat it as ids.
    let external = if K::SUPPORTS_CREATE {
        Some(
            K::external_name_of(&object.value).ok_or_else(|| Error::NoExternalName {
                path: object.path.clone(),
            })?,
        )
    } else {
        None
    };
    let mut body = object.value.clone();
    if let Some(map) = body.as_object_mut() {
        map.remove("id");
        map.remove("metadata");
    }
    referencify(&mut body, index);
    secretify(&mut body, &object.stem, &options.secret_name, secrets);
    // Through the kind's own type: unknown and read-only fields drop out, the rest is checked.
    let invalid = |source| Error::Invalid {
        path: object.path.clone(),
        kind,
        source,
    };
    let params: K::Params = serde_json::from_value(body).map_err(invalid)?;
    let mut spec = Map::new();
    spec.insert(
        "managementPolicies".into(),
        serde_json::to_value(&options.policies).map_err(invalid)?,
    );
    if let Some(name) = &options.provider_config {
        spec.insert("providerConfigRef".into(), json!({ "name": name }));
    }
    let mut for_provider = serde_json::to_value(&params).map_err(invalid)?;
    omit_empty_referenced_lists(&mut for_provider);
    spec.insert("forProvider".into(), for_provider);
    let mut metadata = Map::new();
    metadata.insert("name".into(), json!(object.stem));
    if let Some(ns) = &options.namespace {
        metadata.insert("namespace".into(), json!(ns));
    }
    if let Some(external) = external {
        metadata.insert(
            "annotations".into(),
            json!({ annotations::EXTERNAL_NAME: external }),
        );
    }
    let manifest = json!({
        "apiVersion": K::api_version(&()),
        "kind": kind,
        "metadata": metadata,
        "spec": spec,
    });
    // The whole resource, not just forProvider.
    serde_json::from_value::<K>(manifest.clone()).map_err(invalid)?;
    Ok(Imported {
        source: object.path.clone(),
        file: object.file,
        kind,
        manifest,
    })
}

/// `fooId`/`fooIds` (and the bare id lists of orderings) become `fooRef`/`fooRefs` when every
/// id names an exported object; otherwise the ids stay, so a reference to something not
/// imported (a system-defined zone, say) still works.
fn referencify(value: &mut Value, index: &BTreeMap<(RefKind, Uuid), String>) {
    match value {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                let Some(field) = map.get(&key) else {
                    continue;
                };
                let (base, plural) = match key.strip_suffix("Ids") {
                    Some(base) => (base.to_string(), true),
                    None => match key.strip_suffix("Id") {
                        Some(base) => (base.to_string(), false),
                        None => (key.clone(), true),
                    },
                };
                let ref_key = if plural {
                    format!("{base}Refs")
                } else {
                    format!("{base}Ref")
                };
                let Some(kind) = kind_for(&ref_key) else {
                    continue;
                };
                let ids: Vec<Uuid> = match (plural, field) {
                    (false, Value::String(s)) => match s.parse() {
                        Ok(id) => vec![id],
                        Err(_) => continue,
                    },
                    (true, Value::Array(items)) if !items.is_empty() => {
                        let parsed: Option<Vec<Uuid>> = items
                            .iter()
                            .map(|v| v.as_str().and_then(|s| s.parse().ok()))
                            .collect();
                        match parsed {
                            Some(ids) => ids,
                            None => continue,
                        }
                    }
                    _ => continue,
                };
                let names: Option<Vec<&String>> =
                    ids.iter().map(|id| index.get(&(kind, *id))).collect();
                let Some(names) = names else {
                    continue;
                };
                if plural {
                    let refs: Vec<Value> = names.iter().map(|n| json!({ "name": n })).collect();
                    map.insert(ref_key, Value::Array(refs));
                    // `…Ids` lists are rebuilt from the refs; a bare-named list (an ordering's
                    // `afterSystemDefined`) is appended to and must stay, empty.
                    if key.ends_with("Ids") {
                        map.remove(&key);
                    } else {
                        map.insert(key, Value::Array(Vec::new()));
                    }
                } else {
                    map.remove(&key);
                    map.insert(ref_key, json!({ "name": names[0] }));
                }
            }
            map.values_mut().for_each(|v| referencify(v, index));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| referencify(v, index)),
        _ => {}
    }
}

/// Drops the empty id lists a `…Refs` field feeds (`networkIds: []`, an ordering's emptied
/// `afterSystemDefined`). The spec type always serializes them because the API body needs them,
/// but the CRD defaults them, so a manifest reads better without.
fn omit_empty_referenced_lists(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, field| {
                let Value::Array(items) = field else {
                    return true;
                };
                if !items.is_empty() {
                    return true;
                }
                let base = key.strip_suffix("Ids").unwrap_or(key);
                kind_for(&format!("{base}Refs")).is_none()
            });
            map.values_mut().for_each(omit_empty_referenced_lists);
        }
        Value::Array(items) => items.iter_mut().for_each(omit_empty_referenced_lists),
        _ => {}
    }
}

/// Secret-valued strings become `…SecretRef {name, key}`; values an export with secrets carried
/// are collected under that key.
fn secretify(value: &mut Value, stem: &str, secret_name: &str, secrets: &mut SecretData) {
    fn walk(
        value: &mut Value,
        path: &mut Vec<String>,
        stem: &str,
        secret_name: &str,
        secrets: &mut SecretData,
    ) {
        match value {
            Value::Object(map) => {
                let keys: Vec<String> = map.keys().cloned().collect();
                for key in keys {
                    path.push(key.clone());
                    let is_secret =
                        is_secret_key(&key) && map.get(&key).is_some_and(Value::is_string);
                    if is_secret {
                        let secret_key = secret_key(stem, path);
                        if let Some(Value::String(s)) = map.remove(&key)
                            && s != REDACTED
                        {
                            secrets.insert(secret_key.clone(), SecretValue::new(s));
                        }
                        map.insert(
                            format!("{key}SecretRef"),
                            json!({ "name": secret_name, "key": secret_key }),
                        );
                    } else if let Some(child) = map.get_mut(&key) {
                        walk(child, path, stem, secret_name, secrets);
                    }
                    path.pop();
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter_mut().enumerate() {
                    path.push(i.to_string());
                    walk(item, path, stem, secret_name, secrets);
                    path.pop();
                }
            }
            _ => {}
        }
    }
    let mut path = Vec::new();
    walk(value, &mut path, stem, secret_name, secrets);
}

/// The Secret key for a secret field: the resource name for the usual WiFi passphrase, the
/// resource name plus the field path for anything else.
fn secret_key(stem: &str, path: &[String]) -> String {
    if path == ["securityConfiguration", "passphrase"] {
        stem.to_string()
    } else {
        let mut key = stem.to_string();
        for segment in path {
            key.push('-');
            key.push_str(&segment.to_ascii_lowercase());
        }
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: &str = "aaaaaaaa-0000-0000-0000-000000000001";
    const ZONE: &str = "bbbbbbbb-0000-0000-0000-000000000001";
    const SYSTEM_ZONE: &str = "bbbbbbbb-0000-0000-0000-000000000099";
    const POLICY: &str = "cccccccc-0000-0000-0000-000000000001";

    fn options() -> Options {
        Options {
            namespace: Some("unifi".into()),
            provider_config: None,
            policies: ManagementPolicies(vec![crate::crd::ManagementPolicy::Observe]),
            include_system: BTreeSet::new(),
            secret_name: "unifi-wifi".into(),
        }
    }

    fn with_system(kinds: impl IntoIterator<Item = Kind>) -> Options {
        Options {
            include_system: kinds.into_iter().collect(),
            ..options()
        }
    }

    fn write(dir: &Path, rel: &str, value: Value) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().expect("has parent")).unwrap();
        fs::write(path, serde_yaml_ng::to_string(&value).unwrap()).unwrap();
    }

    fn export() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "networks/lan.yaml",
            json!({"id": NET, "metadata": {"origin": "USER_DEFINED"}, "name": "LAN",
                   "default": false, "enabled": true, "management": "GATEWAY", "vlanId": 10,
                   "zoneId": ZONE}),
        );
        write(
            dir.path(),
            "firewall/zones/internal.yaml",
            json!({"id": ZONE, "metadata": {"origin": "USER_DEFINED"}, "name": "Internal",
                   "networkIds": [NET]}),
        );
        write(
            dir.path(),
            "firewall/zones/external.yaml",
            json!({"id": SYSTEM_ZONE, "metadata": {"origin": "SYSTEM_DEFINED"}, "name": "External",
                   "networkIds": []}),
        );
        write(
            dir.path(),
            "firewall/policies/allow-dns.yaml",
            json!({"id": POLICY, "metadata": {"origin": "USER_DEFINED"}, "name": "Allow DNS",
                   "index": 10000, "enabled": true, "loggingEnabled": false,
                   "action": {"type": "ALLOW", "allowReturnTraffic": true},
                   "ipProtocolScope": {"ipVersion": "IPV4_AND_IPV6"},
                   "source": {"zoneId": ZONE}, "destination": {"zoneId": SYSTEM_ZONE}}),
        );
        write(
            dir.path(),
            "firewall/policies/derived.yaml",
            json!({"id": "cccccccc-0000-0000-0000-000000000002", "metadata": {"origin": "DERIVED"},
                   "name": "Allow DNS (Return)", "index": 30000, "enabled": true,
                   "loggingEnabled": false, "action": {"type": "ALLOW"},
                   "ipProtocolScope": {"ipVersion": "IPV4_AND_IPV6"},
                   "source": {"zoneId": SYSTEM_ZONE}, "destination": {"zoneId": ZONE}}),
        );
        write(
            dir.path(),
            "firewall/ordering/internal--external.yaml",
            json!({"sourceFirewallZoneId": ZONE, "sourceFirewallZoneName": "Internal",
                   "destinationFirewallZoneId": SYSTEM_ZONE, "destinationFirewallZoneName": "External",
                   "orderedFirewallPolicyIds": {"beforeSystemDefined": [POLICY], "afterSystemDefined": []}}),
        );
        write(
            dir.path(),
            "wifi/home.yaml",
            json!({"id": "dddddddd-0000-0000-0000-000000000001", "metadata": {"origin": "USER_DEFINED"},
                   "name": "Home", "enabled": true, "type": "STANDARD", "hideName": false,
                   "channel2gLockedTo6": false, "clientIsolationEnabled": false,
                   "dtimPeriod2gLockedTo3": false, "multicastToUnicastConversionEnabled": false,
                   "uapsdEnabled": false, "network": {"type": "NATIVE"},
                   "securityConfiguration": {"type": "WPA2_PERSONAL", "passphrase": "hunter2"}}),
        );
        dir
    }

    fn find<'a>(import: &'a Import, kind: &str, name: &str) -> &'a Value {
        &import
            .resources
            .iter()
            .find(|r| r.kind == kind && r.manifest["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("{kind} {name} imported"))
            .manifest
    }

    #[test]
    fn exported_objects_become_resources_that_adopt_by_id() {
        let dir = export();
        let import = super::import(dir.path(), &options()).unwrap();
        assert_eq!(import.resources.len(), 5, "{:?}", import.resources);
        let skipped: Vec<&str> = import
            .skipped
            .iter()
            .filter_map(|(p, _)| p.file_name().and_then(|f| f.to_str()))
            .collect();
        assert_eq!(
            skipped,
            ["external.yaml", "derived.yaml"],
            "{:?}",
            import.skipped
        );

        let lan = find(&import, "Network", "lan");
        assert_eq!(lan["apiVersion"], "network.unifi.vcc.sh/v1alpha1");
        assert_eq!(lan["metadata"]["namespace"], "unifi");
        assert_eq!(
            lan["metadata"]["annotations"][annotations::EXTERNAL_NAME],
            NET
        );
        assert_eq!(lan["spec"]["managementPolicies"], json!(["Observe"]));
        assert!(lan["spec"].get("providerConfigRef").is_none());
        let fp = &lan["spec"]["forProvider"];
        assert_eq!(fp["zoneRef"], json!({"name": "internal"}), "{fp}");
        assert!(fp.get("zoneId").is_none());
        assert!(
            fp.get("id").is_none() && fp.get("default").is_none(),
            "{fp}"
        );

        let zone = find(&import, "FirewallZone", "internal");
        assert_eq!(
            zone["spec"]["forProvider"]["networkRefs"],
            json!([{"name": "lan"}])
        );
        // Emptied by referencify and omitted: the CRD defaults it.
        assert!(
            zone["spec"]["forProvider"].get("networkIds").is_none(),
            "{zone}"
        );
        let zone_file = import
            .resources
            .iter()
            .find(|r| r.kind == "FirewallZone")
            .unwrap();
        assert_eq!(zone_file.file, "firewall-zones.yaml");
        assert!(zone_file.source.ends_with("firewall/zones/internal.yaml"));
    }

    #[test]
    fn references_to_objects_not_imported_keep_their_ids() {
        let dir = export();
        let import = super::import(dir.path(), &options()).unwrap();
        let policy = &find(&import, "FirewallPolicy", "allow-dns")["spec"]["forProvider"];
        assert_eq!(
            policy["source"]["zoneRef"],
            json!({"name": "internal"}),
            "{policy}"
        );
        assert_eq!(policy["destination"]["zoneId"], SYSTEM_ZONE, "{policy}");
        assert!(policy["destination"].get("zoneRef").is_none());
    }

    #[test]
    fn included_system_kinds_are_imported_and_referenced_by_name() {
        let dir = export();
        let import = super::import(dir.path(), &with_system([Kind::FirewallZone])).unwrap();
        let skipped: Vec<&str> = import
            .skipped
            .iter()
            .filter_map(|(p, _)| p.file_name().and_then(|f| f.to_str()))
            .collect();
        assert_eq!(skipped, ["derived.yaml"], "{:?}", import.skipped);

        let external = find(&import, "FirewallZone", "external");
        assert_eq!(
            external["metadata"]["annotations"][annotations::EXTERNAL_NAME],
            SYSTEM_ZONE
        );
        assert_eq!(external["spec"]["forProvider"]["name"], "External");

        let policy = &find(&import, "FirewallPolicy", "allow-dns")["spec"]["forProvider"];
        assert_eq!(
            policy["destination"]["zoneRef"],
            json!({"name": "external"}),
            "{policy}"
        );
        assert!(policy["destination"].get("zoneId").is_none());
        let ordering =
            &find(&import, "FirewallPolicyOrdering", "internal--external")["spec"]["forProvider"];
        assert_eq!(
            ordering["destinationFirewallZoneRef"],
            json!({"name": "external"}),
            "{ordering}"
        );
    }

    #[test]
    fn cli_names_are_the_kebab_case_kinds() {
        let names: Vec<String> = <Kind as clap::ValueEnum>::value_variants()
            .iter()
            .map(|k| {
                let cli =
                    clap::ValueEnum::to_possible_value(k).expect("every variant has a CLI name");
                assert_eq!(cli.get_name(), k.to_string());
                cli.get_name().to_owned()
            })
            .collect();
        assert!(names.contains(&"firewall-zone".to_owned()), "{names:?}");
    }

    #[test]
    fn orderings_reference_policies_and_keep_their_id_lists() {
        let dir = export();
        let import = super::import(dir.path(), &options()).unwrap();
        let ordering = find(&import, "FirewallPolicyOrdering", "internal--external");
        assert!(
            ordering["metadata"].get("annotations").is_none(),
            "orderings are named by their zone pair, not adopted by id: {ordering}"
        );
        let fp = &ordering["spec"]["forProvider"];
        assert_eq!(
            fp["sourceFirewallZoneRef"],
            json!({"name": "internal"}),
            "{fp}"
        );
        assert_eq!(fp["destinationFirewallZoneId"], SYSTEM_ZONE, "{fp}");
        let ids = &fp["orderedFirewallPolicyIds"];
        assert_eq!(
            ids["beforeSystemDefinedRefs"],
            json!([{"name": "allow-dns"}]),
            "{ids}"
        );
        // Both lists emptied and omitted: the CRD defaults them.
        assert!(ids.get("beforeSystemDefined").is_none(), "{ids}");
        assert!(ids.get("afterSystemDefined").is_none(), "{ids}");
        assert!(fp.get("sourceFirewallZoneName").is_none(), "{fp}");
    }

    #[test]
    fn secrets_become_references_and_are_collected_when_present() {
        let dir = export();
        let import = super::import(dir.path(), &options()).unwrap();
        let wifi = &find(&import, "WifiBroadcast", "home")["spec"]["forProvider"];
        assert_eq!(
            wifi["securityConfiguration"]["passphraseSecretRef"],
            json!({"name": "unifi-wifi", "key": "home"}),
            "{wifi}"
        );
        assert!(wifi["securityConfiguration"].get("passphrase").is_none());
        assert_eq!(
            import.secrets.get("home").map(SecretValue::expose),
            Some("hunter2")
        );

        write(
            dir.path(),
            "wifi/home.yaml",
            json!({"id": "dddddddd-0000-0000-0000-000000000001", "metadata": {"origin": "USER_DEFINED"},
                   "name": "Home", "enabled": true, "type": "STANDARD", "hideName": false,
                   "channel2gLockedTo6": false, "clientIsolationEnabled": false,
                   "dtimPeriod2gLockedTo3": false, "multicastToUnicastConversionEnabled": false,
                   "uapsdEnabled": false, "network": {"type": "NATIVE"},
                   "securityConfiguration": {"type": "WPA2_PERSONAL", "passphrase": REDACTED}}),
        );
        let redacted = super::import(dir.path(), &options()).unwrap();
        assert!(redacted.secrets.is_empty());
        assert_eq!(
            secret_key(
                "home",
                &["presharedKeys".into(), "0".into(), "passphrase".into()]
            ),
            "home-presharedkeys-0-passphrase"
        );
    }

    #[test]
    fn invalid_objects_are_reported_with_their_path() {
        let dir = export();
        write(
            dir.path(),
            "networks/bad.yaml",
            json!({"id": "eeeeeeee-0000-0000-0000-000000000001", "name": "Bad", "vlanId": "ten"}),
        );
        let err = super::import(dir.path(), &options()).unwrap_err();
        assert!(
            matches!(&err, Error::Invalid { path, kind: "Network", .. } if path.ends_with("bad.yaml")),
            "{err}"
        );
    }
}
