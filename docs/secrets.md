# Secrets

Two kinds of secret are involved: the **API key** the operator uses to reach the console, and
the **WiFi passphrases and pre-shared keys** that are part of the configuration itself. Both
live in ordinary Kubernetes Secrets, so any tool that produces a Secret from an encrypted or
external source works unchanged. This page shows the three common ones.

## What the operator does with them

- The `ProviderConfig` names a Secret and key for the API key. The operator reads it when it
  builds the API client and again whenever the Secret's `resourceVersion` changes, so a rotated
  key is picked up without a restart.
- Every secret-valued field of an API body has a `…SecretRef {name, key}` sibling in
  `forProvider` (`securityConfiguration.passphraseSecretRef`, and the same inside
  `presharedKeys[]`). The operator reads the Secret in the resource's namespace at every
  reconcile, places the value in the request, and discards it. The resource, its `status`, and
  the logs never hold the value; `status.atProvider` shows `<redacted>`.
- A changed passphrase is drift like any other: the next reconcile reports it in `UpToDate`
  and, with `Update` allowed, writes it to the console. Secrets are not watched, so the change
  is noticed at the next poll (default 5 minutes) or when the resource itself is touched.
- RBAC: the operator's ClusterRole has `get` on Secrets and nothing else. It can read only the
  Secrets that resources name, by name, and cannot list them.
- The plain field (`passphrase`) is still accepted, for anything that does not need to be
  secret. Do not put a real passphrase there: it would be in git, in etcd in the clear, and in
  `kubectl get -o yaml`.

## Layout

One Secret for the API key, one Secret for all WiFi passphrases keyed by resource name, is what
`unifictl import` assumes and what the examples below produce:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: unifi-console
  namespace: unifi-system
stringData:
  api-key: "<key>"
---
apiVersion: v1
kind: Secret
metadata:
  name: unifi-wifi
  namespace: unifi-system
stringData:
  home: "<passphrase>"
  guest: "<passphrase>"
  iot: "<passphrase>"
```

referenced as

```yaml
apiVersion: unifi.vcc.sh/v1alpha1
kind: ProviderConfig
metadata:
  name: default
  namespace: unifi-system
spec:
  console: https://192.0.2.1
  insecureSkipVerify: true
  apiKeySecretRef: { name: unifi-console, key: api-key }
---
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: WifiBroadcast
metadata:
  name: guest
  namespace: unifi-system
spec:
  managementPolicies: ["Observe", "Update"]
  forProvider:
    name: Guest
    enabled: true
    type: STANDARD
    hideName: false
    broadcastingFrequenciesGHz: [2.4, 5]
    clientIsolationEnabled: true
    channel2gLockedTo6: false
    dtimPeriod2gLockedTo3: false
    multicastToUnicastConversionEnabled: false
    uapsdEnabled: false
    advertiseDeviceName: true
    bssTransitionEnabled: true
    arpProxyEnabled: false
    network: { type: SPECIFIC, networkRef: { name: guest } }
    securityConfiguration:
      type: WPA2_WPA3_PERSONAL
      passphraseSecretRef: { name: unifi-wifi, key: guest }
      fastRoamingEnabled: false
      wpa3FastRoamingEnabled: false
      pmfMode: OPTIONAL
      saeConfiguration: { anticloggingThresholdSeconds: 5, syncTimeSeconds: 5 }
```

Network 10.6 rejects a `STANDARD` broadcast that leaves out `advertiseDeviceName`,
`bssTransitionEnabled`, `arpProxyEnabled` or, with WPA3 in the mix, `fastRoamingEnabled`,
`wpa3FastRoamingEnabled`, `pmfMode` and `saeConfiguration`; the values above are the
console's own defaults.

`unifictl import --secret-name` changes the Secret name; `--secrets-out` writes the second
Secret with real values from an export made with `--include-secrets`, so that it can be sealed
or encrypted in the next step rather than typed.

## Sealed Secrets

[Sealed Secrets](https://github.com/bitnami-labs/sealed-secrets) encrypts a Secret with the
cluster's public key so the result can be committed; the controller in the cluster decrypts it
into a Secret.

```sh
# from the plain manifests above (or from `unifictl import --secrets-out unifi-wifi.yaml`)
kubeseal --controller-namespace kube-system --format yaml < unifi-console.yaml > unifi-console.sealed.yaml
kubeseal --controller-namespace kube-system --format yaml < unifi-wifi.yaml    > unifi-wifi.sealed.yaml
```

```yaml
apiVersion: bitnami.com/v1alpha1
kind: SealedSecret
metadata:
  name: unifi-wifi
  namespace: unifi-system
spec:
  encryptedData:
    home: AgBy3i4OJSWK+PiTySYZZA9rO43cGDEq…
    guest: AgAKq2hMJcQl1v9ZRYfWdjGq3gvZ2nQw…
  template:
    metadata:
      name: unifi-wifi
      namespace: unifi-system
```

Commit the `.sealed.yaml` files next to the manifests. Rotating a passphrase is a new
`kubeseal` run and a merge request; the operator applies it at the next reconcile.

## External Secrets Operator

[External Secrets Operator](https://external-secrets.io/) pulls values from a secret manager
(Vault, 1Password, AWS Secrets Manager, Bitwarden, …) into a Secret and keeps them refreshed.
Store the API key and each passphrase in the manager, then declare the shape the operator
expects:

```yaml
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: unifi-console
  namespace: unifi-system
spec:
  refreshInterval: 1h
  secretStoreRef: { kind: ClusterSecretStore, name: vault }
  target: { name: unifi-console }
  data:
    - secretKey: api-key
      remoteRef: { key: unifi/console, property: api-key }
---
apiVersion: external-secrets.io/v1
kind: ExternalSecret
metadata:
  name: unifi-wifi
  namespace: unifi-system
spec:
  refreshInterval: 1h
  secretStoreRef: { kind: ClusterSecretStore, name: vault }
  target: { name: unifi-wifi }
  data:
    - secretKey: home
      remoteRef: { key: unifi/wifi, property: home }
    - secretKey: guest
      remoteRef: { key: unifi/wifi, property: guest }
    - secretKey: iot
      remoteRef: { key: unifi/wifi, property: iot }
```

If the manager holds all passphrases as one JSON object, `dataFrom` with `extract` produces
the same Secret without listing keys. Rotation happens in the manager; ESO refreshes the
Secret, and the operator applies the new value at its next poll.

## SOPS

With [SOPS](https://github.com/getsops/sops) the plain Secret manifest is encrypted in place
(age or a KMS key) and decrypted by the applier: Flux's kustomize-controller natively
(`spec.decryption`), Argo CD through a plugin such as KSOPS.

```sh
sops --encrypt --encrypted-regex '^(data|stringData)$' --age <public key> \
  unifi-wifi.yaml > unifi-wifi.enc.yaml
```

```yaml
# Flux Kustomization
spec:
  decryption:
    provider: sops
    secretRef: { name: sops-age }
```

The encrypted file keeps readable keys (`home`, `guest`, `iot`) and encrypts only the values,
so a review still shows *which* passphrase changed.

## Observe-only without any secrets

To watch a console without being able to change it, create the API key from a read-only
console account. The key inherits that account's permissions, so even a resource with
`managementPolicies: ["*"]` cannot write. WiFi broadcasts in `Observe` do not need the
passphrase at all: leave `passphraseSecretRef` out and the comparison skips the field, since
only what `forProvider` sets is compared. `unifictl import` writes the reference anyway so the
manifest is complete when you later allow `Update`; delete it if you would rather not create
the Secret.

## What is never written

- The custom resource and `status.atProvider` never hold a secret value; the operator redacts
  console objects before storing them.
- `unifictl export` redacts passphrases, pre-shared keys and RADIUS secrets unless
  `--include-secrets` is given, and `unifictl import` writes them only to the file named by
  `--secrets-out`.
- Logs never contain secret values. The in-memory copy is zeroized when the reconcile finishes.
