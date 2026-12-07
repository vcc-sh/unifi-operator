//! One module per managed kind. Each defines the custom resource with `managed_kind!` and the
//! API calls with `crud_external!` (or by hand for the ordering kinds).

use kube::{Api, CustomResourceExt};
use serde_json::Value;

use crate::{
    reconcile::{Error, ManagedResource},
    refs::{RefKind, Resolver},
};

pub mod acl_rule;
pub mod acl_rule_ordering;
pub mod dns_policy;
pub mod firewall_policy;
pub mod firewall_policy_ordering;
pub mod firewall_zone;
pub mod network;
pub mod traffic_matching_list;
pub mod wifi_broadcast;

pub use acl_rule::AclRule;
pub use acl_rule_ordering::AclRuleOrdering;
pub use dns_policy::DnsPolicy;
pub use firewall_policy::FirewallPolicy;
pub use firewall_policy_ordering::FirewallPolicyOrdering;
pub use firewall_zone::FirewallZone;
pub use network::Network;
pub use traffic_matching_list::TrafficMatchingList;
pub use wifi_broadcast::WifiBroadcast;

/// Every CRD this operator serves, in install order.
pub fn crds()
-> Vec<k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition>
{
    vec![
        crate::crd::ProviderConfig::crd(),
        Network::crd(),
        WifiBroadcast::crd(),
        FirewallZone::crd(),
        FirewallPolicy::crd(),
        FirewallPolicyOrdering::crd(),
        DnsPolicy::crd(),
        AclRule::crd(),
        AclRuleOrdering::crd(),
        TrafficMatchingList::crd(),
    ]
}

/// Resolves `…Ref` fields against resources in one namespace.
pub struct KubeResolver {
    kube: kube::Client,
    namespace: String,
}

impl KubeResolver {
    pub fn new(kube: kube::Client, namespace: &str) -> Self {
        Self {
            kube,
            namespace: namespace.to_string(),
        }
    }

    async fn external_of<K: ManagedResource>(&self, name: &str) -> Result<Option<String>, Error> {
        let api: Api<K> = Api::namespaced(self.kube.clone(), &self.namespace);
        match api.get_opt(name).await? {
            Some(obj) => Ok(obj.external_name()),
            None => Ok(None),
        }
    }
}

impl Resolver for KubeResolver {
    async fn resolve(&self, kind: RefKind, name: &str) -> Result<Option<String>, Error> {
        match kind {
            RefKind::Network => self.external_of::<Network>(name).await,
            RefKind::FirewallZone => self.external_of::<FirewallZone>(name).await,
            RefKind::FirewallPolicy => self.external_of::<FirewallPolicy>(name).await,
            RefKind::TrafficMatchingList => self.external_of::<TrafficMatchingList>(name).await,
            RefKind::AclRule => self.external_of::<AclRule>(name).await,
        }
    }
}

/// Name an object is matched by when adopting without an external name.
pub(crate) fn matches_by_name(desired: &Value, candidate: &Value) -> bool {
    ["name", "domain"].iter().any(|key| {
        let d = desired.get(key).and_then(Value::as_str);
        d.is_some() && d == candidate.get(key).and_then(Value::as_str)
    })
}

/// Implement [`crate::reconcile::External`] for a kind with the usual get/create/update/delete
/// operations plus a list for adoption by name.
macro_rules! crud_external {
    (
        $kind:ident,
        body: $body:ty,
        id: $id:ident,
        get: $get:path,
        create: $create:path,
        update: $update:path,
        delete: $delete:path $({ $($delete_extra:tt)* })?,
        list: $list:path $(,)?
    ) => {
        impl $crate::reconcile::External for $kind {
            type Body = $body;

            async fn observe(
                cx: &$crate::reconcile::ExternalContext,
                external: &str,
            ) -> Result<Option<::serde_json::Value>, $crate::reconcile::Error> {
                // A path fragment cannot head a struct literal; an alias can.
                type GetOp = $get;
                let id = $crate::reconcile::uuid(external)?;
                match cx.client
                    .execute(GetOp { site_id: cx.site, $id: id })
                    .await {
                    Ok(v) => Ok(Some(::serde_json::to_value(v)?)),
                    Err(e) if e.is_not_found() => Ok(None),
                    Err(e) => Err(e.into()),
                }
            }

            async fn create(
                cx: &$crate::reconcile::ExternalContext,
                body: ::serde_json::Value,
            ) -> Result<::serde_json::Value, $crate::reconcile::Error> {
                // A path fragment cannot head a struct literal; an alias can.
                type CreateOp = $create;
                let body: $body = ::serde_json::from_value(body)?;
                let created = cx.client
                    .execute(CreateOp { site_id: cx.site, body })
                    .await?;
                Ok(::serde_json::to_value(created)?)
            }

            async fn update(
                cx: &$crate::reconcile::ExternalContext,
                external: &str,
                body: ::serde_json::Value,
            ) -> Result<::serde_json::Value, $crate::reconcile::Error> {
                // A path fragment cannot head a struct literal; an alias can.
                type UpdateOp = $update;
                let id = $crate::reconcile::uuid(external)?;
                let body: $body = ::serde_json::from_value(body)?;
                let updated = cx.client
                    .execute(UpdateOp { site_id: cx.site, $id: id, body })
                    .await?;
                Ok(::serde_json::to_value(updated)?)
            }

            async fn delete(
                cx: &$crate::reconcile::ExternalContext,
                external: &str,
            ) -> Result<$crate::reconcile::Deletion, $crate::reconcile::Error> {
                // A path fragment cannot head a struct literal; an alias can.
                type DeleteOp = $delete;
                let id = $crate::reconcile::uuid(external)?;
                match cx.client
                    .execute(DeleteOp { site_id: cx.site, $id: id, $($($delete_extra)*)? })
                    .await {
                    Ok(()) => Ok($crate::reconcile::Deletion::Deleted),
                    Err(e) if e.is_not_found() => Ok($crate::reconcile::Deletion::AlreadyGone),
                    Err(e) => Err(e.into()),
                }
            }

            async fn find(
                cx: &$crate::reconcile::ExternalContext,
                desired: &::serde_json::Value,
            ) -> Result<Option<::serde_json::Value>, $crate::reconcile::Error> {
                // A path fragment cannot head a struct literal; an alias can.
                type ListOp = $list;
                let all = cx
                    .client
                    .collect_all(ListOp { site_id: cx.site, query: Default::default() })
                    .await?;
                for item in all {
                    let candidate = ::serde_json::to_value(item)?;
                    if $crate::kinds::matches_by_name(desired, &candidate) {
                        return Ok(Some(candidate));
                    }
                }
                Ok(None)
            }
        }
    };
}
pub(crate) use crud_external;
