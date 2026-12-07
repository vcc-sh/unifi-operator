# Architecture

How a line of YAML becomes a change on the console, and how the operator decides whether it may
make that change.

## The pieces

```mermaid
flowchart LR
    subgraph git["Git repository"]
        M["manifests/*.yaml<br/>Network, WifiBroadcast, FirewallZone, …"]
        S["Secrets<br/>(sealed / external / SOPS)"]
    end
    subgraph k8s["Kubernetes"]
        A["Argo CD / Flux / kubectl"]
        CR["Custom resources<br/>network.unifi.vcc.sh/v1alpha1"]
        SEC["Secret<br/>API key, passphrases"]
        PC["ProviderConfig"]
        OP["unifi-operator<br/>one controller per kind"]
        PR["Prometheus / Grafana"]
    end
    C["UniFi console<br/>Integration API"]
    X["unifictl export"]
    I["unifictl import"]

    M --> A --> CR
    S --> A --> SEC
    CR --> OP
    PC --> OP
    SEC -. read at reconcile .-> OP
    OP -. "/metrics" .-> PR
    OP <-- "GET / POST / PUT / DELETE" --> C
    C -. "YAML, one file per object" .-> X --> I -. "resources that adopt" .-> M
```

The operator also serves `/metrics`, `/healthz` and `/readyz` on one HTTP port; the chart can
install a ServiceMonitor, a Grafana dashboard and alert rules for it ([metrics](metrics.md)).

**Custom resources** are the desired state. Each managed kind has the same shape, borrowed from
Crossplane so that habits and tooling carry over:

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallZone
metadata:
  name: iot
  annotations:
    unifi.vcc.sh/external-name: 3f2b…       # console id; set it to adopt an existing object
spec:
  providerConfigRef: { name: default }           # which console (and site)
  managementPolicies: ["*"]                      # what the operator may do
  deletionPolicy: Orphan                         # what deleting the resource does to the console
  forProvider:                                   # the API's create/update body, with …Ref fields
    name: IoT
    networkRefs: [{ name: iot }]
status:
  externalName: 3f2b…
  atProvider: { … the console's current object, secrets redacted … }
  conditions:
    - { type: Synced,   status: "True", reason: ReconcileSuccess }
    - { type: Ready,    status: "True", reason: Available }
    - { type: UpToDate, status: "True", reason: InSync }
```

`forProvider` *is* the API body. Its type is generated from Ubiquiti's OpenAPI document, with one
addition: next to every `…Id`/`…Ids` field that names another configurable object there is a
`…Ref`/`…Refs` sibling taking a Kubernetes resource name, and next to every secret-valued field
a `…SecretRef`. Field names, types and enum values are validated by the CRD schema at admission;
which fields go together (a `GATEWAY` network's `ipv4Configuration`, a `WPA3_PERSONAL`
passphrase) is validated by the operator when it decodes `forProvider` into the API type, and
reported in the `Synced` condition.

**ProviderConfig** names a console, optionally a site, and a Secret key holding the API key.
Several can coexist (two consoles, two sites of one console); a resource picks one with
`providerConfigRef` and defaults to the one called `default` in its namespace. The operator
caches one API client per ProviderConfig and rebuilds it when the config or the Secret changes.

**The operator** runs one controller per kind, all in one process. Each controller watches its
own kind, the kinds its `forProvider` can reference (so a `FirewallZone` is re-reconciled the
moment a `Network` it references gets its console id), and ProviderConfigs. The controllers run
under one cancellation token: SIGTERM lets in-flight reconciles finish, and a controller that
stops on its own takes the process down so Kubernetes restarts it.

**unifictl** is the on-ramp. `export` writes the console's objects as YAML; `import` turns
that into resources that adopt them without changing anything. Both are described on the
[unifictl](unifictl.md) page.

## One reconcile

```mermaid
flowchart TD
    E([event: resource changed,<br/>referenced resource changed,<br/>or poll interval elapsed]) --> P{paused?}
    P -- "annotation or []" --> PS[Synced=False/ReconcilePaused] --> END([wait for change])
    P -- no --> CI{create incomplete?}
    CI -- yes --> CIC[Ready=False/CreateIncomplete<br/>touch nothing] --> RQ
    CI -- no --> R[resolve …Ref and …SecretRef<br/>decode forProvider as the API body]
    R -- "ref or Secret missing" --> W[Ready=False/ReferenceNotReady] --> RQ30([requeue 30 s])
    R -- ok --> ID{external id known?<br/>annotation, then status}
    ID -- yes --> GET[GET object]
    ID -- no --> FIND["find by name<br/>(adopt if one matches)"]
    FIND -- found --> GET
    FIND -- none --> CREATE?{Create allowed?}
    CREATE? -- yes --> CR["annotate create-pending<br/>POST<br/>annotate external-name + create-succeeded"] --> OK
    CREATE? -- no --> U[Ready=False/Unavailable] --> RQ
    GET -- 404 --> CREATE?
    GET -- object --> D{differs from<br/>forProvider?}
    D -- no --> OK[Ready=True<br/>UpToDate=True/InSync]
    D -- yes --> UP?{Update allowed?}
    UP? -- yes --> PUT[PUT full desired object] --> OK
    UP? -- no --> DR[Ready=True<br/>UpToDate=False/UpdateNotAllowed<br/>message lists the fields]
    OK --> RQ([requeue after poll interval])
    DR --> RQ
```

A few details that matter in practice:

- **The diff is one-sided.** Only fields present in `forProvider` are compared, so
  server-managed fields the console adds (`id`, `metadata.origin`, counters) never count as
  drift. Lists the console stores as sets (`networkIds`, a WiFi broadcast's frequencies) are
  compared order-insensitively. The `UpToDate` message names the differing paths
  (`console differs at ipv4Configuration.dhcpConfiguration.leaseTimeSeconds, name`).
- **Updates send the whole object.** The API has no PATCH for most kinds, so an update is a PUT
  of the desired body. What the console returns is compared again; if it still differs (the
  console normalised a value), `UpToDate=False/Drift` says where.
- **A create is bracketed.** Before the POST the operator writes an `external-create-pending`
  timestamp; after it, the id and `external-create-succeeded`, or `external-create-failed`. If
  the process dies in between, the next reconcile finds `pending` newest and stops with
  `Ready=False/CreateIncomplete` and instructions, rather than creating the object twice or
  adopting the wrong one by name. A human sets the external name (or deletes the resource) to
  resolve it.
- **Adoption by name is deliberate and narrow.** It happens only when the resource has no
  external id, the kind supports create, and a console object matches by the API's own
  identity (a zone's name, a DNS policy's domain). It writes only `status.externalName`, so
  the manifest in git is not edited behind your back; the id in the annotation is for
  `unifictl import` and for you.
- **Errors back off.** A failed reconcile is retried from 5 s up to 10 min per object. On a
  429 the operator waits exactly as long as the console's `Retry-After` says (clamped to that
  range). Kube API errors from a resource deleted mid-reconcile are not failures.

## Deletion

```mermaid
flowchart LR
    DEL([resource deleted]) --> Q{deletionPolicy: Delete<br/>and Delete allowed<br/>and kind supports it?}
    Q -- yes --> API[DELETE on the console<br/>404 counts as done] --> F[remove finalizer]
    Q -- no --> O[orphan: console untouched] --> F
```

The default is `Orphan`. Deleting a resource, or an entire `kubectl apply --prune`, never removes
configuration from the console unless the resource said it may. Ordering kinds are never deleted
from the console: an ordering belongs to its zone pair and the console owns it.

## Management policies

| `managementPolicies` | Observe | Create | Update | Delete |
|---|:-:|:-:|:-:|:-:|
| `["Observe"]` (what `import` writes) | ✓ | | | |
| `["Observe", "Update"]` | ✓ | | ✓ | |
| `["Observe", "Create", "Update"]` | ✓ | ✓ | ✓ | |
| `["*"]` (the default when omitted) | ✓ | ✓ | ✓ | ✓ |
| `[]` | paused | | | |

`Delete` only matters together with `deletionPolicy: Delete`. `LateInitialize` is accepted for
Crossplane compatibility and currently has no effect.

## References and secrets

```mermaid
sequenceDiagram
    participant W as WifiBroadcast guest
    participant O as operator
    participant N as Network guest
    participant S as Secret unifi-wifi
    participant C as console
    O->>N: status.externalName?
    N-->>O: 5c1e…
    O->>S: key "guest"?
    S-->>O: passphrase (zeroized after use)
    O->>C: PUT wifi/… { networkId: 5c1e…, passphrase: … }
    C-->>O: object
    O->>W: status.atProvider (passphrase redacted), conditions
```

A `…Ref` resolves to the referenced resource's external id, from its annotation or its status.
If the referenced resource does not exist yet, or has no id yet, the dependent reports
`Ready=False/ReferenceNotReady`, requeues in 30 s, and is also woken by the watch the moment the
reference gains its id. Ordering kinds are typical: they reference policies that may be created in
the same apply.

A `…SecretRef` is read from a Secret in the resource's namespace at reconcile time. The value is
held in a guard that redacts on `Debug` and zeroizes on drop, placed into the request body, and
discarded. It never reaches `status`, the logs, or an error message. The [Secrets](secrets.md)
page covers how to get it into the Secret in the first place.

## Generated, not transcribed

```mermaid
flowchart LR
    DOC["Ubiquiti's OpenAPI document<br/>(vendored, unmodified)"] --> B["build.rs<br/>adjustments + Spec… twins"]
    B --> CL["unifi-api<br/>generated types + operation structs<br/>hand-written transport"]
    CL --> OP["unifi-operator<br/>CRDs via schemars"]
    OP --> CRD["crds.yaml<br/>(committed, CI-checked)"]
    CRD --> REF["CRD reference<br/>JSON schemas<br/>kubectl explain"]
```

The types the client uses, the `forProvider` types, the CRD schemas and every field description are derived
from one vendored copy of Ubiquiti's API document. Moving to a new Network release means dropping
in the new document and building; CI fails if the committed CRDs no longer match the binary.
Every operation in the document is a struct in `unifi_api::op`, named after its `operationId`, with
its path parameters as fields and its body and response types attached; `client.execute(op)` sends
one and `client.collect_all(op)` walks a paged one. The `operationId` is the metrics `path` label,
and the generator panics at build time on a document shape it does not know. The transport is
hand-written: a retry layer that retries every method except POST on timeouts, connection errors,
408 and 5xx. POST is never retried, because a create that timed out may already have succeeded and
a second POST would duplicate the resource; the reconcile loop owns create retries. 429 is not
retried at this layer either, so the `Retry-After` handling above applies. The request timeout
bounds one attempt, so a retried request can take up to three timeouts plus backoff.
Where a console is known to answer something the document forbids, `build.rs` carries a short,
documented list of relaxations rather than a patched document. See [Design](DESIGN.md) for why
and for the open questions.
