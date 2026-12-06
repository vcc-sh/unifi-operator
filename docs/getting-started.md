# Getting started

Four steps: install the operator, give it a console, declare one resource, then bring in the
rest of the site with `unifictl`.

## 1. Install the operator

=== "From the repository"

    ```sh
    git clone <this repository>
    cd unifi-operator
    helm install unifi-operator charts/unifi-operator \
      --namespace unifi-system --create-namespace \
      --set image.tag=latest          # until the first release tag; then the default tag is right
    ```

=== "From the Helm registry"

    Release tags publish the chart to the project's Helm package registry, channel `stable`:

    ```sh
    helm repo add unifi-operator https://gitlab.stephensampson.dev/api/v4/projects/52/packages/helm/stable
    helm install unifi-operator unifi-operator/unifi-operator \
      --namespace unifi-system --create-namespace
    ```

    The chart's `appVersion` is the image tag, so no tag override is needed. (Nothing is
    published there until the first `v0.1.0` tag; use the repository until then.)

The chart installs the CRDs as templates (so upgrades update them), a ServiceAccount, a
ClusterRole limited to the operator's own API group plus `get` on Secrets, and a Deployment
running as a non-root distroless image with a read-only root filesystem. Everything is in
`values.yaml`; the defaults are sensible for a single console.

```sh
kubectl -n unifi-system get pods
kubectl get crds | grep unifi.homelab.dev
```

## 2. Connect a console

Create the API key on the console: **Integrations** in the UniFi OS sidebar (UniFi OS 5 and
later) or Network → Settings → Control Plane → Integrations on earlier releases. Put it in a
Secret and point a `ProviderConfig` at it:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: unifi-console
  namespace: unifi-system
stringData:
  api-key: "<key from the console's Integrations page>"
---
apiVersion: unifi.homelab.dev/v1alpha1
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
apiVersion: unifi.homelab.dev/v1alpha1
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
# yaml-language-server: $schema=SITE_URL/schemas/unifi.homelab.dev/network_v1alpha1.json
apiVersion: unifi.homelab.dev/v1alpha1
kind: Network
```

With the CRDs installed, `kubectl explain network.spec.forProvider.ipv4Configuration` gives
the same text at the terminal.
