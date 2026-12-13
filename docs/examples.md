# Examples

One worked manifest per kind, building up a small site: an IoT VLAN, an SSID on it, a zone,
a port list, a policy that uses all of them, and the ordering that puts the policy first. Every
example on this page is validated against the operator's types in CI.

Names are RFC 5737 / RFC 1918 placeholders. All resources are in `unifi-system` and use the
`ProviderConfig` called `default`; both can be changed with `metadata.namespace` and
`spec.providerConfigRef`.

## Network

A gateway-managed VLAN with its own DHCP range, isolated from other VLANs but allowed out to the
internet. `zoneRef` places it in a firewall zone (below); without it the console assigns its
default zone.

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
    cellularBackupEnabled: false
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

`cellularBackupEnabled` is required by Network 10.6 for gateway-managed networks even on
consoles without a cellular backup. A `GATEWAY` network also needs a gateway adopted on the
site; `SWITCH` needs a switch (`deviceId`). `UNMANAGED` networks (VLAN-only, a third-party
gateway) take only `name`, `enabled` and `vlanId` and work on an empty site.

## WifiBroadcast

An SSID on that network, WPA2 personal. The passphrase comes from a Secret; see
[Secrets](secrets.md) for how it gets there.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: WifiBroadcast
metadata:
  name: iot
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT
    enabled: true
    type: IOT_OPTIMIZED
    hideName: false
    clientIsolationEnabled: true
    channel2gLockedTo6: false
    dtimPeriod2gLockedTo3: false
    multicastToUnicastConversionEnabled: false
    uapsdEnabled: false
    network:
      type: SPECIFIC
      networkRef: { name: iot }
    securityConfiguration:
      type: WPA2_PERSONAL
      passphraseSecretRef: { name: unifi-wifi, key: iot }
```

`type: IOT_OPTIMIZED` is the console's preset for devices that struggle with band steering
and fast roaming: 2.4 GHz only, no band selection. The console only allows `OPEN`,
`WPA2_PERSONAL` or `WPA2_ENTERPRISE` security on it and rejects a PMF mode. `STANDARD` is the
usual choice for people and takes `broadcastingFrequenciesGHz`, the roaming and 802.11k/v
booleans and, for WPA3-capable security, `pmfMode` and `saeConfiguration`; the
[Secrets](secrets.md) page has a complete one. The four `…Enabled`/`…LockedTo…` booleans are
required by the API; `false` is the console's default for each.

## FirewallZone

Zones group networks for policy purposes. The console's built-in zones (`Internal`, `External`,
`Gateway`, `VPN`, `Hotspot`, `DMZ`) are imported as observe-only resources by `unifictl import`
so they can be referenced by name; a new zone is just a name and its networks.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallZone
metadata:
  name: iot
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT
    networkRefs:
      - name: iot
```

!!! note "Two ways to say the same thing"
    A network's `zoneRef` and a zone's `networkRefs` both express membership. The console stores
    it on the zone; the network's `zoneId` is what it reports. Set whichever reads better, but
    set it in one place: if the network says zone A and the zone lists it under B, the two
    resources disagree and one of them will always report drift.

## TrafficMatchingList

A reusable list of ports or addresses that policies reference instead of repeating.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: TrafficMatchingList
metadata:
  name: iot-allowed-ports
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT allowed ports
    type: PORTS
    items:
      - { type: PORT_NUMBER, value: 1883 }        # MQTT
      - { type: PORT_NUMBER_RANGE, value: 8883-8884 }
---
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: TrafficMatchingList
metadata:
  name: management-hosts
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: Management hosts
    type: IPV4_ADDRESSES
    items:
      - { type: IP_ADDRESS, value: 10.0.10.5 }
      - { type: SUBNET, value: 10.0.10.64/26 }
```

## FirewallPolicy

Allow devices in the IoT zone to reach the management hosts on the allowed ports, and nothing
else. The source and destination each name a zone; the traffic filters narrow by list.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallPolicy
metadata:
  name: iot-to-mqtt
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT -> MQTT
    description: Managed from git
    enabled: true
    action:
      type: ALLOW
      allowReturnTraffic: true
    ipProtocolScope:
      ipVersion: IPV4
      protocolFilter:
        type: NAMED_PROTOCOL
        protocol: { name: TCP }
    source:
      zoneRef: { name: iot }
    destination:
      zoneRef: { name: internal }
      trafficFilter:
        type: IP_ADDRESS
        ipAddressFilter:
          type: TRAFFIC_MATCHING_LIST
          matchOpposite: false
          trafficMatchingListRef: { name: management-hosts }
        portFilter:
          type: TRAFFIC_MATCHING_LIST
          matchOpposite: false
          trafficMatchingListRef: { name: iot-allowed-ports }
    loggingEnabled: false
    reportFlowEnabled: true
---
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallPolicy
metadata:
  name: iot-block-internal
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    name: IoT block internal
    enabled: true
    action:
      type: BLOCK
    ipProtocolScope:
      ipVersion: IPV4_AND_IPV6
    source:
      zoneRef: { name: iot }
    destination:
      zoneRef: { name: internal }
    loggingEnabled: true
```

`internal` here is the built-in zone as `unifictl import` names it. In a cluster that did not
import, declare it as an observe-only resource with its console id, or let the operator adopt it
by name:

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallZone
metadata:
  name: internal
  namespace: unifi-system
spec:
  managementPolicies: ["Observe"]
  forProvider:
    name: Internal
```

## FirewallPolicyOrdering

Policies between a zone pair are evaluated in order. The ordering resource for a pair lists the
policies that go before the console's system-defined ones and, optionally, after. The operator
names the console object from the two zone references, so no external name is needed.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: FirewallPolicyOrdering
metadata:
  name: iot--internal
  namespace: unifi-system
spec:
  managementPolicies: ["Observe", "Update"]
  forProvider:
    sourceFirewallZoneRef: { name: iot }
    destinationFirewallZoneRef: { name: internal }
    orderedFirewallPolicyIds:
      beforeSystemDefinedRefs:
        - name: iot-to-mqtt
        - name: iot-block-internal
```

Orderings cannot be created or deleted on the console (the pair always has one), so `Observe`
and `Update` are the meaningful policies. Apply the policies and the ordering together: the
ordering waits with `Ready=False/ReferenceNotReady` until both policies have their console ids,
then applies.

## DnsPolicy

Local DNS records and forward-domain rules. The record type selects the fields.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: DnsPolicy
metadata:
  name: nas-example-internal
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    type: A_RECORD
    enabled: true
    domain: nas.example.internal
    ipv4Address: 10.0.10.5
    ttlSeconds: 300
---
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: DnsPolicy
metadata:
  name: corp-example-forward
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    type: FORWARD_DOMAIN
    enabled: true
    domain: corp.example
    ipAddress: 192.0.2.53
```

`AAAA_RECORD`, `CNAME_RECORD`, `MX_RECORD`, `SRV_RECORD` and `TXT_RECORD` follow the same
pattern with their own fields; `kubectl explain dnspolicy.spec.forProvider` lists them.

## AclRule and AclRuleOrdering

Switch ACLs, enforced on the switches rather than the gateway. An IPv4 rule names a source and
destination as addresses or subnets (`IP_ADDRESSES_OR_SUBNETS`), networks (`NETWORKS`, with
`networkRefs`) or ports (`PORTS`); `enforcingDeviceFilter` limits it to named switches and
defaults to all of them.

```yaml
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: AclRule
metadata:
  name: cameras-no-lan
  namespace: unifi-system
spec:
  managementPolicies: ["*"]
  forProvider:
    type: IPV4
    name: Cameras cannot reach LAN
    enabled: true
    action: BLOCK
    sourceFilter:
      type: IP_ADDRESSES_OR_SUBNETS
      ipAddressesOrSubnets: [10.0.40.0/24]
    destinationFilter:
      type: IP_ADDRESSES_OR_SUBNETS
      ipAddressesOrSubnets: [10.0.10.0/24]
---
apiVersion: network.unifi.vcc.sh/v1alpha1
kind: AclRuleOrdering
metadata:
  name: acl
  namespace: unifi-system
spec:
  managementPolicies: ["Observe", "Update"]
  forProvider:
    orderedAclRuleRefs:
      - name: cameras-no-lan
```

A site has exactly one ACL ordering; `unifictl import` writes it as `acl-ordering.yaml`.

## A GitOps layout

One directory per site, applied by one Argo CD Application or Flux Kustomization. Secrets go in
whatever encrypted form the cluster already uses.

```text
unifi/
  kustomization.yaml
  provider-config.yaml
  networks.yaml                 # from unifictl import, then hand-maintained
  wifi.yaml
  firewall-zones.yaml
  firewall-policies.yaml
  firewall-ordering.yaml
  traffic-matching-lists.yaml
  dns.yaml
  secrets/
    unifi-console.sealed.yaml
    unifi-wifi.sealed.yaml
```

```yaml
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata:
  name: unifi
  namespace: argocd
spec:
  project: default
  source:
    repoURL: https://git.example.net/infra/cluster.git
    path: unifi
  destination:
    server: https://kubernetes.default.svc
    namespace: unifi-system
  syncPolicy:
    automated: { prune: true, selfHeal: true }
    syncOptions: [ServerSideApply=true]
```

Two things to know:

- **Prune is safe by default.** Removing a manifest deletes the resource, and with
  `deletionPolicy: Orphan` (the default) the console object stays. Set `Delete` on the
  resources you want pruned from the console too.
- **Server-side apply keeps the operator's annotations.** The operator writes
  `external-name` and the create bracket annotations on resources it creates. With client-side
  apply, Argo CD's or kubectl's three-way merge leaves them alone as well; `ServerSideApply`
  simply makes ownership explicit.

Validate the directory in CI before it reaches the cluster:

```sh
kubeconform -strict -schema-location default \
  -schema-location 'https://vcc-sh.github.io/unifi-operator/schemas/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json' \
  unifi/
```
