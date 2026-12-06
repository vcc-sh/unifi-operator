//! `FirewallZone`: A firewall zone grouping networks; policies are written between zones.

use unifi_api::types;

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
    get: get_firewall_zone(firewall_zone_id),
    create: create_firewall_zone,
    update: update_firewall_zone,
    delete: delete_firewall_zone,
    list: get_firewall_zones,
}
