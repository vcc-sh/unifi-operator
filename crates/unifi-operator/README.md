# unifi-operator (crate)

The Kubernetes operator: ten CRDs (`ProviderConfig` plus nine managed kinds), their
controllers, and the HTTP endpoint serving `/metrics`, `/healthz` and `/readyz`. The
[repository README](../../README.md) tells the story; this is the crate.

```sh
unifi-operator run            # the controllers; --http-addr / UNIFI_OPERATOR_HTTP_ADDR, default 0.0.0.0:8080
unifi-operator crds           # the CRD manifests on stdout (scripts/check-crds.sh keeps the chart in step)
```

Every managed kind (`Network`, `WifiBroadcast`, `FirewallZone`, `FirewallPolicy`,
`FirewallPolicyOrdering`, `DnsPolicy`, `AclRule`, `AclRuleOrdering`, `TrafficMatchingList`)
has the same shape, following [Crossplane](https://www.crossplane.io/) managed-resource
conventions:

- `spec.forProvider` is the API's create/update body, with `…Ref`/`…Refs` fields next to every
  `…Id`/`…Ids` that name another resource by its Kubernetes name instead of its console id.
- `spec.managementPolicies` decides what the operator may do: `["Observe"]` only reads and
  reports differences in the `UpToDate` condition; `["Observe", "Update"]` also writes them
  back; `["*"]` may create and delete too. Each resource chooses for itself.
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
operator, which reports a schema mismatch in the `Synced` condition. Secret-valued fields have
a `…SecretRef` sibling (`securityConfiguration.passphraseSecretRef: {name: wifi, key: home}`),
resolved at reconcile time in the resource's namespace and never written to the resource or
its status. A 429 from the console fails the reconcile and requeues after `Retry-After`.

Logs are one JSON object per line on stdout (`logging.format: text` in the chart for a
terminal), filtered by `RUST_LOG` (default `info,kube=warn`); every line of a reconcile carries
the kind, name and namespace in its span. Metrics, the dashboard and the alert rules are
described in [Metrics](https://vcc-sh.github.io/unifi-operator/metrics/).

The end-to-end test in `tests/e2e.rs` runs when `UNIFI_OPERATOR_E2E_KUBECONFIG` points at a
cluster (a throwaway k3s in Docker is enough) and mocks the console; without the variable it
passes trivially.
