//! `FirewallZone`: A firewall zone grouping networks; policies are written between zones.

use unifi_api::{op, types};

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A firewall zone grouping networks; policies are written between zones.
    kind: FirewallZone = "FirewallZone",
    plural: "firewallzones",
    shortname: "ufwz",
    spec: FirewallZoneSpec,
    status: FirewallZoneStatus = "FirewallZoneStatus",
    params: types::SpecCreateOrUpdateFirewallZone,
}

crud_external! {
    FirewallZone,
    body: types::CreateOrUpdateFirewallZone,
    id: firewall_zone_id,
    get: op::GetFirewallZone,
    create: op::CreateFirewallZone,
    update: op::UpdateFirewallZone,
    delete: op::DeleteFirewallZone,
    list: op::GetFirewallZones,
}
