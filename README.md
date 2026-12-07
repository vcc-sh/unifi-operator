# unifi-operator

[![CI](https://github.com/vcc-sh/unifi-operator/actions/workflows/ci.yml/badge.svg)](https://github.com/vcc-sh/unifi-operator/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/vcc-sh/unifi-operator?sort=semver)](https://github.com/vcc-sh/unifi-operator/releases/latest)
[![Artifact Hub](https://img.shields.io/endpoint?url=https://artifacthub.io/badge/repository/unifi-operator)](https://artifacthub.io/packages/helm/unifi-operator/unifi-operator)
[![Docs](https://img.shields.io/badge/docs-vcc--sh.github.io-blue)](https://vcc-sh.github.io/unifi-operator/)
[![License](https://img.shields.io/github/license/vcc-sh/unifi-operator)](LICENSE)

**Manage a UniFi Network from Kubernetes.** Networks and VLANs, Wi-Fi, firewall zones and
policies, ACLs, DNS policies and traffic matching lists become custom resources: declared in
YAML, reviewed in pull requests, applied with `kubectl` or a GitOps tool such as Argo CD or
Flux, and kept in line with the console by a reconcile loop that corrects drift. An existing
site is adopted as-is: `unifictl export` writes every object as YAML and `unifictl import`
turns it into resources that take ownership without changing anything. Metrics, a Grafana
dashboard and alert rules ship in the Helm chart.

Under the hood: Rust tooling for the [UniFi Network Integration API](https://developer.ui.com/network/),
a Rust client, a command-line exporter, and a Kubernetes operator built on
[kube-rs](https://kube.rs/) that follows [Crossplane](https://www.crossplane.io/)
managed-resource conventions.

**Documentation:** [vcc-sh.github.io/unifi-operator](https://vcc-sh.github.io/unifi-operator/).
**Install:** `helm install unifi-operator oci://ghcr.io/vcc-sh/charts/unifi-operator --namespace unifi-system --create-namespace`

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc. "UniFi" and "Ubiquiti" are
trademarks of Ubiquiti Inc.

## Crates

| Crate | What it is |
|---|---|
| [`unifi-api`](crates/unifi-api) | Hand-written client over types generated from Ubiquiti's OpenAPI document, with a connection builder, retries, optional metrics, one error type, and pagination. |
| [`unifictl`](crates/unifictl) | CLI: `info`, `sites`, `export` (every configuration object of a site as a directory of YAML files) and `import` (an export as custom resources that adopt those objects). |
| [`unifi-operator`](crates/unifi-operator) | Kubernetes operator: ten CRDs (`ProviderConfig` plus nine managed kinds) and their controllers; `crds` prints the manifests. |
| [`charts/unifi-operator`](charts/unifi-operator) | Helm chart: CRDs, RBAC, Deployment. |

**Documentation:** [vcc-sh.github.io/unifi-operator](https://vcc-sh.github.io/unifi-operator/) (built from `docs/`) has the getting-started
guide, architecture diagrams, the `unifictl` and secrets guides, worked examples per kind, and
the field-by-field CRD reference. [docs/DESIGN.md](docs/DESIGN.md) records the design decisions;
[AGENTS.md](AGENTS.md) is what to read before changing code.

## Requirements

- A console running UniFi Network **10.1 or later** (the Integration API's write endpoints for
  networks, firewall zones and policies, and DNS arrived in 10.0 and 10.1). Reads work on 9.x,
  with fewer endpoints.
- An API key. On UniFi OS 5 and later it is created from the console's **Integrations** page
  (a sidebar entry of the console, outside the Network application); on earlier releases under
  Network → Settings → Control Plane → Integrations. The key inherits the permissions of the
  account that created it, so create it from a read-only account for observe-only use.
- Rust 1.91 or later to build.

## Quick start

```sh
cargo build --release

export UNIFI_CONSOLE=https://192.0.2.1
export UNIFI_API_KEY_FILE=~/.config/unifi/api-key    # or UNIFI_API_KEY=...
unifictl info --insecure                             # --insecure: factory self-signed certificate
unifictl sites --insecure
unifictl export --insecure --out ./export
unifictl import ./export --namespace unifi --out ./manifests   # Observe-only resources adopting by id
                                                                # + built-in zones and default network
```

`export` writes one YAML file per network, WiFi broadcast, firewall zone and policy, firewall
policy ordering, DNS policy, ACL rule, traffic matching list, RADIUS profile, VPN server and
tunnel, WAN and device tag. Passphrases and shared secrets are redacted unless
`--include-secrets` is given. Re-running into the same directory overwrites and prunes, so the
directory can live in a (private) git repository and show configuration drift as diffs. Files
are named after the object; firewall policies sharing a name are told apart by their zone pair
(`block-internet-out--internal-external`), anything else by id.

The export contains your network's addressing, VLANs and firewall rules. Keep it private.

Documentation, including a field-by-field CRD reference and JSON schemas for editor completion,
is published from `docs/` to [vcc-sh.github.io/unifi-operator](https://vcc-sh.github.io/unifi-operator/) (see `docs/schemas.md`).

## Operator

```sh
helm install unifi-operator charts/unifi-operator -n unifi-system --create-namespace \
  --set image.tag=<short sha or latest>
kubectl apply -f examples/providerconfig.yaml      # after filling in the console and key
kubectl apply -f examples/firewallzone.yaml
kubectl get unifi -n unifi-system                  # every managed kind, with Ready/Synced/UpToDate
```

The operator logs one JSON object per line on stdout (`logging.format: text` for a terminal),
filtered by `RUST_LOG` (`logging.filter`, default `info,kube=warn`); every line of a reconcile
carries the kind, resource name and namespace in its span. Ship the pod log with the cluster's collector.

Every managed kind (`Network`, `WifiBroadcast`, `FirewallZone`, `FirewallPolicy`,
`FirewallPolicyOrdering`, `DnsPolicy`, `AclRule`, `AclRuleOrdering`, `TrafficMatchingList`)
has the same shape:

- `spec.forProvider` is the API's create/update body, with `…Ref`/`…Refs` fields next to every
  `…Id`/`…Ids` that name another resource by its Kubernetes name instead of its console id.
- `spec.managementPolicies` decides what the operator may do: `["Observe"]` only reads and
  reports differences in the `UpToDate` condition; `["Observe", "Update"]` also writes them
  back; `["*"]` may create and delete too. Each resource chooses for itself, so a console can
  be adopted one object at a time.
- `spec.deletionPolicy` defaults to `Orphan`: deleting a resource never deletes anything on the
  console unless `Delete` is set and allowed.
- `status.atProvider` is the console's current object (secrets redacted); `status.externalName`
  its id. An existing object is adopted by setting the `unifi.vcc.sh/external-name` annotation,
  or automatically when a create is attempted and an object with the same name already exists.
  A create whose result was lost leaves `Ready=False/CreateIncomplete` with instructions rather
  than a second object.

The operator talks to the console through a `ProviderConfig` that names a Secret holding the
API key. Field names and enum values in `forProvider` are validated by the CRD schema; which
fields go together (for example a `GATEWAY` network's `ipv4Configuration`) is validated by the
operator, which reports a schema mismatch in the `Synced` condition.

WiFi passphrases and pre-shared keys are read from Secrets: every secret-valued field of the API
body has a `…SecretRef` sibling in `forProvider`, for example
`securityConfiguration.passphraseSecretRef: {name: wifi, key: home}`, resolved at reconcile time
in the resource's namespace and never written to the resource or its status.

## Using the client

```rust
use unifi_api::{ApiKey, Client, ConsoleAddress, op};

let console = ConsoleAddress::parse("https://192.0.2.1")?; // https:// and the API path are inferred
let client = Client::builder(console, ApiKey::try_new(api_key)?)
    .accept_invalid_certs(true)
    .build()?;
let site_id = client.site_id(None).await?;        // the one site of a single-site console

let zones = client
    .collect_all(op::GetFirewallZones { site_id, query: Default::default() })
    .await?;
```

Every operation in the API document is a struct in `unifi_api::op`, named after its `operationId`,
with its path parameters as fields and its request body and response types attached.
`client.execute(op)` sends one; `client.collect_all(op)` walks a paged one. The `operationId` is
the `path` label on the client's metrics. The generator panics at build time on a document shape
it does not know, so a spec update outside the known shapes fails loudly. The request and
response types are under `unifi_api::types`. Failures come back as one `Error` type with the
console's error body decoded. Every method except POST is retried on timeouts, connection
errors, 408 and 5xx (two retries by default; `ClientBuilder::retry` tunes or disables this). The
timeout is per attempt, so a retried request can take up to three timeouts plus backoff. POST is
never retried, because a create that timed out may already have succeeded. 429 is not retried
either; the operator honours `Retry-After` itself.

## Compatibility

| unifi-api | API document | Tested against Network |
|---|---|---|
| 0.1 | 11.1.61 | 11.1.61 (export; operator read path) |

The document version is `unifi_api::SPEC_VERSION`. The client sends what the document
describes; a console running an older release answers 404 for endpoints it does not have.
Where a console is known to answer something the document rules out, `build.rs` relaxes the
document (see `crates/unifi-api/specs/README.md`, "Known deviations"); `unifictl export` saves
any new such response as `_undecodable.json` so it can be reported.

## Development

```sh
cargo +nightly fmt --all -- --config imports_granularity=crate,group_imports=StdExternalCrate
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
scripts/check-crds.sh            # the chart's CRDs must match the binary's output
scripts/check-release.sh v0.2.0  # before tagging: workspace and chart versions match the tag
```

The end-to-end test in `crates/unifi-operator/tests/e2e.rs` runs when
`UNIFI_OPERATOR_E2E_KUBECONFIG` points at a cluster (a throwaway k3s in Docker is enough) and
mocks the console; without the variable it passes trivially.

The request and response types are regenerated at build time from
`crates/unifi-api/specs/`. To move to a newer API document, drop the new file in, point `SPEC` in `build.rs` at it, and build; see
`crates/unifi-api/specs/README.md`.

## License

Apache-2.0. See [LICENSE](LICENSE).

## Releasing

The operator, `unifictl` and the chart share one version. To release: set `version` in the
workspace `Cargo.toml` and both `version` and `appVersion` in `charts/unifi-operator/Chart.yaml`,
merge, then push a `vX.Y.Z` tag. The publish workflow checks the three agree, builds the binaries
for both architectures, pushes the image as `ghcr.io/vcc-sh/unifi-operator:vX.Y.Z`, publishes the
chart to `oci://ghcr.io/vcc-sh/charts/unifi-operator`, and creates the GitHub Release with the
binaries, the chart and an `install.yaml`.
