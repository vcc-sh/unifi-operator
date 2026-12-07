//! `TrafficMatchingList`: A named list of IPv4 addresses, IPv6 addresses or ports that firewall policies reference.

use unifi_api::{op, types};

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A named list of IPv4 addresses, IPv6 addresses or ports that firewall policies reference.
    kind: TrafficMatchingList = "TrafficMatchingList",
    plural: "trafficmatchinglists",
    shortname: "utml",
    spec: TrafficMatchingListSpec,
    status: TrafficMatchingListStatus = "TrafficMatchingListStatus",
    params: types::SpecCreateOrUpdateTrafficMatchingList,
}

crud_external! {
    TrafficMatchingList,
    body: types::CreateOrUpdateTrafficMatchingList,
    id: traffic_matching_list_id,
    get: op::GetTrafficMatchingList,
    create: op::CreateTrafficMatchingList,
    update: op::UpdateTrafficMatchingList,
    delete: op::DeleteTrafficMatchingList,
    list: op::GetTrafficMatchingLists,
}
