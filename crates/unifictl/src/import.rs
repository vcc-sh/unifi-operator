//! `unifictl import`: custom resources from an export, one manifest file per collection.
//!
//! Reads the site directory an export wrote (or the export root when it holds one site) and
//! writes `networks.yaml`, `firewall-zones.yaml`, … into the output directory, each a
//! multi-document YAML file with one resource per exported object. Every resource adopts its
//! console object through the external-name annotation and, by default, only observes it.
//! Passphrases found in an export made with `--include-secrets` are written only when asked
//! for, as a plain Secret manifest to seal or encrypt before it goes anywhere.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;
use tracing::{debug, info, warn};
use unifi_operator::{
    crd::{ManagementPolicies, ManagementPolicy},
    import::{self, Imported, Kind, Options, SecretData},
};

#[derive(Args)]
pub struct ImportArgs {
    /// The export to read: a site directory (`export/default`) or an export root holding one site.
    export: PathBuf,
    /// Directory to write the manifests into. Created if missing; the collection files it
    /// holds are overwritten.
    #[arg(long, short, default_value = "manifests")]
    out: PathBuf,
    /// `metadata.namespace` for every resource. Omit to leave it to the applier.
    #[arg(long, short)]
    namespace: Option<String>,
    /// `spec.providerConfigRef.name`. Omit for the operator's default (`default`).
    #[arg(long)]
    provider_config: Option<String>,
    /// `spec.managementPolicies`, comma-separated: `*`, `Observe`, `Create`, `Update`,
    /// `Delete`, `LateInitialize`.
    #[arg(long, value_delimiter = ',', default_value = "Observe", value_parser = ManagementPolicy::from_str)]
    management_policies: Vec<ManagementPolicy>,
    /// Kinds whose console-made objects (system-defined and derived) are imported as well,
    /// comma-separated. The built-in firewall zones and the default network by default, so
    /// that everything pointing at them references them by name; add `firewall-policy` for
    /// the console's own policies.
    #[arg(
        long,
        value_enum,
        value_delimiter = ',',
        default_value = "firewall-zone,network"
    )]
    include_system: Vec<Kind>,
    /// Name of the Secret every `…SecretRef` points at.
    #[arg(long, default_value = "unifi-wifi")]
    secret_name: String,
    /// Write the secret values an export made with `--include-secrets` carries to this file as
    /// a Secret manifest. Without it they are discarded and the Secret is yours to create.
    #[arg(long)]
    secrets_out: Option<PathBuf>,
}

pub fn run(args: ImportArgs) -> Result<()> {
    let site_dir = site_dir(&args.export)?;
    let options = Options {
        namespace: args.namespace.clone(),
        provider_config: args.provider_config.clone(),
        policies: ManagementPolicies(args.management_policies.clone()),
        include_system: args.include_system.iter().copied().collect(),
        secret_name: args.secret_name.clone(),
    };
    let import = import::import(&site_dir, &options)?;
    if !import.skipped.is_empty() {
        let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
        for (path, reason) in &import.skipped {
            debug!(file = %path.display(), reason, "skipped");
            *reasons.entry(reason).or_default() += 1;
        }
        let summary: Vec<String> = reasons.iter().map(|(r, n)| format!("{n} {r}")).collect();
        info!(
            count = import.skipped.len(),
            "skipped: {}",
            summary.join("; ")
        );
    }

    fs::create_dir_all(&args.out).with_context(|| format!("create {}", args.out.display()))?;
    let mut by_file: BTreeMap<&str, Vec<&Imported>> = BTreeMap::new();
    for resource in &import.resources {
        by_file.entry(resource.file).or_default().push(resource);
    }
    for (file, resources) in &by_file {
        let path = args.out.join(file);
        let mut text = String::new();
        for resource in resources {
            text.push_str("---\n");
            text.push_str(&serde_yaml_ng::to_string(&resource.manifest)?);
        }
        fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for resource in resources {
            *kinds.entry(resource.kind).or_default() += 1;
        }
        let summary: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
        println!("{}\t{}", path.display(), summary.join(", "));
    }
    if import.resources.is_empty() {
        warn!(dir = %site_dir.display(), "the export holds nothing to import");
    }

    write_secrets(import.secrets, &args, &options)
}

/// The site directory: the given path when it holds `site.yaml`, else its single child that does.
fn site_dir(export: &Path) -> Result<PathBuf> {
    if export.join("site.yaml").is_file() {
        return Ok(export.to_path_buf());
    }
    let mut sites: Vec<PathBuf> = fs::read_dir(export)
        .with_context(|| format!("read {}", export.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("site.yaml").is_file())
        .collect();
    sites.sort();
    match sites.as_slice() {
        [site] => Ok(site.clone()),
        [] => bail!(
            "{} is not an export: no site.yaml here or one level down",
            export.display()
        ),
        many => bail!(
            "{} holds {} sites; pass one of them: {}",
            export.display(),
            many.len(),
            many.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// A Secret manifest: `SecretValue` serializes the plain value, so the only unguarded copy of a
/// passphrase is the file the user asked for.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SecretManifest<'a> {
    api_version: &'static str,
    kind: &'static str,
    metadata: SecretMetadata<'a>,
    string_data: SecretData,
}

#[derive(Serialize)]
struct SecretMetadata<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace: Option<&'a str>,
}

fn write_secrets(secrets: SecretData, args: &ImportArgs, options: &Options) -> Result<()> {
    let count = secrets.len();
    match (&args.secrets_out, count) {
        (_, 0) => Ok(()),
        (None, n) => {
            warn!(
                count = n,
                secret = %options.secret_name,
                "the export carries secret values; pass --secrets-out to write them as a Secret, \
                 otherwise create it yourself with the keys the …SecretRef fields name"
            );
            Ok(())
        }
        (Some(path), n) => {
            let manifest = SecretManifest {
                api_version: "v1",
                kind: "Secret",
                metadata: SecretMetadata {
                    name: &options.secret_name,
                    namespace: options.namespace.as_deref(),
                },
                string_data: secrets,
            };
            let text = zeroize::Zeroizing::new(serde_yaml_ng::to_string(&manifest)?);
            fs::write(path, text.as_bytes())
                .with_context(|| format!("write {}", path.display()))?;
            warn!(
                count = n,
                file = %path.display(),
                "plain Secret written; seal or encrypt it before it leaves this machine"
            );
            Ok(())
        }
    }
}
