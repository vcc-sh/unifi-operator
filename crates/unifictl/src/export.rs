//! `unifictl export`: one YAML file per configuration object.
//!
//! Layout under the output directory:
//!
//! ```text
//! console.yaml                          application version, document version, export options
//! <site>/site.yaml
//! <site>/networks/<name>.yaml           full network details
//! <site>/wifi/<name>.yaml               full WiFi broadcast details (secrets redacted by default)
//! <site>/firewall/zones/<name>.yaml
//! <site>/firewall/policies/<name>.yaml
//! <site>/firewall/ordering/<src>--<dst>.yaml   policy order per zone pair, where any exist
//! <site>/dns/<domain>.yaml
//! <site>/acl/rules/<name>.yaml
//! <site>/acl/ordering.yaml
//! <site>/traffic-matching-lists/<name>.yaml
//! <site>/radius-profiles/<name>.yaml
//! <site>/vpn/servers/<name>.yaml
//! <site>/vpn/site-to-site/<name>.yaml
//! <site>/wans/<name>.yaml
//! <site>/device-tags/<name>.yaml
//! <site>/devices/<name>.yaml            with --include-devices: adopted device details
//! ```
//!
//! Files hold the API's JSON representation rendered as YAML, keys sorted, so a re-export
//! diffs cleanly. Objects are the console's view; nothing is rewritten except redaction.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::Args;
use serde_json::{Value, json};
use tracing::{info, warn};
use unifi_api::{ApiResponse, Client, collect_all, redact, types};
use uuid::Uuid;

/// Where a response the client could not decode is kept, next to the export.
const UNDECODABLE: &str = "_undecodable.json";

#[derive(Args)]
pub struct ExportArgs {
    /// Directory to write into. Created if missing; existing files are overwritten, files for
    /// objects that no longer exist are removed.
    #[arg(long, short, default_value = "export")]
    out: PathBuf,
    /// Site to export (name or internal reference). Required on multi-site consoles.
    #[arg(long)]
    site: Option<String>,
    /// Write WiFi passphrases, pre-shared keys and RADIUS secrets instead of redacting them.
    #[arg(long)]
    include_secrets: bool,
    /// Also export adopted devices (inventory, not configuration).
    #[arg(long)]
    include_devices: bool,
}

pub async fn run(client: &Client, args: ExportArgs) -> Result<()> {
    let info = client.info().await.context("GET /v1/info")?;
    let site = client.site(args.site.as_deref()).await?;
    info!(
        site = %site.name,
        version = %info.application_version,
        out = %args.out.display(),
        "exporting"
    );

    let mut writer = Writer::new(&args.out, !args.include_secrets);
    writer.write(
        "console.yaml",
        json!({
            "applicationVersion": info.application_version,
            "apiDocumentVersion": unifi_api::SPEC_VERSION,
            "secrets": if args.include_secrets { "included" } else { "redacted" },
            "devices": if args.include_devices { "included" } else { "omitted" },
        }),
    )?;

    let site_dir = PathBuf::from(slug(&site.internal_reference));
    writer.write(site_dir.join("site.yaml"), serde_json::to_value(&site)?)?;
    let exporter = SiteExporter {
        client,
        site: site.id,
        dir: site_dir,
    };
    let result = exporter.export_all(&mut writer, args.include_devices).await;
    if let Err(err) = result {
        return Err(salvage_undecodable(&args.out, err, !args.include_secrets));
    }

    // A body saved by an earlier failed run would otherwise outlive the fix that made this run
    // succeed.
    let stale = args.out.join(UNDECODABLE);
    if let Err(e) = fs::remove_file(&stale)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(anyhow::Error::new(e).context(format!("remove {}", stale.display())));
    }
    let removed = writer.prune()?;
    info!(
        files = writer.written.len(),
        removed,
        redacted = writer.redacted,
        "export complete"
    );
    Ok(())
}

struct SiteExporter<'a> {
    client: &'a Client,
    site: Uuid,
    dir: PathBuf,
}

impl SiteExporter<'_> {
    fn raw(&self) -> &unifi_api::generated::Client {
        self.client.raw()
    }

    async fn export_all(&self, w: &mut Writer, include_devices: bool) -> Result<()> {
        self.networks(w).await?;
        self.wifi(w).await?;
        self.firewall(w).await?;
        self.dns(w).await?;
        self.acl(w).await?;
        self.traffic_matching_lists(w).await?;
        self.radius(w).await?;
        self.vpn(w).await?;
        self.wans(w).await?;
        self.device_tags(w).await?;
        if include_devices {
            self.devices(w).await?;
        }
        Ok(())
    }

    async fn networks(&self, w: &mut Writer) -> Result<()> {
        let overview = collect_all(|offset, limit| {
            self.raw()
                .get_networks_overview_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list networks")?;
        let mut objects = Vec::with_capacity(overview.len());
        for n in overview {
            let id = id_of(&serde_json::to_value(&n)?)?;
            let details: types::NetworkDetails = self
                .raw()
                .get_network_details()
                .site_id(self.site)
                .network_id(id)
                .send()
                .api()
                .await
                .with_context(|| format!("network {id}"))?;
            objects.push(serde_json::to_value(details)?);
        }
        w.write_collection(self.dir.join("networks"), objects)
    }

    async fn wifi(&self, w: &mut Writer) -> Result<()> {
        let overview = collect_all(|offset, limit| {
            self.raw()
                .get_wifi_broadcast_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list wifi broadcasts")?;
        let mut objects = Vec::with_capacity(overview.len());
        for b in overview {
            let id = id_of(&serde_json::to_value(&b)?)?;
            let details: types::WifiBroadcastDetails = self
                .raw()
                .get_wifi_broadcast_details()
                .site_id(self.site)
                .wifi_broadcast_id(id)
                .send()
                .api()
                .await
                .with_context(|| format!("wifi broadcast {id}"))?;
            objects.push(serde_json::to_value(details)?);
        }
        w.write_collection(self.dir.join("wifi"), objects)
    }

    async fn firewall(&self, w: &mut Writer) -> Result<()> {
        let zones = collect_all(|offset, limit| {
            self.raw()
                .get_firewall_zones()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list firewall zones")?;
        let zone_names: BTreeMap<Uuid, String> =
            zones.iter().map(|z| (z.id, z.name.clone())).collect();
        w.write_collection(self.dir.join("firewall/zones"), to_values(&zones)?)?;

        let policies = collect_all(|offset, limit| {
            self.raw()
                .get_firewall_policies()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list firewall policies")?;
        // Several policies may share a name (one "Block Internet Out" per zone pair, say); the
        // zone pair tells them apart better than an id does.
        let zone = |policy: &Value, side: &str| -> Option<String> {
            let id: Uuid = policy.get(side)?.get("zoneId")?.as_str()?.parse().ok()?;
            zone_names.get(&id).cloned()
        };
        w.write_collection_by(
            self.dir.join("firewall/policies"),
            to_values(&policies)?,
            |p| {
                Some(format!(
                    "{}-{}",
                    zone(p, "source")?,
                    zone(p, "destination")?
                ))
            },
        )?;

        // Order is per (source zone, destination zone) pair. Ask for every pair; the console
        // answers an empty list for pairs without policies.
        let mut orderings = Vec::new();
        for (src, src_name) in &zone_names {
            for (dst, dst_name) in &zone_names {
                let ordering = self
                    .raw()
                    .get_firewall_policy_ordering()
                    .site_id(self.site)
                    .source_firewall_zone_id(*src)
                    .destination_firewall_zone_id(*dst)
                    .send()
                    .api()
                    .await
                    .with_context(|| format!("firewall ordering {src_name} -> {dst_name}"))?;
                let mut value = serde_json::to_value(ordering)?;
                // `orderedFirewallPolicyIds` is {beforeSystemDefined: [...], afterSystemDefined: [...]}.
                let ids: usize = value
                    .get("orderedFirewallPolicyIds")
                    .and_then(Value::as_object)
                    .map(|o| o.values().filter_map(Value::as_array).map(Vec::len).sum())
                    .unwrap_or(0);
                if ids == 0 {
                    continue;
                }
                let name = format!("{}--{}", slug(src_name), slug(dst_name));
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("sourceFirewallZoneId".into(), json!(src));
                    obj.insert("destinationFirewallZoneId".into(), json!(dst));
                    obj.insert("sourceFirewallZoneName".into(), json!(src_name));
                    obj.insert("destinationFirewallZoneName".into(), json!(dst_name));
                }
                orderings.push((name, value));
            }
        }
        w.write_named(self.dir.join("firewall/ordering"), orderings)
    }

    async fn dns(&self, w: &mut Writer) -> Result<()> {
        let policies = collect_all(|offset, limit| {
            self.raw()
                .get_dns_policy_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list dns policies")?;
        w.write_collection(self.dir.join("dns"), to_values(&policies)?)
    }

    async fn acl(&self, w: &mut Writer) -> Result<()> {
        let rules = collect_all(|offset, limit| {
            self.raw()
                .get_acl_rule_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list acl rules")?;
        w.write_collection(self.dir.join("acl/rules"), to_values(&rules)?)?;
        if !rules.is_empty() {
            let ordering = self
                .raw()
                .get_acl_rule_ordering()
                .site_id(self.site)
                .send()
                .api()
                .await
                .context("acl ordering")?;
            w.write(
                self.dir.join("acl/ordering.yaml"),
                serde_json::to_value(ordering)?,
            )?;
        }
        Ok(())
    }

    async fn traffic_matching_lists(&self, w: &mut Writer) -> Result<()> {
        let lists = collect_all(|offset, limit| {
            self.raw()
                .get_traffic_matching_lists()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list traffic matching lists")?;
        w.write_collection(self.dir.join("traffic-matching-lists"), to_values(&lists)?)
    }

    async fn radius(&self, w: &mut Writer) -> Result<()> {
        let profiles = collect_all(|offset, limit| {
            self.raw()
                .get_radius_profile_overview_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list radius profiles")?;
        w.write_collection(self.dir.join("radius-profiles"), to_values(&profiles)?)
    }

    async fn vpn(&self, w: &mut Writer) -> Result<()> {
        let servers = collect_all(|offset, limit| {
            self.raw()
                .get_vpn_server_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list vpn servers")?;
        w.write_collection(self.dir.join("vpn/servers"), to_values(&servers)?)?;
        let tunnels = collect_all(|offset, limit| {
            self.raw()
                .get_site_to_site_vpn_tunnel_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list site-to-site vpn tunnels")?;
        w.write_collection(self.dir.join("vpn/site-to-site"), to_values(&tunnels)?)
    }

    async fn wans(&self, w: &mut Writer) -> Result<()> {
        let wans = collect_all(|offset, limit| {
            self.raw()
                .get_wans_overview_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list wans")?;
        w.write_collection(self.dir.join("wans"), to_values(&wans)?)
    }

    async fn device_tags(&self, w: &mut Writer) -> Result<()> {
        let tags = collect_all(|offset, limit| {
            self.raw()
                .get_device_tag_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list device tags")?;
        w.write_collection(self.dir.join("device-tags"), to_values(&tags)?)
    }

    async fn devices(&self, w: &mut Writer) -> Result<()> {
        let overview = collect_all(|offset, limit| {
            self.raw()
                .get_adopted_device_overview_page()
                .site_id(self.site)
                .offset(offset)
                .limit(limit)
                .send()
                .api()
        })
        .await
        .context("list devices")?;
        let mut objects = Vec::with_capacity(overview.len());
        for d in overview {
            let details: types::AdoptedDeviceDetails = self
                .raw()
                .get_adopted_device_details()
                .site_id(self.site)
                .device_id(d.id)
                .send()
                .api()
                .await
                .with_context(|| format!("device {}", d.id))?;
            objects.push(serde_json::to_value(details)?);
        }
        w.write_collection(self.dir.join("devices"), objects)
    }
}

/// When a response could not be decoded, keep its body (redacted, pretty-printed) next to the
/// export so the mismatch with the API document can be inspected and reported.
fn salvage_undecodable(out: &Path, err: anyhow::Error, redact_body: bool) -> anyhow::Error {
    let Some(unifi_api::Error::Decode(bytes, _)) = err
        .chain()
        .find_map(|e| e.downcast_ref::<unifi_api::Error>())
    else {
        return err;
    };
    let path = out.join(UNDECODABLE);
    let text = match serde_json::from_slice::<Value>(bytes) {
        Ok(mut v) => {
            if redact_body {
                redact::redact(&mut v);
            }
            serde_json::to_string_pretty(&v).unwrap_or_default()
        }
        Err(_) if redact_body => return err.context("response body is not JSON; not saved"),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    };
    match fs::write(&path, text) {
        Ok(()) => err.context(format!("response body saved to {}", path.display())),
        Err(e) => err.context(format!(
            "could not save response body to {}: {e}",
            path.display()
        )),
    }
}

fn to_values<T: serde::Serialize>(items: &[T]) -> Result<Vec<Value>> {
    items.iter().map(|i| Ok(serde_json::to_value(i)?)).collect()
}

fn id_of(value: &Value) -> Result<Uuid> {
    value
        .get("id")
        .and_then(Value::as_str)
        .context("object has no id")?
        .parse()
        .context("object id is not a UUID")
}

/// File-name stem for an object: its `name`, else `domain` (DNS policies), else its id.
fn stem_of(value: &Value) -> String {
    for key in ["name", "domain"] {
        if let Some(s) = value.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return slug(s);
        }
    }
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| "unnamed".into())
}

/// The `id` of the object a stale export file holds, if it parses as one.
fn stale_id(path: &Path) -> Option<String> {
    let value: Value = serde_yaml_ng::from_str(&fs::read_to_string(path).ok()?).ok()?;
    value.get("id")?.as_str().map(str::to_owned)
}

/// Lower-case ASCII letters, digits and single dashes.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut dash = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "unnamed".into()
    } else {
        trimmed.to_string()
    }
}

/// Writes YAML files under a root, remembers what it wrote, and prunes the rest.
struct Writer {
    root: PathBuf,
    redact: bool,
    redacted: usize,
    written: Vec<PathBuf>,
    /// Ids of the objects written, to tell a renamed file from a removed object when pruning.
    written_ids: BTreeSet<String>,
}

impl Writer {
    fn new(root: &Path, redact: bool) -> Self {
        Self {
            root: root.to_path_buf(),
            redact,
            redacted: 0,
            written: Vec::new(),
            written_ids: BTreeSet::new(),
        }
    }

    fn write(&mut self, rel: impl AsRef<Path>, mut value: Value) -> Result<()> {
        if self.redact {
            self.redacted += redact::redact(&mut value);
        }
        let path = self.root.join(rel.as_ref());
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        }
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            self.written_ids.insert(id.to_owned());
        }
        let yaml = serde_yaml_ng::to_string(&sorted(value))?;
        fs::write(&path, yaml).with_context(|| format!("write {}", path.display()))?;
        self.written.push(path);
        Ok(())
    }

    /// One file per object, named after the object; duplicates get the id appended.
    fn write_collection(&mut self, dir: PathBuf, objects: Vec<Value>) -> Result<()> {
        self.write_collection_by(dir, objects, |_| None)
    }

    /// Like [`Self::write_collection`], but objects sharing a name are told apart by what
    /// `qualify` returns for them, and by id only when that is not distinct either.
    fn write_collection_by(
        &mut self,
        dir: PathBuf,
        objects: Vec<Value>,
        qualify: impl Fn(&Value) -> Option<String>,
    ) -> Result<()> {
        fn counts(names: &[String]) -> BTreeMap<&str, usize> {
            let mut seen = BTreeMap::new();
            for n in names {
                *seen.entry(n.as_str()).or_default() += 1;
            }
            seen
        }
        let stems: Vec<String> = objects.iter().map(stem_of).collect();
        let by_stem = counts(&stems);
        let qualified: Vec<String> = objects
            .iter()
            .zip(&stems)
            .map(|(o, stem)| match qualify(o) {
                Some(q) if by_stem[stem.as_str()] > 1 => format!("{stem}--{}", slug(&q)),
                _ => stem.clone(),
            })
            .collect();
        let by_qualified = counts(&qualified);
        let named = objects
            .into_iter()
            .zip(&qualified)
            .zip(&stems)
            .map(|((o, name), stem)| {
                let name = match o.get("id").and_then(Value::as_str) {
                    Some(id) if by_qualified[name.as_str()] > 1 => format!("{stem}--{id}"),
                    _ => name.clone(),
                };
                (name, o)
            })
            .collect();
        self.write_named(dir, named)
    }

    fn write_named(&mut self, dir: PathBuf, objects: Vec<(String, Value)>) -> Result<()> {
        info!(dir = %dir.display(), count = objects.len(), "writing");
        for (name, value) in objects {
            self.write(dir.join(format!("{name}.yaml")), value)?;
        }
        Ok(())
    }

    /// Remove YAML files under the root that this run did not write: an object that is gone
    /// from the console, or one now written under another name.
    fn prune(&self) -> Result<usize> {
        let mut removed = 0;
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                let path = entry?.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "yaml")
                    && !self.written.contains(&path)
                {
                    match stale_id(&path) {
                        Some(id) if self.written_ids.contains(&id) => {
                            info!(file = %path.display(), "removing: object now written under another name")
                        }
                        _ => warn!(file = %path.display(), "removing: object no longer exists"),
                    }
                    fs::remove_file(&path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

/// Recursively sort object keys so output is stable across runs.
fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, sorted(v)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn slugs_are_filesystem_safe() {
        assert_eq!(slug("Guest WiFi (2.4 GHz)"), "guest-wifi-2-4-ghz");
        assert_eq!(slug("  IoT  "), "iot");
        assert_eq!(slug("***"), "unnamed");
    }

    #[test]
    fn stems_prefer_name_then_domain_then_id() {
        assert_eq!(stem_of(&json!({"name": "LAN", "id": "x"})), "lan");
        assert_eq!(stem_of(&json!({"domain": "nas.lan", "id": "x"})), "nas-lan");
        assert_eq!(stem_of(&json!({"id": "abc"})), "abc");
    }

    #[test]
    fn collection_disambiguates_duplicate_names() {
        let dir = std::env::temp_dir().join(format!("unifictl-test-{}", Uuid::new_v4()));
        let names_in = |sub: &str| {
            let mut names: Vec<_> = fs::read_dir(dir.join(sub))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let mut w = Writer::new(&dir, true);
        w.write_collection(
            PathBuf::from("x"),
            vec![
                json!({"id": "1", "name": "same", "passphrase": "p"}),
                json!({"id": "2", "name": "same"}),
                json!({"id": "3", "name": "other"}),
            ],
        )
        .unwrap();
        assert_eq!(
            names_in("x"),
            ["other.yaml", "same--1.yaml", "same--2.yaml"]
        );
        assert_eq!(w.redacted, 1);
        assert!(
            fs::read_to_string(dir.join("x/same--1.yaml"))
                .unwrap()
                .contains(redact::REDACTED)
        );

        // A qualifier wins over the id; the id is still the fallback when it collides too.
        w.write_collection_by(
            PathBuf::from("y"),
            vec![
                json!({"id": "1", "name": "same", "pair": "Internal External"}),
                json!({"id": "2", "name": "same", "pair": "VPN External"}),
                json!({"id": "3", "name": "twice", "pair": "a"}),
                json!({"id": "4", "name": "twice", "pair": "a"}),
                json!({"id": "5", "name": "other", "pair": "a"}),
            ],
            |o| o.get("pair")?.as_str().map(str::to_owned),
        )
        .unwrap();
        assert_eq!(
            names_in("y"),
            [
                "other.yaml",
                "same--internal-external.yaml",
                "same--vpn-external.yaml",
                "twice--3.yaml",
                "twice--4.yaml",
            ]
        );

        // Stale files are pruned whether the object is gone or merely renamed; written ones stay.
        fs::write(dir.join("x/stale.yaml"), "a: 1\n").unwrap();
        fs::write(dir.join("x/renamed.yaml"), "id: '1'\nname: same\n").unwrap();
        assert_eq!(w.prune().unwrap(), 2);
        assert!(!dir.join("x/stale.yaml").exists());
        assert!(!dir.join("x/renamed.yaml").exists());
        assert!(dir.join("x/other.yaml").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
