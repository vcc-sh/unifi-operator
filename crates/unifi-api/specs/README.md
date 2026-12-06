# API documents

Ubiquiti publishes the Integration API's OpenAPI document per Network release at
`https://developer.ui.com/network/v<version>/openapi.json`. Files here are those downloads,
unmodified; the build script adjusts them in memory (see `../build.rs` for the list).

| File | Source | Notes |
|---|---|---|
| `network-v11.1.61.json` | `https://developer.ui.com/network/v11.1.61/openapi.json` | 79 operations, 386 schemas |

## Updating

1. Download the new document into this directory, keeping the `network-v<version>.json` name.
2. Point `SPEC` in `../build.rs` at it and update `SPEC_VERSION` in `../src/lib.rs`.
3. `cargo build -p unifi-api`. Generation failures name the schema; extend the normalizer in
   `build.rs` rather than editing the document.
4. `cargo test --workspace`. If a page type was added, register it in `src/page.rs`.
5. Record the change in the compatibility table of the repository README.

## Known deviations

Consoles sometimes send responses the document rules out (for example an empty object where a
required field is promised). These are listed in `KNOWN_DEVIATIONS` in `build.rs`, which relaxes
the document before code generation so the client keeps decoding. When `unifictl export` hits a
new one it saves the offending response body as `_undecodable.json` next to the export; compare it
with the schema, add an entry, and consider reporting it upstream.
