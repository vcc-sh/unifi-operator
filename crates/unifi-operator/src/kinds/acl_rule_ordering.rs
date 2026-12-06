//! `AclRuleOrdering`: the order of a site's ACL rules. One per site; the external name is the
//! constant `acl-rules`.

use serde_json::Value;
use unifi_api::{ApiResponse, types};

use crate::{
    crd::managed::managed_kind,
    reconcile::{Deletion, Error, External, ExternalContext},
};

pub const EXTERNAL_NAME: &str = "acl-rules";

managed_kind! {
    /// The order of the site's ACL rules, by id or by AclRule reference.
    kind: AclRuleOrdering = "AclRuleOrdering",
    plural: "aclruleorderings",
    shortname: "uaclo",
    spec: AclRuleOrderingSpec,
    status: AclRuleOrderingStatus = "AclRuleOrderingStatus",
    params: types::SpecAclRuleOrdering,
}

impl External for AclRuleOrdering {
    type Body = types::AclRuleOrdering;
    const SUPPORTS_CREATE: bool = false;

    fn external_name_from_body(_body: &Value) -> Option<String> {
        Some(EXTERNAL_NAME.into())
    }

    fn external_name_of(_observed: &Value) -> Option<String> {
        Some(EXTERNAL_NAME.into())
    }

    async fn observe(cx: &ExternalContext, _external: &str) -> Result<Option<Value>, Error> {
        let ordering = cx
            .client
            .raw()
            .get_acl_rule_ordering()
            .site_id(cx.site)
            .send()
            .api()
            .await?;
        Ok(Some(serde_json::to_value(ordering)?))
    }

    async fn create(_cx: &ExternalContext, _body: Value) -> Result<Value, Error> {
        Err(Error::Invalid(
            "the ACL rule ordering always exists; it cannot be created".into(),
        ))
    }

    async fn update(cx: &ExternalContext, _external: &str, body: Value) -> Result<Value, Error> {
        let body: types::AclRuleOrdering = serde_json::from_value(body)?;
        let updated = cx
            .client
            .raw()
            .update_acl_rule_ordering()
            .site_id(cx.site)
            .body(body)
            .send()
            .api()
            .await?;
        Ok(serde_json::to_value(updated)?)
    }

    // Orderings belong to the console; nothing to remove.
    async fn delete(_cx: &ExternalContext, _external: &str) -> Result<Deletion, Error> {
        Ok(Deletion::AlreadyGone)
    }
}
