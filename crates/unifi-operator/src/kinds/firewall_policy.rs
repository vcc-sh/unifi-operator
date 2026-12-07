//! `FirewallPolicy`: A zone-based firewall policy: action, source and destination filters, protocol scope, schedule.

use unifi_api::{op, types};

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
    id: firewall_policy_id,
    get: op::GetFirewallPolicy,
    create: op::CreateFirewallPolicy,
    update: op::UpdateFirewallPolicy,
    delete: op::DeleteFirewallPolicy,
    list: op::GetFirewallPolicies,
}
