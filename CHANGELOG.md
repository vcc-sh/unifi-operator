# Changelog

All notable changes to this project are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The operator, `unifictl` and the Helm chart share
one version.

## [Unreleased]

### Added

- The chart's changelog on Artifact Hub: the publish workflow writes this file's section for the
  release into the `artifacthub.io/changes` annotation, and a release without a section fails
  the version check.
- `NOTICE`, naming the copyright holder as The vcc.sh Authors. The `LICENSE` boilerplate,
  the README and the docs footer say the same.

## [0.1.3] - 2026-12-07

### Added

- `values.schema.json` in the chart: Helm rejects unknown keys and wrong types at install.
- The chart on GHCR is signed with Sigstore (keyless, from the publish workflow's identity).

## [0.1.2] - 2026-12-07

### Changed

- Image base is `distroless/static-debian13`. Debian 12 moved to long-term support in 2026
  and its tzdata and ca-certificates packages now trail the Debian 13 ones that scanners
  compare against.

## [0.1.1] - 2026-12-07

### Added

- Chart README and icon, shown on Artifact Hub, and the Artifact Hub repository metadata
  that marks the chart as published by vcc.sh.
- `CHANGELOG.md` and `SECURITY.md`.
- Per-crate READMEs; the repository README now tells the operator's story.

### Changed

- Binaries are statically linked (musl) and the image is built on `distroless/static`, which
  removes the Debian libc, OpenSSL and gcc runtime packages the 0.1.0 image carried and every
  vulnerability a scanner reported against them. Release tarballs are named
  `*-unknown-linux-musl.tar.gz`.
- Documentation site, chart and image addresses moved to GitHub and GHCR
  (`ghcr.io/vcc-sh/unifi-operator`, `oci://ghcr.io/vcc-sh/charts/unifi-operator`).
- The image manifest list carries only the two platforms, without provenance attestations.

## [0.1.0] - 2026-12-07

First release.

### Added

- Operator with ten custom resource kinds under `network.unifi.vcc.sh/v1alpha1` and
  `unifi.vcc.sh/v1alpha1`: `ProviderConfig`, `Network`, `WifiBroadcast`, `FirewallZone`,
  `FirewallPolicy`, `FirewallPolicyOrdering`, `DnsPolicy`, `AclRule`, `AclRuleOrdering` and
  `TrafficMatchingList`, following Crossplane managed-resource conventions
  (`managementPolicies`, `deletionPolicy`, `status.atProvider`, external-name adoption).
- `unifictl`: `info`, `sites`, `export` (every configuration object of a site as YAML) and
  `import` (an export as observe-only resources that adopt the console's objects).
- `unifi-api`: Rust client with types and operations generated from Ubiquiti's OpenAPI
  document (11.1.61), retries, pagination and optional Prometheus metrics.
- Helm chart on `oci://ghcr.io/vcc-sh/charts/unifi-operator` with the CRDs, RBAC and the
  Deployment; optional `ServiceMonitor`, Grafana dashboard and Prometheus alert rules.
- Multi-arch image (`linux/amd64`, `linux/arm64`) on `ghcr.io/vcc-sh/unifi-operator`, release
  binaries for both architectures, and an `install.yaml` for installs without Helm.
- Documentation site with a generated CRD reference and JSON schemas for editor completion.

[Unreleased]: https://github.com/vcc-sh/unifi-operator/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/vcc-sh/unifi-operator/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/vcc-sh/unifi-operator/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/vcc-sh/unifi-operator/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/vcc-sh/unifi-operator/releases/tag/v0.1.0
