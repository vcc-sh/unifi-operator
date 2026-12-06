//! `TrafficMatchingList`: A named list of IPv4 addresses, IPv6 addresses or ports that firewall policies reference.

use unifi_api::types;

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
    get: get_traffic_matching_list(traffic_matching_list_id),
    create: create_traffic_matching_list,
    update: update_traffic_matching_list,
    delete: delete_traffic_matching_list,
    list: get_traffic_matching_lists,
}
