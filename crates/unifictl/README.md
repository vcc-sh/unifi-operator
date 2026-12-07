# unifictl

Command line for a UniFi Network console over the
[Integration API](https://developer.ui.com/network/): inspect it, export every configuration
object as YAML, and turn an export into custom resources for
[unifi-operator](https://github.com/vcc-sh/unifi-operator). Standalone static binaries for `x86_64`
and `aarch64` Linux, which run on any distribution, are on every [release](https://github.com/vcc-sh/unifi-operator/releases);
or `cargo install --git https://github.com/vcc-sh/unifi-operator unifictl`.

Unofficial; not affiliated with Ubiquiti Inc.

```sh
export UNIFI_CONSOLE=https://192.0.2.1
export UNIFI_API_KEY_FILE=~/.config/unifi/api-key    # or UNIFI_API_KEY=...; prefer the file
unifictl info --insecure                             # --insecure: factory self-signed certificate
unifictl sites --insecure
unifictl export --insecure --out ./export
unifictl import ./export --namespace unifi-system --out ./manifests
```

| Command | What it does |
|---|---|
| `info` | The Network application version. |
| `sites` | The console's sites, for `--site` on multi-site consoles. |
| `export` | One YAML file per network, Wi-Fi broadcast, firewall zone and policy, policy ordering, DNS policy, ACL rule, traffic matching list, RADIUS profile, VPN server and tunnel, WAN and device tag. |
| `import` | An export as custom resources: one manifest file per kind, each resource adopting its console object by id with `managementPolicies: [Observe]`, ids between objects turned into `…Ref` fields. |

`export` redacts passphrases and shared secrets unless `--include-secrets` is given.
Re-running into the same directory overwrites and prunes, so the directory can live in a
private git repository and show configuration drift as diffs. Files are named after the
object; firewall policies sharing a name are told apart by their zone pair
(`block-internet-out--internal-external`), anything else by id. A response the client cannot
decode is saved as `_undecodable.json` so it can be reported.

The export contains your network's addressing, VLANs and firewall rules. Keep it private.

The [unifictl](https://vcc-sh.github.io/unifi-operator/unifictl/) page of the documentation
covers the export layout, what `import` does with secrets and console-made objects, and
adopting a site one object at a time.
