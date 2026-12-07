//! `Network`: A network (VLAN): gateway-managed with addressing and DHCP, switch-managed, or unmanaged.

use unifi_api::{op, types};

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
    id: network_id,
    get: op::GetNetworkDetails,
    create: op::CreateNetwork,
    update: op::UpdateNetwork,
    delete: op::DeleteNetwork { query: Default::default() },
    list: op::GetNetworksOverviewPage,
}
