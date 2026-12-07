# unifi-api

Rust client for the UniFi Network Integration API. The request and response types
(`unifi_api::types`) are generated at build time from Ubiquiti's published OpenAPI document with
[progenitor](https://github.com/oxidecomputer/progenitor); `build.rs` also generates one struct per
operation in that document (`unifi_api::op`); the transport around them is hand-written.

Unofficial; not affiliated with Ubiquiti Inc.

- `Client::builder(ConsoleAddress, ApiKey)` configures the connection (API key header, TLS, timeout);
  both inputs are validated when parsed, so building cannot fail on configuration.
- Every operation in the document is a struct in `unifi_api::op`, named after its `operationId`
  (`GetNetworkDetails`, `CreateNetwork`, `GetFirewallZones`), with its path parameters as fields
  and its request body and response types attached. `client.execute(op)` sends one and returns
  the typed response; `client.collect_all(op)` walks a paged one. The `operationId` is the
  metrics `path` label. `info`, `sites`, `site` and `site_id` are conveniences on `Client`.
- The generator panics at build time on a document shape it does not handle, so a spec update
  outside the known shapes fails loudly rather than silently omitting operations.
- Every method except POST is retried on timeouts, connection errors, 408 and 5xx (two retries
  with exponential backoff by default). POST is never retried, because a create that timed out
  may already have succeeded and a second POST would duplicate it; 429 and other 4xx are not
  retried. `ClientBuilder::retry(RetryConfig)` tunes this and `RetryConfig::off()` disables it.
  `ClientBuilder::timeout` bounds one attempt, not the whole call: with the defaults a retried
  request can take up to three timeouts plus backoff.
- `ClientBuilder::metrics(reqwest_metered::Metrics)` records per-attempt Prometheus metrics
  (duration by status, in-flight requests, retries), labelled by operation id, never by URL.
- `types` holds the request and response types. Type hierarchies in the document (networks by
  management type, DNS policies by record type, firewall traffic filters, WiFi security
  configurations) are Rust enums with one variant per subtype. Secret-valued strings (WiFi
  passphrases, pre-shared keys, hotspot passwords) are `unifi_api::Secret`: plain on the wire,
  redacted in `Debug`, zeroized on drop.
- Every call returns `Result<T, Error>`; when a request fails the console's `Error Message`
  body is decoded into the error.
- `collect_all` pages through any paged operation.

```rust,no_run
use unifi_api::{ApiKey, Client, ConsoleAddress, op};

# async fn f() -> Result<(), Box<dyn std::error::Error>> {
let console = ConsoleAddress::parse("https://192.0.2.1")?;
let client = Client::builder(console, ApiKey::try_new("example-api-key")?).build()?;
let site_id = client.site_id(None).await?;
let zones = client
    .collect_all(op::GetFirewallZones { site_id, query: Default::default() })
    .await?;
# let _ = zones;
# Ok(())
# }
```

The document's version is `SPEC_VERSION`. How the document is adjusted before generation is
described in `build.rs`; the document itself is checked in unchanged under `specs/`.

## Compatibility

| unifi-api | API document | Tested against Network |
|---|---|---|
| 0.1 | 11.1.61 | 11.1.61 (export; operator read path) |

The client sends what the document describes; a console running an older release answers 404
for endpoints it does not have. Where a console is known to answer something the document
rules out, `build.rs` relaxes the document (see [`specs/README.md`](specs/README.md), "Known
deviations"). To move to a newer API document, drop the new file into `specs/`, point `SPEC`
in `build.rs` at it, and build.
