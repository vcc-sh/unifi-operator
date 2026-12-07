//! Every operator manifest in `docs/*.md` and `README.md` (fenced `yaml` blocks) and `examples/`
//! must deserialize into its kind and form a valid API body once references and secrets are
//! resolved, so the documentation never shows a resource the operator would reject. Fragments
//! without `metadata` (a schema-comment snippet) and `DESIGN.md`'s schematic sketch are skipped.
use std::{fs, path::Path};

use serde::Deserialize;
use serde_json::Value;
use unifi_operator::{
    DOMAIN, GROUP,
    kinds::*,
    reconcile::External,
    refs::{RefKind, Resolver, resolve_refs},
    secrets::{SecretResolver, SecretValue, resolve_secret_refs},
};

struct Dummy;
impl Resolver for Dummy {
    async fn resolve(
        &self,
        _k: RefKind,
        _n: &str,
    ) -> Result<Option<String>, unifi_operator::reconcile::Error> {
        Ok(Some("6f3a1b2c-0000-4000-8000-000000000001".into()))
    }
}
impl SecretResolver for Dummy {
    async fn secret_value(
        &self,
        _n: &str,
        _k: &str,
    ) -> Result<Option<SecretValue>, unifi_operator::reconcile::Error> {
        Ok(Some(SecretValue::new(
            "correct horse battery staple".into(),
        )))
    }
}

async fn check<K: External>(doc: &Value, where_: &str) {
    let obj: K = serde_json::from_value(doc.clone()).unwrap_or_else(|e| {
        panic!(
            "{where_}: does not deserialize as {}: {e}",
            std::any::type_name::<K>()
        )
    });
    let mut raw = serde_json::to_value(obj.params()).unwrap();
    resolve_refs(&mut raw, &Dummy)
        .await
        .unwrap_or_else(|e| panic!("{where_}: refs: {e}"));
    resolve_secret_refs(&mut raw, &Dummy)
        .await
        .unwrap_or_else(|e| panic!("{where_}: secrets: {e}"));
    K::Body::deserialize(&raw).unwrap_or_else(|e| panic!("{where_}: not a valid API body: {e}"));
}

fn yaml_blocks(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap();
    if path.extension().is_some_and(|e| e == "yaml") {
        return vec![text];
    }
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in text.lines() {
        if let Some(buf) = cur.as_mut() {
            if line.trim_start().starts_with("```") {
                out.push(buf.clone());
                cur = None;
            } else {
                buf.push_str(line);
                buf.push('\n');
            }
        } else if line.trim_start().starts_with("```yaml") {
            cur = Some(String::new());
        }
    }
    out
}

#[tokio::test]
async fn docs_examples_are_valid() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files: Vec<_> = fs::read_dir(root.join("docs"))
        .unwrap()
        .chain(fs::read_dir(root.join("examples")).unwrap())
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "md" || e == "yaml"))
        .chain([root.join("README.md")])
        .collect();
    files.sort();
    files.retain(|p| !p.ends_with("DESIGN.md"));
    let mut checked = 0;
    for file in files {
        for (bi, block) in yaml_blocks(&file).iter().enumerate() {
            for (di, doc) in serde_yaml_ng::Deserializer::from_str(block).enumerate() {
                let where_ = format!("{}#block{bi}/doc{di}", file.display());
                let Ok(v) = Value::deserialize(doc) else {
                    continue;
                };
                let Some(api) = v.get("apiVersion").and_then(Value::as_str) else {
                    continue;
                };
                let ours = api
                    .strip_suffix("/v1alpha1")
                    .is_some_and(|g| g == GROUP || g == DOMAIN);
                if !ours || v.get("metadata").is_none() {
                    continue;
                }
                let kind = v["kind"].as_str().unwrap().to_string();
                match kind.as_str() {
                    "Network" => check::<Network>(&v, &where_).await,
                    "WifiBroadcast" => check::<WifiBroadcast>(&v, &where_).await,
                    "FirewallZone" => check::<FirewallZone>(&v, &where_).await,
                    "FirewallPolicy" => check::<FirewallPolicy>(&v, &where_).await,
                    "FirewallPolicyOrdering" => check::<FirewallPolicyOrdering>(&v, &where_).await,
                    "DnsPolicy" => check::<DnsPolicy>(&v, &where_).await,
                    "AclRule" => check::<AclRule>(&v, &where_).await,
                    "AclRuleOrdering" => check::<AclRuleOrdering>(&v, &where_).await,
                    "TrafficMatchingList" => check::<TrafficMatchingList>(&v, &where_).await,
                    "ProviderConfig" => {
                        serde_json::from_value::<unifi_operator::crd::ProviderConfig>(v.clone())
                            .unwrap_or_else(|e| panic!("{where_}: {e}"));
                    }
                    other => panic!("{where_}: unknown kind {other}"),
                }
                checked += 1;
                eprintln!("ok {where_} {kind}");
            }
        }
    }
    assert!(checked > 0);
    eprintln!("checked {checked} manifests");
}
