# Metrics

The operator exposes Prometheus metrics for the console API traffic it generates, the reconciles
it runs and the state of the resources it manages, and the chart can install the pieces that
turn them into a dashboard and alerts.

## Enabling

The operator always serves metrics; what the chart installs beyond the Service is opt-in,
because each object needs something the cluster may not have. Turn the three on at install or
upgrade time:

```sh
helm upgrade --install unifi-operator charts/unifi-operator \
  --namespace unifi-system --create-namespace \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.dashboard.annotations.grafana_folder=UniFi \
  --set monitoring.prometheusRule.enabled=true
```

or in a values file (`helm upgrade --install ... -f values.yaml`), which also shows the knobs:

```yaml
http:
  port: 8080                 # /metrics, /healthz and /readyz; a ClusterIP Service always exposes it
monitoring:
  serviceMonitor:
    enabled: true            # needs the Prometheus Operator CRDs
    interval: 30s
    labels: {}               # whatever your Prometheus selects ServiceMonitors by
  dashboard:
    enabled: true            # a ConfigMap for the Grafana sidecar
    label: grafana_dashboard
    labelValue: "1"
    annotations: {}          # for example the sidecar's folder annotation
  prometheusRule:
    enabled: true            # needs the Prometheus Operator CRDs
    labels: {}
```

The ServiceMonitor and PrometheusRule need the Prometheus Operator's `monitoring.coreos.com`
CRDs and a Prometheus that selects them (kube-prometheus-stack selects everything when its
`*SelectorNilUsesHelmValues` settings are false; otherwise put its selector labels under
`labels`). The dashboard ConfigMap needs a Grafana dashboards sidecar watching the label; with
the folder annotation it lands in that folder, without it at Grafana's top level. Argo CD and
Flux users set the same keys in the Application or HelmRelease values.

Without the Prometheus Operator, scrape the Service's `http` port at `/metrics` with your own
configuration. The ServiceMonitor sets `honorLabels: true`: the provider and per-resource
series carry the *resource's* `namespace`, and without it Prometheus would rename that label to
`exported_namespace` in favour of the pod's. Do the same in a hand-written scrape config.

## Endpoints

| Path | Answer |
|---|---|
| `/metrics` | The registry in OpenMetrics text format. |
| `/healthz` | `200 ok` while the process runs (the liveness probe). |
| `/readyz` | `200 ready` once every controller is running; `503 not ready` from the moment shutdown begins, so the Service stops routing to a draining pod (the readiness probe). |

The address is `--http-addr` / `UNIFI_OPERATOR_HTTP_ADDR` (default `0.0.0.0:8080`; the chart
derives it from `http.port`). A bind failure is a startup error: the pod restarts rather than
running without metrics.

## Metrics

Everything is prefixed `unifi_operator_`. Names and labels are a contract that dashboards and
alerts match on: new series are added, existing ones are never renamed.

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `reconciles_total` | counter | `kind`, `outcome` ∈ `ok`, `error`, `paused` | Every reconcile, by how it ended. |
| `reconcile_duration_seconds` | histogram | `kind` | How long a reconcile took, paused ones included. |
| `reconcile_errors_total` | counter | `kind`, `reason` | Failed reconciles; `reason` is the error class (`kube`, `api`, `provider`, `invalid`, `unresolved_ref`, `unresolved_secret`, `serde`, `finalizer`). Counted once per failed reconcile, not per retry attempt. |
| `external_actions_total` | counter | `kind`, `action` ∈ `create`, `update`, `delete` | Console objects the operator changed. |
| `resources` | gauge | `kind`, `condition` ∈ `Ready`, `Synced`, `UpToDate`, `status` ∈ `true`, `false`, `unknown` | How many resources of a kind have each condition in each state. Every combination is present, zero included. |
| `resource_condition` | gauge 0/1 | `kind`, `namespace`, `name`, `condition` | One resource's condition: 1 for True, 0 for False. Absent while the condition is Unknown or not yet set. |
| `resource_last_reconcile_timestamp_seconds` | gauge | `kind`, `namespace`, `name` | Unix time of the resource's last completed reconcile. Removed when the resource leaves the cluster. |
| `provider_ready` | gauge 0/1 | `namespace`, `name` | Whether the ProviderConfig's console answered the last check. |
| `provider_info` | gauge 1 | `namespace`, `name`, `application_version` | The console's Network application version. Absent while the provider is unreachable. |
| `controller_stream_errors_total` | counter | `kind` | Watch stream errors (not reconcile failures). |

The console client's series sit under `unifi_operator_http_client_`:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `request_duration_seconds` | histogram | `module`, `method`, `path`, `status_code` | One observation per attempt; `path` is the operation id (`listSites`, `updateNetwork`, …), `status_code` the HTTP status or `error` for a transport failure. |
| `active_requests` | gauge | `module`, `method`, `path` | Attempts in flight. |
| `retries_total` | counter | `module`, `method`, `path` | Retried attempts: 408, 5xx and transport failures on non-`POST` requests. A 429 is never retried at this layer; it fails the reconcile (`reason="api"`), which is requeued after the console's `Retry-After`. |

`resources` and `resource_condition` are read from the controllers' caches at scrape time, so
they are exact and a deleted resource disappears on the next scrape.

## Multi-console

Every ProviderConfig gets its own console client, and that client records under
`module="<namespace>/<name>"` of the ProviderConfig. With several consoles the dashboard's
console-API panels and the rate-limit alert tell you which one is slow or throttling.

## No secrets or console names in labels

Labels never carry a URL, a console id, a site name, a console object's name or anything from
a Secret. The only console-derived label value is `application_version`, a bounded version
string. Resource `namespace` and `name` are Kubernetes names you chose.

## Dashboard

`monitoring.dashboard.enabled` installs a ConfigMap holding the **UniFi Operator** dashboard
(uid `unifi-operator`) for the Grafana sidecar to pick up. It has a data source variable and
namespace/pod variables (the operator's own namespace and pod), and four rows. The operator
works in waves, every resource once per poll interval and little in between, so the panels
show counts per interval and totals over the selected range rather than per-second rates, and
anything that should be zero reads as a green 0 rather than "No data".

1. **Console API.** Totals over the range (requests, 429s, transport failures, retries, p95,
   in flight), requests per interval by operation, non-2xx responses by operation, p50/p95/p99
   latency and a p95-by-operation table. Any 429 is the console throttling you (each one fails
   a reconcile, which comes back after `Retry-After`); retries are 408/5xx and transport
   failures; a latency step is the console, not the operator.
2. **Reconciles.** Totals over the range (reconciles, failed, paused, console changes, stream
   errors, p95 duration), reconciles per interval by kind, p95 duration by kind, errors by kind
   and reason, console changes by kind and action. Updates are drift being corrected: a steady
   stream of them means something else keeps changing the same objects.
3. **Resources.** Managed / Ready / not Ready / Unknown counts, provider readiness and the
   Network application version, Ready per kind, a table of the resources that are not Ready
   right now, Ready resources over time, and the age of the oldest reconcile per kind (a
   climbing line is a resource that is no longer being reconciled).
4. **Pod.** CPU, memory working set, network and container restarts (needs cAdvisor and
   kube-state-metrics series, as in kube-prometheus-stack).

## Alerts

`monitoring.prometheusRule.enabled` installs one rule group, `unifi-operator`:

| Alert | Fires when | What it means |
|---|---|---|
| `UnifiOperatorDown` (critical) | `up == 0`, or no `up` series at all, for 5 m | No successful scrape: the pod crashed or is not Ready, or no target is selected (a ServiceMonitor your Prometheus does not select produces no `up` series, which `absent()` catches). The `job` label is the Service name, the Prometheus Operator's default. |
| `UnifiOperatorProviderUnavailable` | `provider_ready == 0` for 10 m | The console behind a ProviderConfig has not answered: unreachable, rejecting the API key, or the Secret is missing. Nothing using that provider is being reconciled. |
| `UnifiOperatorResourcesNotReady` | `resources{condition="Ready",status="false"} > 0` for 30 m | Resources have been `Ready=False` for half an hour. `kubectl get <kind> -A` and the status message say why ([operating](operating.md#troubleshooting)). |
| `UnifiOperatorReconcileErrors` | any `reconcile_errors_total` rate for 15 m | Reconciles keep failing with the same reason; the `reason` label narrows it, the logs name the resource. |
| `UnifiOperatorRateLimited` | 429 responses for 15 m | The console is throttling the operator. Raise `pollInterval`, or look for another client hammering the same console. |

Thresholds are defaults; edit the rendered PrometheusRule or disable the group and write your
own against the same series.
