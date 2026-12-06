//! `Network`: A network (VLAN): gateway-managed with addressing and DHCP, switch-managed, or unmanaged.

use unifi_api::types;

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A network (VLAN): gateway-managed with addressing and DHCP, switch-managed, or unmanaged.
    kind: Network = "Network",
    plural: "networks",
    shortname: "unet",
    spec: NetworkSpec,
    status: NetworkStatus = "NetworkStatus",
    params: types::SpecCreateOrUpdateNetwork,
}

crud_external! {
    Network,
    body: types::CreateOrUpdateNetwork,
    get: get_network_details(network_id),
    create: create_network,
    update: update_network,
    delete: delete_network,
    list: get_networks_overview_page,
}
