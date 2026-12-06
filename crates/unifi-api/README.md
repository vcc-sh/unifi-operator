# unifi-api

Rust client for the UniFi Network Integration API, generated at build time from Ubiquiti's
published OpenAPI document with [progenitor](https://github.com/oxidecomputer/progenitor).

Unofficial; not affiliated with Ubiquiti Inc.

- `Client::builder(ConsoleAddress, ApiKey)` configures the connection (API key header, TLS, timeout);
  both inputs are validated when parsed, so building cannot fail on configuration.
- `Client::raw()` is the generated client: one builder per API operation, named after its
  `operationId` (`get_firewall_zones`, `create_network`, `update_firewall_policy_ordering`, …).
- `types` holds the request and response types. Type hierarchies in the document (networks by
  management type, DNS policies by record type, firewall traffic filters, WiFi security
  configurations) are Rust enums with one variant per subtype.
- `ApiResponse::api()` turns a builder's `send()` future into `Result<T, Error>`, decoding the
  console's `Error Message` body when a request fails.
- `collect_all` pages through any list endpoint.

The document's version is `SPEC_VERSION`. How the document is adjusted before generation is
described in `build.rs`; the document itself is checked in unchanged under `specs/`.
