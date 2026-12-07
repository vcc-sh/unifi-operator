//! The shape shared by every managed kind, and the macro that stamps it out.

use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

/// Arbitrary JSON kept verbatim by the API server (`x-kubernetes-preserve-unknown-fields`).
/// Used for `status.atProvider`, which mirrors whatever the console returned.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(transparent)]
pub struct Preserved(pub serde_json::Value);

impl JsonSchema for Preserved {
    fn schema_name() -> Cow<'static, str> {
        "Preserved".into()
    }

    fn inline_schema() -> bool {
        true
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "x-kubernetes-preserve-unknown-fields": true
        })
    }
}

/// Define a managed kind: the custom resource (spec, status, CRD metadata) and its
/// [`crate::reconcile::ManagedResource`] implementation.
///
/// `params` is the `spec.forProvider` type, normally a `Spec*` type generated in `unifi-api`
/// from the API's create/update schema with `…Ref` fields added.
macro_rules! managed_kind {
    (
        $(#[doc = $doc:literal])*
        kind: $kind:ident = $kind_lit:literal,
        plural: $plural:literal,
        shortname: $short:literal,
        spec: $spec:ident,
        status: $status:ident = $status_lit:literal,
        params: $params:ty $(,)?
    ) => {
        $(#[doc = $doc])*
        #[derive(
            ::kube::CustomResource,
            Clone,
            Debug,
            ::serde::Deserialize,
            ::serde::Serialize,
            ::schemars::JsonSchema,
        )]
        #[kube(
            group = "network.unifi.vcc.sh",
            version = "v1alpha1",
            kind = $kind_lit,
            plural = $plural,
            shortname = $short,
            namespaced,
            status = $status_lit,
            category = "unifi",
            printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
            printcolumn = r#"{"name":"Synced","type":"string","jsonPath":".status.conditions[?(@.type==\"Synced\")].status"}"#,
            printcolumn = r#"{"name":"UpToDate","type":"string","jsonPath":".status.conditions[?(@.type==\"UpToDate\")].status"}"#,
            printcolumn = r#"{"name":"External-Name","type":"string","jsonPath":".status.externalName"}"#,
            printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
        )]
        #[serde(rename_all = "camelCase")]
        #[schemars(transform = $crate::crd::schema::unify_unions)]
        pub struct $spec {
            /// ProviderConfig in this namespace that reaches the console.
            #[serde(default)]
            pub provider_config_ref: $crate::crd::ProviderConfigRef,
            /// What the operator may do: `["*"]`, or any of `Observe`, `Create`, `Update`,
            /// `Delete`. `["Observe"]` adopts and reports without ever writing.
            #[serde(default)]
            pub management_policies: $crate::crd::ManagementPolicies,
            /// Whether deleting this resource deletes the console object. Default `Orphan`.
            #[serde(default)]
            pub deletion_policy: $crate::crd::DeletionPolicy,
            /// The console object, in the API's own shape. Fields ending in `Ref`/`Refs` name
            /// resources of this operator instead of console ids.
            pub for_provider: $params,
        }

        #[derive(Clone, Debug, Default, ::serde::Deserialize, ::serde::Serialize, ::schemars::JsonSchema)]
        #[serde(rename_all = "camelCase")]
        pub struct $status {
            /// The console's current object, secrets redacted.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub at_provider: Option<$crate::crd::Preserved>,
            /// Console id of the managed object.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub external_name: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub observed_generation: Option<i64>,
            #[serde(default)]
            pub conditions: Vec<$crate::crd::Condition>,
        }

        impl $crate::reconcile::ManagedResource for $kind {
            type Params = $params;

            fn params(&self) -> &Self::Params {
                &self.spec.for_provider
            }
            fn provider_config_ref(&self) -> &$crate::crd::ProviderConfigRef {
                &self.spec.provider_config_ref
            }
            fn management_policies(&self) -> &$crate::crd::ManagementPolicies {
                &self.spec.management_policies
            }
            fn deletion_policy(&self) -> $crate::crd::DeletionPolicy {
                self.spec.deletion_policy
            }
            fn status_external_name(&self) -> Option<&str> {
                self.status.as_ref()?.external_name.as_deref()
            }
            fn conditions(&self) -> &[$crate::crd::Condition] {
                self.status
                    .as_ref()
                    .map(|s| s.conditions.as_slice())
                    .unwrap_or_default()
            }
        }
    };
}
pub(crate) use managed_kind;
