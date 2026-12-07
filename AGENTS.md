# Working in this repository

Read this before changing anything, whether you are a person or a coding agent. It is short on
purpose; the documents it points to hold the detail.

## What this is

A Rust workspace with three crates and a Helm chart:

| Path | Crate / artefact | Notes |
|---|---|---|
| `crates/unifi-api` | Library | Hand-written transport (`src/client.rs`: `Client::execute`/`collect_all`, retry and metrics middleware) over `types` and one `op::*` struct per operation (named after the `operationId`), both **generated at build time** from `crates/unifi-api/specs/` (Ubiquiti's OpenAPI document, vendored unmodified). `build.rs` (progenitor for `types`, its own generator for `op`, which panics on a document shape it does not handle) adjusts the document in memory and adds the `Spec…` twins with `…Ref`/`…SecretRef` fields. Never edit generated types; change `build.rs`. |
| `crates/unifictl` | Binary | `info`, `sites`, `export`, `import`. `import` is a thin CLI over `unifi_operator::import`. |
| `crates/unifi-operator` | Binary + library | CRDs (`crd/`, `kinds/`), controllers (`reconcile.rs`, `provider.rs`), reference and secret resolution (`refs.rs`, `secrets.rs`), metrics (`metrics.rs`: the registry and families; `metrics/resources.rs`: the collector over the reflector stores), the HTTP side (`http.rs`: `/metrics`, `/healthz`, `/readyz`), the import logic. `unifi-operator crds` prints the CRDs. |
| `charts/unifi-operator` | Helm chart | `templates/crds.yaml` is **generated** by `scripts/check-crds.sh --write` and checked in CI. `dashboards/unifi-operator.json` is the Grafana dashboard the gated ConfigMap ships; `check::helm` renders every `monitoring.*` flag on and validates it with `scripts/check-dashboard.py`. |
| `docs/` | mkdocs site | Published to GitHub Pages (https://vcc-sh.github.io/unifi-operator/). `reference.md` and `schemas/` are generated in CI, not committed. |

`docs/DESIGN.md` records the decisions (Crossplane conventions, why the Integration API, the
reconcile algorithm, open questions). `docs/architecture.md` explains the same for users. Read
both before touching `reconcile.rs`.

## Before you commit

```sh
cargo +nightly fmt --all -- --config imports_granularity=crate,group_imports=StdExternalCrate
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
scripts/check-crds.sh          # after any change to a CRD type: fails if crds.yaml is stale
helm lint charts/unifi-operator
```

CI (`.github/workflows/ci.yml`) runs all of them on every pull request. The import options are unstable, hence `+nightly`
for `fmt` only; the code builds on stable 1.91 or later.

## Rules that are not obvious from the code

- **Secrets never leave their guard.** Passphrases, pre-shared keys and the API key are
  `Secret`/`SecretValue`/`ApiKey`/`Sensitive` types that redact on `Debug` and zeroize on drop.
  `build.rs` types every secret-valued string property of the API document (`passphrase`,
  pre-shared keys, hotspot passwords) as `unifi_api::Secret`, so no generated type or `op` struct
  can print one through `Debug`. Do not
  `.expose()` one except to place it in a request body or a file the user explicitly asked for.
  Never log, never put in an error message, never store in `status`.
- **`forProvider` is the API body.** Do not add fields to the `Spec…` types by hand. A new
  reference field means a rule in `build.rs` so the twin, the CRD and the import stay in step.
- **The diff is one-sided and typed.** `refs::diff` compares only what `forProvider` sets.
  Lists the console stores as sets are listed in `refs::UNORDERED_LISTS`; add to it rather than
  special-casing in a kind.
- **No `unwrap`/`expect` in non-test code**, no panics reachable from runtime data. Errors are
  typed (`thiserror`) in the libraries; the binaries use `anyhow` at the top only.
- **Enums over strings** for anything with a closed set of values, derived `strum`/`serde` over
  hand-written mappings, newtypes at boundaries (`ApiKey`, `ConsoleAddress`).
- **A console object is never created twice.** The create bracket annotations and
  `CreateIncomplete` exist for that; do not weaken them to make a test easier.
- **Metric names and labels are a public contract.** Dashboards and alerts match on them: add
  series, never rename one, and never put a URL, console id, console name or Secret value in a
  label (`docs/metrics.md` lists what exists).
- **Every delete is opt-in.** `deletionPolicy` defaults to `Orphan`; cleanup only deletes when
  the policy *and* `managementPolicies` allow it *and* the kind supports create.

## Changing the API document

Drop the new file in `crates/unifi-api/specs/`, point `SPEC` in `build.rs` at it, build, and
read `crates/unifi-api/specs/README.md` ("Known deviations") before adding a relaxation. Then
`scripts/check-crds.sh --write`, review the CRD diff, and update the compatibility table in the
README.

## Documentation

- `docs/*.md` is the site; `mkdocs build --strict` must pass (CI runs it). Mermaid diagrams
  are supported.
- Examples in `docs/examples.md`, `docs/getting-started.md`, `docs/secrets.md` and
  `examples/*.yaml` must be real: they are decoded through the operator's types in CI.
- Use RFC 5737 / RFC 1918 addresses and `example.*` names in anything committed. Nothing in
  this repository describes a specific deployment.
- `docs/schemas.md` explains editor completion. If you add a kind, make sure its schema is
  picked up by `scripts/crd-schemas.py` (it reads `crds.yaml`, so normally nothing to do).

## Releasing

One version for the workspace, the chart (`version` and `appVersion`) and the tag.
`scripts/check-release.sh vX.Y.Z` verifies the three agree; the publish workflow
(`.github/workflows/publish.yml`) builds binaries and image, pushes the chart to GHCR, and
creates the GitHub Release.
