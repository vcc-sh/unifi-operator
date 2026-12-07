# unifictl

The command-line companion. It talks to one console with one API key and does four things:

| Command | What it does |
|---|---|
| `unifictl info` | Print the Network application version and the API document version the binary was built from. |
| `unifictl sites` | List the console's sites: id, internal reference, name. |
| `unifictl export` | Write every configuration object of a site to a directory of YAML files. |
| `unifictl import` | Turn an export into custom resources that adopt those objects. Offline: it reads files, not the console. |

## Installing

Every [GitHub Release](https://github.com/vcc-sh/unifi-operator/releases) carries `unifictl`
and the operator binary for `x86_64` and `aarch64` Linux as tarballs with checksums. Or build
from source with Rust 1.91 or later:

```sh
cargo install --git https://github.com/vcc-sh/unifi-operator unifictl
```

## Connecting

Every command that talks to the console takes the same connection options, each also readable
from the environment so that a shell profile can hold them:

| Flag | Environment | Meaning |
|---|---|---|
| `--console` | `UNIFI_CONSOLE` | `https://192.0.2.1`, `console.example.net:8443`, … `https://` and the API path are inferred. |
| `--api-key-file` | `UNIFI_API_KEY_FILE` | File holding the key. Preferred. |
| `--api-key` | `UNIFI_API_KEY` | The key itself. Avoid on the command line, where other users of the machine can read it. |
| `--insecure` | `UNIFI_INSECURE` | Accept the console's certificate without verification (the factory self-signed one). |
| `--site` | | Site name or internal reference. Required on multi-site consoles. |

```sh
export UNIFI_CONSOLE=https://192.0.2.1
export UNIFI_API_KEY_FILE=~/.config/unifi/api-key
unifictl info --insecure
```

```text
network application 10.1.x
api document       11.1.61
```

## export

```sh
unifictl export --insecure --out ./export
```

Writes the console's view of every object, one file each, keys sorted, as YAML:

```text
export/
  console.yaml                    application version, document version, export options
  default/                        one directory per site
    site.yaml
    networks/<name>.yaml
    wifi/<name>.yaml              passphrases redacted unless --include-secrets
    firewall/zones/<name>.yaml
    firewall/policies/<name>.yaml
    firewall/ordering/<src>--<dst>.yaml
    dns/<domain>.yaml
    acl/rules/<name>.yaml
    acl/ordering.yaml
    traffic-matching-lists/<name>.yaml
    radius-profiles/<name>.yaml
    vpn/servers/<name>.yaml
    vpn/site-to-site/<name>.yaml
    wans/<name>.yaml
    device-tags/<name>.yaml
    devices/<name>.yaml           only with --include-devices (inventory, not configuration)
```

Files are named after the object. Firewall policies that share a name are told apart by their
zone pair (`block-internet-out--internal-external.yaml`); anything else that collides gets its
id appended. Nothing is rewritten except redaction, so a file is exactly what the API returned.

**Re-running into the same directory overwrites and prunes.** Objects that no longer exist on
the console lose their file. That makes the directory a good fit for a private git repository:
a re-export followed by `git diff` is a change report for the console, whoever made the change.

```sh
unifictl export --insecure --out ./export && git -C ./export diff --stat
```

| Option | Effect |
|---|---|
| `--out <dir>` | Where to write. Default `export`. |
| `--site <site>` | Which site. Required on multi-site consoles. |
| `--include-secrets` | Write WiFi passphrases, pre-shared keys and RADIUS secrets instead of `<redacted>`. Only do this into storage you trust; `import --secrets-out` is the consumer. |
| `--include-devices` | Also write adopted devices. Inventory rather than configuration, and large. |

!!! warning "The export is sensitive even without secrets"
    It holds your addressing, VLANs, firewall rules and MAC addresses. Keep it private.

**Undecodable responses.** The types the client uses are generated from Ubiquiti's API document. When a console
answers something the document rules out, the export stops with an error and saves the response,
redacted, as `_undecodable.json` next to `console.yaml` so it can be reported and the document
adjusted (see `crates/unifi-api/specs/README.md`, "Known deviations"). A later successful export
removes the file.

## import

```sh
unifictl import ./export --namespace unifi-system --out ./manifests
```

Reads an export (the site directory, or the export root when it holds one site) and writes one
manifest file per collection:

```text
manifests/
  networks.yaml
  wifi.yaml
  firewall-zones.yaml
  firewall-policies.yaml
  firewall-ordering.yaml
  dns.yaml
  acl-rules.yaml
  acl-ordering.yaml
  traffic-matching-lists.yaml
```

Each exported object becomes one resource of the matching kind:

- **Named after its export file**, so the resource for `networks/guest-network.yaml` is the
  `Network` called `guest-network`.
- **Adopting by id.** The `unifi.vcc.sh/external-name` annotation carries the console id,
  so the operator manages the existing object rather than creating a second one. Ordering
  resources are the exception: the console names an ordering by its zone pair, so the operator
  derives it from the resolved zone references and no annotation is written.
- **Observe only.** `managementPolicies: [Observe]` unless `--management-policies` says
  otherwise. The first apply changes nothing on the console.
- **References instead of ids.** A field holding the id of another exported object becomes the
  matching `…Ref`/`…Refs` field naming that resource: a zone's `networkIds` becomes
  `networkRefs`, a policy's `source.zoneId` becomes `source.zoneRef`. An id whose object was
  not imported stays an id.
- **Validated.** Every resource is round-tripped through the kind's own types before it is
  written, so what lands in the file is what the operator will accept.

Kinds the operator cannot manage (RADIUS profiles, VPN, WANs, device tags) are exported for
reference but not imported.

| Option | Effect |
|---|---|
| `--out <dir>` | Where to write. Default `manifests`. The collection files in it are overwritten. |
| `--namespace <ns>` | `metadata.namespace` on every resource. Omit to let the applier choose. |
| `--provider-config <name>` | `spec.providerConfigRef.name`. Omit for the operator's default, `default`. |
| `--management-policies <list>` | Comma-separated: `*`, `Observe`, `Create`, `Update`, `Delete`, `LateInitialize`. Default `Observe`. |
| `--include-system <kinds>` | Kinds whose console-made objects are imported too (see below). Default `firewall-zone,network`. |
| `--secret-name <name>` | The Secret every `…SecretRef` points at. Default `unifi-wifi`. |
| `--secrets-out <file>` | Write the values an export made with `--include-secrets` carries as a Secret manifest to this file. Without it they are discarded. |

### Console-made objects

The console creates objects of its own: the built-in firewall zones (`Internal`, `External`,
`Gateway`, `VPN`, `Hotspot`, `DMZ`), the default network, system firewall policies, derived DNS
entries. Their `metadata.origin` is not `USER_DEFINED`. By default `import` leaves them out,
*except* the built-in zones and the default network, because nearly everything points at those:
once they are resources, policies and WiFi broadcasts can reference them by name. Add
`firewall-policy` to `--include-system` to import the console's own policies as well, for
example to pin their order.

Imported system objects are as observe-only as everything else; the console will not let them
be deleted regardless.

### Secrets

An export made without `--include-secrets` has `<redacted>` where passphrases were. `import`
replaces each secret-valued field with a `…SecretRef` into one Secret (`--secret-name`,
default `unifi-wifi`), keyed by the resource's name:

```yaml
securityConfiguration:
  type: WPA2_WPA3_PERSONAL
  passphraseSecretRef:
    name: unifi-wifi
    key: guest
```

That Secret is yours to create, by whatever means your cluster uses for secrets; the
[Secrets](secrets.md) page shows Sealed Secrets, External Secrets Operator and SOPS. If you
exported with `--include-secrets`, `--secrets-out unifi-wifi.yaml` writes the Secret manifest
with the real values, ready to be sealed or encrypted. It is never written without being asked
for.

## The git loop

Export and import are idempotent, so the usual loop is:

1. **Export** into a private repository. Commit. The diff since last time is what changed on
   the console.
2. **Import** into the repository your cluster applies from. Commit the manifests; let Argo CD,
   Flux or a pipeline apply them. Nothing on the console changes.
3. **Watch** `kubectl get unifi -A`. Everything should be `Ready` and `UpToDate`.
4. **Hand over** one object at a time: set its `managementPolicies` to `["Observe", "Update"]`
   and make the next change in git.
5. **Re-export occasionally.** If someone changed the console in the UI, the export diff and
   the `UpToDate` condition both say so. Decide which side wins and either re-import that
   object or let the operator put it back.

Hand-edited manifests survive a re-import only if you keep them out of the collection files
`import` overwrites. Common practice: `import` into a staging directory, review the diff, and
copy across what you want.
