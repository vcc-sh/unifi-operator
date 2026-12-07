# Operating

What the operator tells you, what you can tell it, and what to do when something is off.

## Reading status

```sh
kubectl get unifi -n unifi-system          # every managed kind at once (API category `unifi`)
kubectl get unet,uwifi,ufwz,ufwp -A        # short names, see below
kubectl describe firewallpolicy iot-to-mqtt -n unifi-system
```

| Kind | Short name | | Kind | Short name |
|---|---|---|---|---|
| `ProviderConfig` | `upc` | | `FirewallPolicyOrdering` | `ufwo` |
| `Network` | `unet` | | `DnsPolicy` | `udns` |
| `WifiBroadcast` | `uwifi` | | `AclRule` | `uacl` |
| `FirewallZone` | `ufwz` | | `AclRuleOrdering` | `uaclo` |
| `FirewallPolicy` | `ufwp` | | `TrafficMatchingList` | `utml` |

Every managed resource carries three conditions, in the shape of `metav1.Condition` with
`observedGeneration`, so `kubectl wait --for=condition=Ready` works:

| Condition | True | False, with reason |
|---|---|---|
| `Synced` | The last reconcile completed. | `ReconcileError`: the message is the error (API error, invalid `forProvider`, ProviderConfig or Secret missing). `ReconcilePaused`: the resource is paused. |
| `Ready` | The object exists on the console and its id is known. | `Unavailable`: no object and `Create` not allowed. `ReferenceNotReady`: a `…Ref` or `…SecretRef` cannot be resolved yet. `CreateIncomplete`: a create's outcome was lost (see below). |
| `UpToDate` | The console matches `forProvider`. | `UpdateNotAllowed`: it differs and `Update` is not allowed; the message lists the paths. `Drift`: it still differs after an update, usually because the console normalised a value. |

`status.externalName` is the console id, `status.atProvider` the console's object as last seen
(secrets redacted). A `ProviderConfig` has `Ready` only, with the Network version and site
name in its message, plus `status.applicationVersion`, `siteId` and `siteName`.

## Annotations

| Annotation | Meaning |
|---|---|
| `unifi.vcc.sh/external-name` | The console id of the object this resource manages. Set it to adopt an existing object. Written by the operator after a create; `unifictl import` writes it for everything it imports. |
| `unifi.vcc.sh/paused: "true"` | Stop reconciling this resource until the annotation is removed. `Synced=False/ReconcilePaused` while paused. `managementPolicies: []` has the same effect. |
| `unifi.vcc.sh/poll-interval` | Per-resource drift check interval (`30s`, `15m`, `2h`), overriding the operator's default. |
| `unifi.vcc.sh/external-create-pending` | RFC 3339 time a create was started. Written by the operator. |
| `unifi.vcc.sh/external-create-succeeded` | Time the created object's id was recorded. Written by the operator. |
| `unifi.vcc.sh/external-create-failed` | Time the console rejected the last create. Written by the operator. |

The names mirror Crossplane's (`crossplane.io/external-name` and friends) under this project's
own group, so they can be bridged later without this operator claiming a domain it does not own.

## Policies in practice

| I want to… | `managementPolicies` | `deletionPolicy` |
|---|---|---|
| see whether git matches the console, change nothing | `["Observe"]` | any |
| keep the console in step with git, but never create or delete | `["Observe", "Update"]` | `Orphan` |
| fully manage the object, keep it on the console if the resource goes away | `["*"]` | `Orphan` (default) |
| fully manage it and remove it from the console when the resource is deleted | `["*"]` | `Delete` |
| stop touching it for a while | `[]`, or the `paused` annotation | any |

Observe-only resources still adopt: with an `external-name` annotation by id, otherwise by name
when a console object with the same name exists. That is how an imported console becomes
visible without a single write.

## Polling and backoff

- **Poll interval.** An in-sync resource is re-checked every `pollInterval` (chart value, default
  `5m`), or its own `poll-interval` annotation. Changes to the resource, or to a resource it
  references, trigger a reconcile immediately. Changes to Secrets do not; they are seen at the
  next poll.
- **Waiting on a reference.** `ReferenceNotReady` requeues in 30 s, and the watch on the
  referenced kind usually wakes it sooner.
- **Errors.** Exponential backoff from 5 s to 10 min per object. A 429 from the console waits
  as long as its `Retry-After` header says, within the same bounds. The ProviderConfig
  controller retries every 30 s.
- **Shutdown.** SIGTERM lets in-flight reconciles finish (within the pod's grace period); a
  controller that stops unexpectedly exits the process non-zero so the pod restarts.

## Logs

One JSON object per line on stdout (`logging.format: text` in the chart for a terminal),
filtered by `RUST_LOG` (`logging.filter`, default `info,kube=warn`). Every line of a reconcile
carries `kind`, `resource` and `namespace` in its span, so a collector can index them:

```json
{"timestamp":"…","level":"INFO","fields":{"message":"created","external":"3f2b…"},
 "span":{"kind":"FirewallZone","name":"reconcile","namespace":"unifi-system","resource":"lab"}}
```

What to expect at `info`: `watching` per kind at start, `connected` per ProviderConfig,
`created`/`updated` (with the differing fields)/`deleted from console`/`adopted by name` per
action, `waiting` with the reference being waited on, and a `reconcile failed` warning with the
retry delay when something went wrong. `debug` adds every reconcile outcome.

The operator does not ship logs anywhere itself. Point the cluster's collector (Alloy,
Fluent Bit, Vector, Promtail) at the pod; `podAnnotations` in the chart is the place for an
opt-in marker if your collector uses one.

## Troubleshooting

The [dashboard](metrics.md#dashboard) shows the shape of a problem before the status does:
which kinds are failing, whether the console is slow or throttling, how many resources are not
Ready and since when. The alerts cover the cases below that last.

**`Synced=False` with `ProviderConfig … not found` or `Secret … not found`.** The resource's
`providerConfigRef` (default `default`) must exist in the resource's namespace, and the Secret
the ProviderConfig names must hold the key. `kubectl get providerconfig -n <ns>` shows whether
the console is reachable.

**`Ready=False/ReferenceNotReady`.** The message names the missing reference: a `Network` that
does not exist, a resource that has no console id yet, or a Secret key. Create it, or fix the
name; the dependent recovers on its own.

**`UpToDate=False/UpdateNotAllowed` after an import.** Expected while policies are `Observe`.
The message lists what differs. Either the console changed since the export (re-export and
compare), or a value is represented differently (an empty string versus an absent field is the
usual case; make the manifest match the console's `status.atProvider`).

**`UpToDate=False/Drift` right after an update.** The console accepted the PUT and returned
something that still differs: it normalised a value. Compare `forProvider` with
`status.atProvider` and write what the console wrote.

**`Ready=False/CreateIncomplete`.** The operator started a create and never learned the result,
typically because it was restarted mid-request. The console may or may not hold the object.
Look it up on the console by name; if it exists, set the `external-name` annotation to its id;
if not, delete and recreate the resource. Nothing happens until one of those is done, which is
the point.

**`Synced=False` with `forProvider does not form a valid API object`.** The CRD accepted the
field names and types, but the combination is not one the API allows: a `GATEWAY` network
without `ipv4Configuration`, a WPA security configuration without a passphrase. The message
comes from the type decoder and names the field.

**A resource was deleted but the console object is still there.** `deletionPolicy` defaults to
`Orphan`. Set `Delete` and allow the `Delete` policy before deleting if the console object
should go too.

**The operator says `429` or `rate limited`.** The console throttles the Integration API. The
operator honours `Retry-After`; with many resources and a short poll interval it can still hit
the limit. Raise `pollInterval`.

**Everything flipped to `Synced=False` at once.** Usually the console: unreachable, restarting,
or a rotated API key. `kubectl get providerconfig` names the failure; the resources recover
on the next reconcile.

## RBAC

The chart's ClusterRole gives the operator `get`, `list`, `watch`, `patch` and `update` on its
own API group and `get` on Secrets, nothing more. It also aggregates the operator's resources
into the built-in `view`, `edit` and `admin` ClusterRoles (`rbac.aggregateToDefaultRoles`), so
an account that can `edit` a namespace can manage its UniFi resources without a dedicated role.
Set it to `false` if your cluster manages aggregation elsewhere.

Because the API key's permissions come from the console account that created it, a read-only
console account gives a key that cannot write even if a resource asks to. That is a reasonable
belt-and-braces setup for an observe-only deployment.

## Upgrading

The CRDs are chart templates, so `helm upgrade` updates them along with the Deployment; set
`crds.install: false` only if something else owns them. CI guarantees the committed CRDs match
the binary that ships in the image, and each release notes the schema changes it brings.

```sh
helm upgrade unifi-operator charts/unifi-operator -n unifi-system --reuse-values
kubectl -n unifi-system rollout status deploy/unifi-operator
kubectl get unifi -A    # everything should return to Ready/UpToDate within one poll interval
```

### From the pre-release `unifi.homelab.dev` group

Builds before the first release served every kind under `unifi.homelab.dev`. The groups are now
`network.unifi.vcc.sh` (the Network kinds) and `unifi.vcc.sh` (`ProviderConfig`, annotations,
finalizer). An API group cannot be renamed in place: the new CRDs are new objects, and resources
under the old group are neither watched nor granted to the new operator. Move over in this order,
so that no console object is deleted on the way:

1. Upgrade the chart and the image together. The new operator ignores the old group, and the
   chart's ClusterRole no longer covers it, so an old operator pod still running can no longer act
   on the old resources either.
2. Re-apply your manifests with the new `apiVersion` and annotation keys
   (`unifi.vcc.sh/external-name` and so on). Each resource that carries an `external-name`
   adopts the console object it already managed; nothing is created. `unifictl export` followed by
   `unifictl import` produces manifests in the new form.
3. Remove the old resources without their deletes reaching the console: strip the finalizer, then
   delete the old CRDs. A GitOps tool that prunes will already have deleted the old resources
   when the manifests changed; they wait in `Terminating` on the finalizer until this step.

```sh
for crd in $(kubectl get crds -o name | grep '\.unifi\.homelab\.dev$'); do
  plural=${crd#customresourcedefinition.apiextensions.k8s.io/}
  kubectl get "$plural" -A -o json \
    | jq -r '.items[] | "\(.metadata.namespace) \(.metadata.name)"' \
    | while read -r ns name; do
        kubectl patch "$plural" "$name" -n "$ns" --type=merge -p '{"metadata":{"finalizers":null}}'
      done
  kubectl delete "$crd"
done
```

Step 3 only ever touches Kubernetes objects: with the finalizer gone and no operator watching
the group, deleting them is a no-op for the console.
