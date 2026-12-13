# Getting started

Four steps: install the operator, give it a console, declare one resource, then bring in the
rest of the site with `unifictl`.

## 1. Install the operator

=== "From the repository"

    ```sh
    git clone <this repository>
    cd unifi-operator
    helm install unifi-operator charts/unifi-operator \
      --namespace unifi-system --create-namespace
    ```

    The chart defaults `image.tag` to `v<appVersion>`, the matching release; set it to `latest`
    or a short commit sha to run a build from the default branch.

=== "From the chart registry"

    Release tags publish the chart to GHCR as an OCI artifact:

    ```sh
    helm install unifi-operator oci://ghcr.io/vcc-sh/charts/unifi-operator \
      --namespace unifi-system --create-namespace
    ```

    The chart's `appVersion` is the image tag, so no tag override is needed. Add
    `--version X.Y.Z` to pin a release.

=== "Without Helm"

    Every release carries an `install.yaml`: the namespace, the CRDs, RBAC and the Deployment as
    the chart renders them with its defaults.

    ```sh
    kubectl apply -f https://github.com/vcc-sh/unifi-operator/releases/latest/download/install.yaml
    ```

The chart installs the CRDs as templates (so upgrades update them), a ServiceAccount, a
ClusterRole limited to the operator's own API group plus `get` on Secrets, and a Deployment
running as a non-root distroless image with a read-only root filesystem. Everything is in
`values.yaml`; the defaults are sensible for a single console.

```sh
kubectl -n unifi-system get pods
kubectl get crds | grep unifi.vcc.sh
```

The pod is Ready once every controller is running. Its metrics are a port-forward away
(`kubectl -n unifi-system port-forward svc/unifi-operator 8080` then
`curl localhost:8080/metrics`).

### With monitoring

On a cluster with the Prometheus Operator and a Grafana dashboards sidecar (kube-prometheus-stack
gives you both), the chart can also install a ServiceMonitor, the Grafana dashboard and the
alert rules. All three are off by default; turn them on at install time:

```sh
helm install unifi-operator charts/unifi-operator \
  --namespace unifi-system --create-namespace \
  --set monitoring.serviceMonitor.enabled=true \
  --set monitoring.dashboard.enabled=true \
  --set monitoring.dashboard.annotations.grafana_folder=UniFi \
  --set monitoring.prometheusRule.enabled=true
```

The ServiceMonitor and PrometheusRule need the `monitoring.coreos.com` CRDs; the dashboard
needs a sidecar watching for the `grafana_dashboard` label (the folder annotation is optional,
without it the dashboard lands at Grafana's top level). [Metrics](metrics.md) lists every
series, what the dashboard shows and what each alert means.

## 2. Connect a console

### Create an API key

The operator authenticates with an Integration API key. A key inherits the permissions of the
account that creates it, and the console attributes every change made with it to that account,
so create it from an account made for the purpose:

1. On the console, open **Settings → Admins & Users** and add a **local** admin (not a UI
   account) named for the operator, for example `unifi-operator`. Give it the Network
   application only. Choose **Full Management** if the operator will create or change
   configuration, or **View Only** for an observe-only deployment: a view-only key cannot
   write even when a resource asks to.
2. Sign in as that account.
3. Open **Integrations** in the UniFi OS sidebar (UniFi OS 5 and later) or **Network → Settings →
   Control Plane → Integrations** on earlier releases, and **Create API Key**. Name it after
   the cluster that will hold it. On UniFi OS Server the page is **Network → Integrations**
   (`/network/default/integrations`); the OS-level Integrations page refuses local admins.
4. Copy the key. It is shown once.

Check it from a machine that can reach the console before it goes anywhere near the cluster:

```sh
UNIFI_CONSOLE=https://192.0.2.1 UNIFI_API_KEY_FILE=/path/to/key unifictl info --insecure
```

```text
network application 10.1.x
api document       11.1.61
```

!!! note "No console to spare?"
    [UniFi OS Server](https://help.ui.com/hc/en-us/articles/34210126298775), Ubiquiti's
    free self-hosted console, is enough for development: install it with
    `--non-interactive`, skip the UI account, and create the key as above. An empty site
    accepts `UNMANAGED` networks and Wi-Fi; gateway- and switch-managed networks, firewall
    zones and policies and DNS policies need the matching device adopted. The legacy
    self-hosted Network Application exposes the Integration API but cannot create keys.

One key per cluster makes rotation and revocation a matter of deleting the right one. Rotation
is a new key in the Secret; the operator picks it up on the next reconcile without a restart.

### Reachability and TLS

The operator calls the console over HTTPS on port 443 from inside the cluster, so the pods'
network must be allowed to reach the console (a gateway's management address, or a cloud key /
console appliance). On a segmented network that usually means a firewall rule from the
cluster's VLAN to the console on 443.

The console's factory certificate is self-signed. Either set `insecureSkipVerify: true` on the
ProviderConfig, or put the console behind a reverse proxy with a real certificate and give the
operator that hostname instead; the latter is the right choice once the setup is permanent.

### Create the ProviderConfig

Put the key in a Secret and point a `ProviderConfig` at it:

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
  console: https://192.0.2.1        # or a hostname behind a reverse proxy with a real certificate
  insecureSkipVerify: true           # factory self-signed certificate
  apiKeySecretRef:
    name: unifi-console
    key: api-key
  # site: default                    # only on multi-site consoles (name or internal reference)
```

A plain Secret is fine to start; [Secrets](secrets.md) shows the same thing with Sealed
Secrets, External Secrets Operator and SOPS for when it goes into git.

```sh
kubectl apply -f providerconfig.yaml
kubectl -n unifi-system get providerconfig default
```

`Ready=True` with the Network version and site name in the message means the operator reached
the console. A resource whose `providerConfigRef` is omitted uses the one named `default` in
its own namespace.

## 3. Declare a resource

Start with something you can see and that depends on nothing else: a firewall zone.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallZone
metadata:
  name: lab
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: Lab
```

```sh
kubectl apply -f zone.yaml
kubectl -n unifi-system get firewallzone lab -o wide
```

Within a few seconds the zone exists on the console, the resource has `Ready=True`,
`Synced=True`, `UpToDate=True`, `status.externalName` holds the console id, and
`status.atProvider` holds the object as the console returned it. Rename the zone in the UI and
wait for the next poll (five minutes by default): `UpToDate` flips to `False` with reason
`Drift`, the operator writes the name back, and `UpToDate` returns to `True`.

Change `managementPolicies` to `["Observe", "Update"]` and the operator keeps the zone in step
but never creates or deletes one. Change it to `["Observe"]` and it only reports: the
condition becomes `UpToDate=False/UpdateNotAllowed` naming the fields that differ, and the
console is left alone. This is the dial you turn per object.

Delete the resource and the zone stays on the console: `deletionPolicy` defaults to `Orphan`.
Set `deletionPolicy: Delete` (and allow `Delete` in the policies) when you want the console
cleaned up too.

## 4. Adopt the existing site

A real console already has networks, SSIDs and rules. Rather than retype them, export and import:

```sh
export UNIFI_CONSOLE=https://192.0.2.1
export UNIFI_API_KEY_FILE=~/.config/unifi/api-key
unifictl export --insecure --out ./export
unifictl import ./export --namespace unifi-system --out ./manifests
```

The export is one YAML file per object, the console's own view of it. The import is one
manifest file per kind, every resource carrying the console id in its `external-name`
annotation and `managementPolicies: [Observe]`. Ids that pointed at other exported objects are
now `…Ref` fields naming those resources, so the manifests read like configuration rather
than a database dump.

```sh
kubectl apply -f ./manifests
kubectl get unifi -n unifi-system
```

Nothing on the console changes. Every resource reports whether the console matches it (it
does, you just exported it). From here:

1. Commit `manifests/` to a repository and let Argo CD, Flux or a pipeline apply it.
2. Pick an object, widen its policies to `["Observe", "Update"]`, and make your next change
   to it in git instead of the UI.
3. Repeat until the console is managed, or stop wherever observe-only is enough.

The [unifictl](unifictl.md) page covers the export layout, re-exporting to see drift as a diff,
and what `import` does with secrets and console-made objects.

## Editor support

Before writing manifests by hand, wire the schemas into your editor: completion for every field
and enum value, Ubiquiti's own descriptions on hover, and a red underline for a misspelt key.
It takes one setting; see [Schemas and editor support](schemas.md).

```yaml
# yaml-language-server: $schema=https://vcc-sh.github.io/unifi-operator/schemas/network.unifi.vcc.sh/network_v1alpha1.json
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: Network
```

With the CRDs installed, `kubectl explain network.spec.forProvider.ipv4Configuration` gives
the same text at the terminal.
