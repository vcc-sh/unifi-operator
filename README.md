# unifi-operator

Rust tooling for the [UniFi Network Integration API](https://developer.ui.com/network/): a
generated client, a command-line exporter, and (in progress) a Kubernetes operator that manages
UniFi Network configuration as custom resources following
[Crossplane](https://www.crossplane.io/) managed-resource conventions.

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc. "UniFi" and "Ubiquiti" are
trademarks of Ubiquiti Inc.

## Crates

| Crate | What it is |
|---|---|
| [`unifi-api`](crates/unifi-api) | Client generated from Ubiquiti's OpenAPI document, plus a connection builder, one error type, and pagination. |
| [`unifictl`](crates/unifictl) | CLI: `info`, `sites`, and `export`, which writes every configuration object of a site to a directory of YAML files. |

The operator crate is not here yet; see [docs/DESIGN.md](docs/DESIGN.md) for what it will do.

## Requirements

- A console running UniFi Network **10.1 or later** (the Integration API's write endpoints for
  networks, firewall zones and policies, and DNS arrived in 10.0 and 10.1). Reads work on 9.x,
  with fewer endpoints.
- An API key: Settings → Control Plane → Integrations → Create API Key. The key inherits the
  permissions of the account that created it.
- Rust 1.91 or later to build.

## Quick start

```sh
cargo build --release

export UNIFI_CONSOLE=https://192.0.2.1
export UNIFI_API_KEY_FILE=~/.config/unifi/api-key    # or UNIFI_API_KEY=...
unifictl --insecure info                             # --insecure: factory self-signed certificate
unifictl --insecure sites
unifictl --insecure export --out ./export
```

`export` writes one YAML file per network, WiFi broadcast, firewall zone and policy, firewall
policy ordering, DNS policy, ACL rule, traffic matching list, RADIUS profile, VPN server and
tunnel, WAN and device tag. Passphrases and shared secrets are redacted unless
`--include-secrets` is given. Re-running into the same directory overwrites and prunes, so the
directory can live in a (private) git repository and show configuration drift as diffs.

The export contains your network's addressing, VLANs and firewall rules. Keep it private.

## Using the client

```rust
use unifi_api::{ApiResponse, Client, collect_all};

let client = Client::builder("https://192.0.2.1", api_key)
    .accept_invalid_certs(true)
    .build()?;
let site = client.site_id(None).await?;           // the one site of a single-site console

let zones = collect_all(|offset, limit| {
    client.raw().get_firewall_zones().site_id(site).offset(offset).limit(limit).send().api()
}).await?;
```

`client.raw()` is the generated client: every operation in the API document is a builder named
after its `operationId`, under `unifi_api::types` are the request and response types. `.api()`
turns a builder's `send()` into a `Result` with the console's error body decoded.

## Compatibility

| unifi-api | API document | Tested against Network |
|---|---|---|
| 0.1 | 11.1.61 | not yet recorded |

The document version is `unifi_api::SPEC_VERSION`. The client sends what the document
describes; a console running an older release answers 404 for endpoints it does not have.

## Development

```sh
cargo +nightly fmt --all -- --config imports_granularity=crate,group_imports=StdExternalCrate
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

The client is regenerated at build time from `crates/unifi-api/specs/`. To move to a newer API
document, drop the new file in, point `SPEC` in `build.rs` at it, and build; see
`crates/unifi-api/specs/README.md`.

## License

Apache-2.0. See [LICENSE](LICENSE).
