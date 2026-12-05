# Design

UniFi Network configuration as Kubernetes resources, reconciled by a controller written in
Rust against Ubiquiti's Integration API. This document records the decisions; the README says
how to use what exists.

## Goals

1. Declare networks, WiFi, firewall zones and policies, DNS records and the other objects the
   Integration API can write as custom resources, and have the controller keep the console
   matching them.
2. Adopt an existing console without recreating anything: export what is there, commit it,
   then let the controller observe before it is allowed to change.
3. Survive API churn: the client is generated from Ubiquiti's own document, and each release
   of this project records the Network versions it was tested against.

Non-goals: the legacy `/api/s/<site>/rest` controller API that the Terraform providers use, the
cloud connector (`api.ui.com`), UniFi Protect, Access or Talk.

## Why the Integration API

Ubiquiti publishes an OpenAPI document for it, versions it with the Network application, and
documents each endpoint's availability by release. It is the only supported, key-authenticated
surface. Its limits shape v1:

- Create and update for networks, WiFi broadcasts, firewall zones and policies, policy ordering,
  DNS policies, ACL rules and traffic matching lists. Everything else (devices, clients, WANs,
  VPN, RADIUS profiles, switching) is read-only or action-only.
- No fixed-IP assignment for clients, no port profiles, no device settings.
- Only success responses are documented; errors share one body shape (`Error Message`).

Objects the API cannot write are exposed read-only (observe) so they can still be referenced,
for example a network's id in a WiFi broadcast.

## Workspace

```
crates/unifi-api        generated client + builder, error, pagination   (library, published)
crates/unifictl         CLI: info, sites, export                        (binary)
crates/unifi-operator   CRDs and controllers                            (binary; planned)
charts/unifi-operator   Helm chart                                      (planned)
```

`unifi-api` regenerates the client at build time from the vendored document. The document is
committed unmodified; `build.rs` applies the adjustments the generator needs (OpenAPI version
label, inheritance flattened to tagged unions, mistyped literals, identifier-safe names). This
keeps the upstream diff reviewable and makes a version bump a one-file change.

## Custom resources

API group `unifi.homelab.dev`, version `v1alpha1`, namespaced. Kinds follow the API's nouns:
`Network`, `WifiBroadcast`, `FirewallZone`, `FirewallPolicy`, `FirewallPolicyOrdering`,
`DnsPolicy`, `AclRule`, `AclRuleOrdering`, `TrafficMatchingList`, plus `ProviderConfig`.

Each managed resource follows the Crossplane conventions so that tooling and habits carry over:

```yaml
apiVersion: unifi.homelab.dev/v1alpha1
kind: FirewallZone
metadata:
  name: iot
  annotations:
    crossplane.io/external-name: 3f2b…          # console id; set to adopt an existing object
spec:
  providerConfigRef: { name: default }
  managementPolicies: ["*"]                       # or ["Observe"], ["Observe", "Update"], …
  deletionPolicy: Orphan | Delete                 # default Orphan: deleting the CR never removes console objects unless asked
  forProvider:
    name: IoT
    networkRefs: [{ name: iot-lan }]              # resolved to networkIds via the Network CRs
status:
  atProvider: { … the console's current object … }
  conditions:
    - { type: Synced, status: "True", reason: ReconcileSuccess }
    - { type: Ready,  status: "True", reason: Available }
```

`spec.forProvider` mirrors the API's create/update body, in Rust the same generated types with
cross-resource references added (`networkRefs`, `zoneRef`) that resolve to ids at reconcile
time. `status.atProvider` is the API's response object.

Why Crossplane conventions rather than a Crossplane provider: a Crossplane provider must be
written against crossplane-runtime (Go) and packaged as an xpkg; this controller is kube-rs and
can run on a cluster without Crossplane installed. The field shapes are the same, so a later
xpkg wrapper or Crossplane composition can consume these kinds unchanged.

`ProviderConfig` points at a Secret holding the console URL, API key and, optionally, the
console's CA certificate; a flag allows the factory self-signed certificate. One console may
host several sites; a `ProviderConfig` names one site.

## Reconciliation

Standard kube-rs controller per kind, finalizer per object, exponential backoff on API errors,
periodic requeue (default 5 minutes) to detect drift.

Observe → compare → act, gated by `managementPolicies`:

1. Resolve the external id: the `crossplane.io/external-name` annotation, else `status`, else
   (if `Create` is allowed) create and record the id in the annotation.
2. GET the object. 404 with `Create` allowed: create. 404 otherwise: `Ready=False/Unavailable`.
3. Compare the API's current object with `forProvider` field by field, ignoring server-managed
   fields (`id`, `metadata.origin`, counters). Differences with `Update` allowed: PUT the full
   desired object (the API has no PATCH except for firewall policies). Differences without
   `Update`: report them in a condition and leave the console alone.
4. On deletion: `deletionPolicy: Delete` and `Delete` allowed → DELETE; otherwise just remove the
   finalizer.

Ordering kinds (`FirewallPolicyOrdering`, `AclRuleOrdering`) hold a list of refs and are
reconciled after the policies they order; a missing ref leaves `Ready=False` with the name.

Rate limits: the API returns 429 with `Retry-After`; the controller honours it and the requeue
backoff starts from it.

## Adoption

`unifictl export` writes the console's objects as YAML, one file each. A planned `unifictl
import` turns an export into custom resources with `external-name` set and
`managementPolicies: ["Observe"]`, so the first apply changes nothing. Widening the policies
to `["Observe", "Update"]` per object lets the controller take over gradually, with the diff
visible in `status` before it is applied.

Secrets (WiFi passphrases, RADIUS secrets) are never written to `status.atProvider`; in
`forProvider` they are `secretKeyRef`s.

## Compatibility

Each release lists the Network versions it was tested against. CI runs the unit and mock tests
on every change; an end-to-end job against a containerised Network application is planned and
will run on a schedule, since the application is not redistributable and is slow to start.

## Open questions

- Whether `Network` should expose the switch-managed and unmanaged variants in v1alpha1 or only
  gateway-managed networks.
- Whether to mirror the API's ordering endpoints as separate kinds (as above) or as a `priority`
  field on each policy that the controller translates into one ordering call per zone pair.
- Multi-site: one `ProviderConfig` per site, or a `site` field per resource.
