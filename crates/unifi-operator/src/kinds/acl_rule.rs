//! `AclRule`: A switch ACL rule (IPv4 or MAC).

use unifi_api::types;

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
    get: get_acl_rule(acl_rule_id),
    create: create_acl_rule,
    update: update_acl_rule,
    delete: delete_acl_rule,
    list: get_acl_rule_page,
}
