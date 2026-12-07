//! `DnsPolicy`: A local DNS record (A, AAAA, CNAME, MX, SRV, TXT) or a forward-domain rule.

use unifi_api::{op, types};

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
    id: dns_policy_id,
    get: op::GetDnsPolicy,
    create: op::CreateDnsPolicy,
    update: op::UpdateDnsPolicy,
    delete: op::DeleteDnsPolicy,
    list: op::GetDnsPolicyPage,
}
