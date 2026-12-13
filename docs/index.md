# unifi-operator

**Manage a UniFi Network from Kubernetes.** Networks and VLANs, Wi-Fi, firewall zones and
policies, DNS policies, ACLs and traffic matching lists are declared in YAML, reviewed in pull
requests, applied with `kubectl` or a GitOps tool such as Argo CD or Flux, and reconciled
against the console by an operator written in Rust against Ubiquiti's official
[Integration API](https://developer.ui.com/network/). An existing site is adopted as-is with
`unifictl`, without changing anything on the console.

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc. "UniFi" and "Ubiquiti" are
trademarks of Ubiquiti Inc.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: Network
metadata:
  name: iot
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT
    enabled: true
    management: GATEWAY
    vlanId: 30
    isolationEnabled: true
    internetAccessEnabled: true
    ipv4Configuration:
      autoScaleEnabled: false
      hostIpAddress: 10.0.30.1
      prefixLength: 24
      dhcpConfiguration:
        mode: SERVER
        ipAddressRange: { start: 10.0.30.100, stop: 10.0.30.250 }
```

## Why

A UniFi console is configured by clicking. That works until you want to know *what changed last
Tuesday*, review a firewall rule before it goes live, rebuild a site after a failed restore, or
keep two sites in step. Those are the problems Kubernetes and GitOps already solve for
everything else in a cluster: a declared desired state in git, a controller that notices drift,
a status that says whether reality matches.

This project brings the console into that loop:

- **Review before apply.** A firewall policy is a merge request. A reviewer sees the exact rule,
  the zones it joins, and the ordering it lands in, before anything touches the console.
- **Drift is a condition, not a surprise.** Every resource carries an `UpToDate` condition
  naming the fields that differ. Someone changed the guest VLAN in the UI? `kubectl get unifi`
  tells you, and the operator either reports it or puts it back, depending on the policy you
  chose for that object.
- **Adopt, do not rebuild.** `unifictl export` writes what the console has today; `unifictl
  import` turns it into resources that *observe only*. The first apply changes nothing. You
  widen the management policies one object at a time, when you are ready.
- **Secrets stay secrets.** WiFi passphrases live in Kubernetes Secrets (sealed, external, or
  SOPS-encrypted, your choice) and are read at reconcile time. They never appear in a resource,
  a status, or a log line.
- **Generated from the source of truth.** The client's request and response types, the CRD schemas, the field
  documentation in `kubectl explain` and in your editor all come from Ubiquiti's own OpenAPI document. A new
  Network release is a one-file change.

## What is in the box

| Component | What it does |
|---|---|
| **unifi-operator** | Ten CRDs (`ProviderConfig` plus nine managed kinds) and their controllers, following [Crossplane](https://www.crossplane.io/) managed-resource conventions: `forProvider`, `managementPolicies`, `deletionPolicy`, `status.atProvider`, external names. Runs on any cluster; Crossplane is not required. |
| **unifictl** | Command-line companion: `export` a site to a directory of YAML, `import` that export as custom resources, plus `info` and `sites`. |
| **unifi-api** | Rust client over types and per-operation structs generated from the API document, with a connection builder, retries, one error type that carries `Retry-After`, and pagination. Usable on its own. |
| **Helm chart** | CRDs, RBAC (with aggregation into `view`/`edit`/`admin`), hardened Deployment. |

## Where to go next

<div class="grid cards" markdown>

- **[Getting started](getting-started.md)**: install the chart, connect a console, declare a
  first resource, adopt an existing site.
- **[Architecture](architecture.md)**: how a resource becomes an API call, with diagrams of the
  components and the reconcile loop.
- **[unifictl](unifictl.md)**: export, import, and the git workflow around them.
- **[Secrets](secrets.md)**: the API key and WiFi passphrases with Sealed Secrets, External
  Secrets Operator, or SOPS.
- **[Examples](examples.md)**: one worked manifest per kind, and a GitOps repository layout.
- **[Operating](operating.md)**: conditions, policies, annotations, logs, troubleshooting.
- **[Schemas and editor support](schemas.md)**: completion and validation in your IDE and CI.
- **[CRD reference](reference.md)**: every field of every kind.

</div>

## Requirements

- A console running UniFi Network **10.1 or later** for the write path (networks, zones,
  policies and DNS gained write endpoints in 10.0 and 10.1). Reads work on 9.x with fewer
  endpoints.
- A **UniFi OS console**: console hardware or UniFi OS Server. The legacy self-hosted Network
  Application cannot create Integration API keys.
- An **API key**, created on the console's Integrations page. The key inherits the permissions
  of the account that created it, so a read-only account gives an observe-only key.
- A Kubernetes cluster and Helm 3.

## Status

Pre-1.0. The resource shapes follow the API document and may change when it does; every
release records the Network versions it was tested against. See [Design](DESIGN.md) for the
decisions and the open questions.
