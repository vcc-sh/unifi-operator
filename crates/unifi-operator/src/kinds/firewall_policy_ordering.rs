//! `FirewallPolicyOrdering`: the order of user-defined policies between one pair of zones.
//!
//! Orderings are not objects on the console: each zone pair always has one. The resource's
//! external name is `<sourceZoneId>--<destinationZoneId>`, there is no create or delete, and
//! the ordering lists hold policy references.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unifi_api::{ApiResponse, types};
use uuid::Uuid;

use crate::{
    crd::managed::managed_kind,
    reconcile::{Deletion, Error, External, ExternalContext, uuid},
};

/// `spec.forProvider` of a `FirewallPolicyOrdering`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FirewallPolicyOrderingParameters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_firewall_zone_id: Option<Uuid>,
    /// FirewallZone resource standing in for `sourceFirewallZoneId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_firewall_zone_ref: Option<types::ResourceReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_firewall_zone_id: Option<Uuid>,
    /// FirewallZone resource standing in for `destinationFirewallZoneId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_firewall_zone_ref: Option<types::ResourceReference>,
    /// Policies before and after the system-defined ones, by id or by FirewallPolicy
    /// reference.
    pub ordered_firewall_policy_ids: types::SpecOrderedFirewallPolicyIDs,
}

/// The validated desired state once references are resolved.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallPolicyOrderingBody {
    pub source_firewall_zone_id: Uuid,
    pub destination_firewall_zone_id: Uuid,
    pub ordered_firewall_policy_ids: types::OrderedFirewallPolicyIDs,
}

managed_kind! {
    /// The order of user-defined firewall policies between a source and a destination zone.
    kind: FirewallPolicyOrdering = "FirewallPolicyOrdering",
    plural: "firewallpolicyorderings",
    shortname: "ufwo",
    spec: FirewallPolicyOrderingSpec,
    status: FirewallPolicyOrderingStatus = "FirewallPolicyOrderingStatus",
    params: FirewallPolicyOrderingParameters,
}

fn zone_pair(external: &str) -> Result<(Uuid, Uuid), Error> {
    let (src, dst) = external
        .split_once("--")
        .ok_or_else(|| Error::Invalid(format!("external name {external:?} is not <src>--<dst>")))?;
    Ok((uuid(src)?, uuid(dst)?))
}

async fn observe_pair(cx: &ExternalContext, src: Uuid, dst: Uuid) -> Result<Value, Error> {
    let ordering = cx
        .client
        .raw()
        .get_firewall_policy_ordering()
        .site_id(cx.site)
        .source_firewall_zone_id(src)
        .destination_firewall_zone_id(dst)
        .send()
        .api()
        .await?;
    Ok(json!({
        "sourceFirewallZoneId": src,
        "destinationFirewallZoneId": dst,
        "orderedFirewallPolicyIds": ordering.ordered_firewall_policy_ids,
    }))
}

impl External for FirewallPolicyOrdering {
    type Body = FirewallPolicyOrderingBody;
    const SUPPORTS_CREATE: bool = false;

    fn external_name_from_body(body: &Value) -> Option<String> {
        let src = body.get("sourceFirewallZoneId")?.as_str()?;
        let dst = body.get("destinationFirewallZoneId")?.as_str()?;
        Some(format!("{src}--{dst}"))
    }

    fn external_name_of(observed: &Value) -> Option<String> {
        Self::external_name_from_body(observed)
    }

    async fn observe(cx: &ExternalContext, external: &str) -> Result<Option<Value>, Error> {
        let (src, dst) = zone_pair(external)?;
        match observe_pair(cx, src, dst).await {
            Ok(v) => Ok(Some(v)),
            Err(Error::Api(e)) if e.is_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn create(_cx: &ExternalContext, _body: Value) -> Result<Value, Error> {
        Err(Error::Invalid(
            "orderings cannot be created; they exist per zone pair".into(),
        ))
    }

    async fn update(cx: &ExternalContext, external: &str, body: Value) -> Result<Value, Error> {
        let (src, dst) = zone_pair(external)?;
        let body: FirewallPolicyOrderingBody = serde_json::from_value(body)?;
        let dto = types::IntegrationFirewallPolicyOrderingDto {
            ordered_firewall_policy_ids: body.ordered_firewall_policy_ids,
        };
        cx.client
            .raw()
            .update_firewall_policy_ordering()
            .site_id(cx.site)
            .source_firewall_zone_id(src)
            .destination_firewall_zone_id(dst)
            .body(dto)
            .send()
            .api()
            .await?;
        observe_pair(cx, src, dst).await
    }

    // Orderings belong to the console; nothing to remove.
    async fn delete(_cx: &ExternalContext, _external: &str) -> Result<Deletion, Error> {
        Ok(Deletion::AlreadyGone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ordering that names policies on one side only still converts: the other, empty list
    /// is written by the spec type because the API type requires it.
    #[test]
    fn one_sided_ordering_forms_a_body() {
        let params: FirewallPolicyOrderingParameters = serde_json::from_value(json!({
            "sourceFirewallZoneId": "11111111-1111-1111-1111-111111111111",
            "destinationFirewallZoneId": "22222222-2222-2222-2222-222222222222",
            "orderedFirewallPolicyIds": {
                "beforeSystemDefined": ["33333333-3333-3333-3333-333333333333"]
            }
        }))
        .unwrap();
        let raw = serde_json::to_value(&params).unwrap();
        let body: FirewallPolicyOrderingBody = serde_json::from_value(raw).unwrap();
        assert!(
            body.ordered_firewall_policy_ids
                .after_system_defined
                .is_empty()
        );
        assert_eq!(
            body.ordered_firewall_policy_ids.before_system_defined.len(),
            1
        );
    }
}
