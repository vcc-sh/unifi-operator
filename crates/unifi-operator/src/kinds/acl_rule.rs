//! `AclRule`: A switch ACL rule (IPv4 or MAC).

use unifi_api::{op, types};

use crate::{crd::managed::managed_kind, kinds::crud_external};

managed_kind! {
    /// A switch ACL rule (IPv4 or MAC).
    kind: AclRule = "AclRule",
    plural: "aclrules",
    shortname: "uacl",
    spec: AclRuleSpec,
    status: AclRuleStatus = "AclRuleStatus",
    params: types::SpecAclRuleUpdate,
}

crud_external! {
    AclRule,
    body: types::AclRuleUpdate,
    id: acl_rule_id,
    get: op::GetAclRule,
    create: op::CreateAclRule,
    update: op::UpdateAclRule,
    delete: op::DeleteAclRule,
    list: op::GetAclRulePage,
}
