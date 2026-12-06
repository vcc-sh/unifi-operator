//! `DnsPolicy`: A local DNS record (A, AAAA, CNAME, MX, SRV, TXT) or a forward-domain rule.

use unifi_api::types;

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A local DNS record (A, AAAA, CNAME, MX, SRV, TXT) or a forward-domain rule.
    kind: DnsPolicy = "DnsPolicy",
    plural: "dnspolicies",
    shortname: "udns",
    spec: DnsPolicySpec,
    status: DnsPolicyStatus = "DnsPolicyStatus",
    params: types::SpecCreateOrUpdateDnsPolicy,
}

crud_external! {
    DnsPolicy,
    body: types::CreateOrUpdateDnsPolicy,
    get: get_dns_policy(dns_policy_id),
    create: create_dns_policy,
    update: update_dns_policy,
    delete: delete_dns_policy,
    list: get_dns_policy_page,
}
