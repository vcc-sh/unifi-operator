//! `FirewallPolicy`: A zone-based firewall policy: action, source and destination filters, protocol scope, schedule.

use unifi_api::types;

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A zone-based firewall policy: action, source and destination filters, protocol scope, schedule.
    kind: FirewallPolicy = "FirewallPolicy",
    plural: "firewallpolicies",
    shortname: "ufwp",
    spec: FirewallPolicySpec,
    status: FirewallPolicyStatus = "FirewallPolicyStatus",
    params: types::SpecCreateOrUpdateFirewallPolicy,
}

crud_external! {
    FirewallPolicy,
    body: types::CreateOrUpdateFirewallPolicy,
    get: get_firewall_policy(firewall_policy_id),
    create: create_firewall_policy,
    update: update_firewall_policy,
    delete: delete_firewall_policy,
    list: get_firewall_policies,
}
