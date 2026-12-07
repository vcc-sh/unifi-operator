# unifi-operator

Manage a UniFi Network from Kubernetes. Networks and VLANs, Wi-Fi, firewall zones and
policies, ACLs, DNS policies and traffic matching lists are custom resources, applied with
`kubectl` or a GitOps tool and kept in line with the console by an operator that reports
drift. An existing site is adopted as-is: nothing changes until you widen a resource's
management policy.

- Source and README: <https://github.com/vcc-sh/unifi-operator>
- Documentation: <https://vcc-sh.github.io/unifi-operator/>
  ([getting started](https://vcc-sh.github.io/unifi-operator/getting-started/),
  [CRD reference](https://vcc-sh.github.io/unifi-operator/reference/),
  [metrics](https://vcc-sh.github.io/unifi-operator/metrics/))

Unofficial. Not affiliated with or endorsed by Ubiquiti Inc.

## Install

Requires UniFi Network 10.1 or later and an API key from the console's Integrations page.

```sh
helm install unifi-operator oci://ghcr.io/vcc-sh/charts/unifi-operator \
  --namespace unifi-system --create-namespace
```

Then connect a console with a Secret and a `ProviderConfig`:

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

`kubectl -n unifi-system get providerconfig default` reports `Ready=True` with the Network
version once the operator reaches the console.

## What the chart installs

The ten CustomResourceDefinitions (as templates, so upgrades update them), a ServiceAccount,
ClusterRoles and binding, the operator Deployment, and a ClusterIP Service for `/metrics`,
`/healthz` and `/readyz`. Behind flags: a `ServiceMonitor`, a Grafana dashboard ConfigMap and
a `PrometheusRule`.

```sh
helm install unifi-operator oci://ghcr.io/vcc-sh/charts/unifi-operator \
  --namespace unifi-system --create-namespace \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.prometheusRule.enabled=true
```

The monitoring objects need the Prometheus Operator CRDs (kube-prometheus-stack) and a
Grafana dashboards sidecar; without them the install fails on an unknown kind.

## Values

| Key | Default | Description |
|---|---|---|
| `image.repository` | `ghcr.io/vcc-sh/unifi-operator` | Operator image. |
| `image.tag` | `""` | Defaults to `v<appVersion>`, the release matching the chart. `latest` or a short commit sha runs a build from the default branch. |
| `image.pullPolicy` | `IfNotPresent` | |
| `crds.install` | `true` | Install the CRDs as templates. Set to `false` if another release owns them. |
| `pollInterval` | `5m` | How often an in-sync resource is re-checked against the console. |
| `logging.filter` | `info,kube=warn` | `RUST_LOG` filter. |
| `logging.format` | `json` | `json` (one object per line) or `text`. |
| `http.port` | `8080` | Port for `/metrics`, `/healthz` and `/readyz`. |
| `monitoring.serviceMonitor.enabled` | `false` | Create a `ServiceMonitor` (Prometheus Operator). |
| `monitoring.serviceMonitor.interval` | `30s` | Scrape interval. |
| `monitoring.serviceMonitor.labels` | `{}` | Extra labels, for example a Prometheus instance's release selector. |
| `monitoring.dashboard.enabled` | `false` | Create the Grafana dashboard ConfigMap. |
| `monitoring.dashboard.label` | `grafana_dashboard` | Label the Grafana sidecar selects dashboards by. |
| `monitoring.dashboard.labelValue` | `"1"` | |
| `monitoring.dashboard.annotations` | `{}` | For example the sidecar's folder annotation. |
| `monitoring.prometheusRule.enabled` | `false` | Create the alert rules (operator down, console unavailable, resources not Ready, reconcile errors, rate limited). |
| `monitoring.prometheusRule.labels` | `{}` | |
| `replicaCount` | `1` | |
| `podAnnotations` | `{}` | |
| `resources` | 20m CPU, 64Mi memory requested; 256Mi limit | |
| `serviceAccount.create` | `true` | |
| `serviceAccount.name` | `""` | Defaults to the release's full name. |
| `rbac.aggregateToDefaultRoles` | `true` | Fold the operator's kinds into the built-in `view`, `edit` and `admin` ClusterRoles. |
| `podSecurityContext`, `securityContext` | non-root uid 65532, read-only root filesystem, no capabilities, `RuntimeDefault` seccomp | |
| `nodeSelector`, `tolerations`, `affinity` | `{}`, `[]`, `{}` | |

## Verifying the chart

Every chart version is signed by the publish workflow with Sigstore. To verify before
installing:

```sh
cosign verify ghcr.io/vcc-sh/charts/unifi-operator:0.1.3 \
  --certificate-identity-regexp '^https://github.com/vcc-sh/unifi-operator/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

## Upgrading

The CRDs are templates, so `helm upgrade` updates them with the operator. The operator,
`unifictl` and the chart share a version; the image tag follows `appVersion` unless
overridden. Release notes are in the repository's
[CHANGELOG](https://github.com/vcc-sh/unifi-operator/blob/master/CHANGELOG.md).
