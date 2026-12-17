# unifi-operator

[![CI](https://github.com/vcc-sh/unifi-operator/actions/workflows/ci.yml/badge.svg)](https://github.com/vcc-sh/unifi-operator/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/vcc-sh/unifi-operator?sort=semver)](https://github.com/vcc-sh/unifi-operator/releases/latest)
[![Artifact Hub](https://img.shields.io/endpoint?url=https://artifacthub.io/badge/repository/unifi-operator)](https://artifacthub.io/packages/helm/unifi-operator/unifi-operator)
[![Docs](https://img.shields.io/badge/docs-vcc--sh.github.io-blue)](https://vcc-sh.github.io/unifi-operator/)
[![License](https://img.shields.io/github/license/vcc-sh/unifi-operator)](LICENSE)

**Manage a UniFi Network from Kubernetes.** Networks and VLANs, Wi-Fi, firewall zones and
policies, ACLs, DNS policies and traffic matching lists are custom resources: declared in
YAML, reviewed in pull requests, applied with `kubectl` or Argo CD or Flux, and kept in line
with the console by an operator that notices drift.

Someone changed the guest VLAN in the UI on Tuesday. Which rule let the camera VLAN reach the
NAS? What did the firewall look like before the restore? A console configured by clicking
cannot answer any of that. A console whose configuration lives in git, with a controller
comparing the two, answers all of it with `git log` and `kubectl get unifi`.

The whole loop in twenty seconds: a VLAN and a Wi-Fi network applied with `kubectl`, both
reported Ready, the Wi-Fi network showing up in the console, then deleted again from the
same YAML.

![Terminal applying a Network and a WifiBroadcast; both go Ready and the Wi-Fi network appears in the UniFi console, then kubectl delete removes it again](docs/demo.gif)

The demo keeps its network to four lines. A gateway-managed VLAN with DHCP and a firewall
zone is a few more, and still reads top to bottom:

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
    mdnsForwardingEnabled: true
    zoneRef: { name: iot }
    ipv4Configuration:
      autoScaleEnabled: false
      hostIpAddress: 10.0.30.1
      prefixLength: 24
      dhcpConfiguration:
        mode: SERVER
        ipAddressRange: { start: 10.0.30.100, stop: 10.0.30.250 }
        leaseTimeSeconds: 86400
        pingConflictDetectionEnabled: true
        dnsServerIpAddressesOverride: [10.0.30.1]
```

Apply it and `kubectl get unifi -n unifi-system` lists it as Ready, with the console's own id
as its external name. Change a field and the operator updates the console; change it on the
console and the resource reports the drift.

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc. "UniFi" and "Ubiquiti" are
trademarks of Ubiquiti Inc.

## Why this exists

- **Review before apply.** A firewall policy is a pull request. The reviewer sees the exact
  rule, the zones it joins and where it lands in the ordering before anything touches the
  console.
- **Drift is a condition, not a surprise.** Every resource carries an `UpToDate` condition
  naming the fields that differ from the console. Depending on the policy you chose for that
  object, the operator reports the difference or puts it back.
- **Adopt, do not rebuild.** `unifictl export` writes what the console has today and
  `unifictl import` turns it into resources that only observe. The first apply changes nothing.
  Widen the management policies one object at a time, when you are ready.
- **Nothing is deleted by accident.** `deletionPolicy` defaults to `Orphan`: deleting a resource
  never deletes anything on the console unless you say so.
- **Secrets stay secrets.** Wi-Fi passphrases and pre-shared keys are read from Kubernetes
  Secrets at reconcile time and never written to a resource, a status or a log line.
- **Generated from Ubiquiti's own API document.** The client types, the CRD schemas, the field
  documentation in `kubectl explain` and in your editor all come from the published OpenAPI
  document. A new Network release is a one-file change.

## How it works

```mermaid
flowchart LR
    G["git<br/>Network · WifiBroadcast · FirewallPolicy …"] -->|"kubectl · Argo CD · Flux"| K["Kubernetes<br/>custom resources"]
    K -->|"watch"| O["unifi-operator<br/>reconcile · diff · status"]
    O -->|"Integration API"| C["UniFi console"]
    C -->|"observe"| O
```

One operator Deployment watches ten kinds. For each resource it reads the console's object,
compares it with `spec.forProvider`, and acts within `spec.managementPolicies`: `["Observe"]`
only reports, `["Observe", "Update"]` also writes differences back, `["*"]` may create and
delete too. `status.atProvider` holds the console's current object and the conditions say
whether the two agree. References between resources (`zoneRef`, `networkRef`, …) use
Kubernetes names, so manifests read as configuration rather than a dump of console ids.

## Quickstart

Requires UniFi Network **10.1 or later** and an API key, created on the console's
**Integrations** page (Network → Settings → Control Plane → Integrations on older releases).
The key inherits the permissions of the account that created it.

```sh
helm install unifi-operator oci://ghcr.io/vcc-sh/charts/unifi-operator \
  --namespace unifi-system --create-namespace
```

Or without Helm: `kubectl apply -f https://github.com/vcc-sh/unifi-operator/releases/latest/download/install.yaml`

Connect a console:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: unifi-console
  namespace: unifi-system
stringData:
  api-key: "<key from the console's Integrations page>"
---
apiVersion: unifi.vcc.sh/v1alpha1
kind: ProviderConfig
metadata:
  name: default
  namespace: unifi-system
spec:
  console: https://192.0.2.1
  insecureSkipVerify: true           # factory self-signed certificate
  apiKeySecretRef: { name: unifi-console, key: api-key }
```

```sh
kubectl apply -f providerconfig.yaml
kubectl -n unifi-system get providerconfig default   # Ready=True with the Network version
```

Then either declare a resource like the `Network` above, or adopt the existing site:

```sh
export UNIFI_CONSOLE=https://192.0.2.1 UNIFI_API_KEY_FILE=~/.config/unifi/api-key
unifictl export --insecure --out ./export
unifictl import ./export --namespace unifi-system --out ./manifests
kubectl apply -f ./manifests          # observe-only: the console does not change
```

Every resource now reports whether the console matches it. Commit `manifests/`, let your
GitOps tool apply it, and move objects to `["Observe", "Update"]` as you take them over. The
[getting started](https://vcc-sh.github.io/unifi-operator/getting-started/) guide walks
through all of this, including monitoring and keeping the Secret in git with Sealed Secrets,
External Secrets or SOPS.

## What is in the box

| Kind | Console object |
|---|---|
| `Network` | Networks and VLANs, with DHCP and IPv6 configuration |
| `WifiBroadcast` | SSIDs, with the passphrase in a Secret |
| `FirewallZone` | Zones, including adoption of the built-in ones |
| `FirewallPolicy` | Zone-based firewall policies |
| `FirewallPolicyOrdering` | The order of the policies between a zone pair |
| `TrafficMatchingList` | IP, port and domain lists the policies refer to |
| `DnsPolicy` | DNS records and forwarding policies |
| `AclRule`, `AclRuleOrdering` | Switch ACL rules and their order |
| `ProviderConfig` | A console, its site and the Secret holding the API key |

The Helm chart installs the CRDs, RBAC and the Deployment, and behind flags a `ServiceMonitor`,
a Grafana dashboard and Prometheus alert rules; see
[Metrics](https://vcc-sh.github.io/unifi-operator/metrics/). Images are multi-arch
(`linux/amd64`, `linux/arm64`) on `ghcr.io/vcc-sh/unifi-operator`.

| Operator | API document | Tested against Network |
|---|---|---|
| 0.1 | 11.1.61 | 11.1.61 |

A console running an older release answers 404 for endpoints it does not have; reads work on
9.x with fewer endpoints.

## Also in this repository

| | |
|---|---|
| [`crates/unifi-api`](crates/unifi-api) | Rust client for the Integration API: generated types and operations over a hand-written transport, with retries and metrics. |
| [`crates/unifictl`](crates/unifictl) | Command line: inspect a console, export its configuration as YAML, import an export as resources. Standalone binaries on every release. |
| [`crates/unifi-operator`](crates/unifi-operator) | The operator itself: CRDs, controllers, `/metrics`. |
| [`charts/unifi-operator`](charts/unifi-operator) | The Helm chart. |

**Documentation:** [vcc-sh.github.io/unifi-operator](https://vcc-sh.github.io/unifi-operator/):
getting started, architecture, worked examples per kind, secrets, operating, metrics, the
field-by-field CRD reference and JSON schemas for editor completion.
[docs/DESIGN.md](docs/DESIGN.md) records the design decisions; [AGENTS.md](AGENTS.md) is what to
read before changing code, including the checks CI runs.

## Releasing

The operator, `unifictl` and the chart share one version: set `version` in the workspace
`Cargo.toml` and `version` and `appVersion` in `charts/unifi-operator/Chart.yaml`, merge, push
a `vX.Y.Z` tag. The publish workflow checks the three agree, builds the binaries for both
architectures, pushes the image and the chart to GHCR, and creates the GitHub Release with the
binaries, the chart and an `install.yaml`.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Copyright The vcc.sh Authors. Contributions are accepted under the same licence, as its section 5
provides; contributors keep the copyright in what they write.
