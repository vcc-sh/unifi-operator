# Security

## Reporting a vulnerability

Report vulnerabilities privately through
[GitHub security advisories](https://github.com/vcc-sh/unifi-operator/security/advisories/new)
rather than a public issue. Expect an acknowledgement within a week. Fixes ship as a patch
release with a note in the changelog; credit is given unless you ask otherwise.

The latest minor release receives fixes. There are no backports.

## What the operator holds and where

- **The console API key** lives in a Kubernetes Secret named by the `ProviderConfig`. The
  operator reads it at reconcile time and keeps it in memory in a type that is redacted in
  debug output and zeroed on drop. It is never written to a resource, a status, a log line or a
  metric label.
- **Wi-Fi passphrases and pre-shared keys** are read from Secrets named by `…SecretRef` fields
  the same way. `status.atProvider` shows the console's object with secret-valued fields
  redacted.
- **Metric labels** carry resource kinds, Kubernetes names and operation ids, never console
  addresses, object names or ids.
- **`unifictl export`** redacts secret-valued fields unless `--include-secrets` is given. The
  export still describes your addressing, VLANs and firewall rules; treat it as private.
- The API key inherits the permissions of the account that created it. For observe-only use,
  create it from a read-only account.

## Supply chain

Release binaries and images are built by the publish workflow in this repository from a
tagged commit. The binaries are statically linked (musl) and the image is
`distroless/static` with them copied in, running as a non-root user: no libc, OpenSSL or
other distribution packages are in the image, so a scan of it reports the Rust dependencies
and nothing else. `cargo audit` runs on every pull request. Releases carry SHA-256 sums of the
binaries.
