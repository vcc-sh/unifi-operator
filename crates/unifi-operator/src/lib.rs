//! UniFi Network configuration as Kubernetes custom resources.
//!
//! Every managed kind follows the Crossplane managed-resource conventions (`spec.forProvider`,
//! `spec.managementPolicies`, `spec.providerConfigRef`, `status.atProvider`, `Ready`/`Synced`
//! conditions, an `external-name` annotation) without requiring Crossplane.
//!
//! - [`crd`]: the custom resource types and the generated CRD manifests.
//! - [`reconcile`]: the generic reconciler, parameterised by [`reconcile::External`].
//! - [`kinds`]: one [`reconcile::External`] implementation per API object.
//! - [`provider`]: turns a `ProviderConfig` and its Secret into an API client.
//! - [`secrets`]: fills `…SecretRef` fields from Secrets without storing the values.
//! - [`import`]: turns a `unifictl export` directory into resources that adopt the console's objects.

pub mod crd;
pub mod import;
pub mod kinds;
pub mod logging;
pub mod provider;
pub mod reconcile;
pub mod refs;
pub mod secrets;

/// API group of every custom resource.
pub const GROUP: &str = "unifi.homelab.dev";
/// Field manager used for status and annotation patches.
pub const MANAGER: &str = "unifi-operator";
/// Finalizer placed on managed resources.
pub const FINALIZER: &str = "unifi.homelab.dev/managed";

/// Annotations the operator reads and writes. Same meanings as Crossplane's `external-name`,
/// `paused` and `poll-interval`, under this operator's own group.
pub mod annotations {
    /// Console id of the object a resource manages; set it to adopt an existing object.
    pub const EXTERNAL_NAME: &str = "unifi.homelab.dev/external-name";
    /// `"true"` stops reconciling the resource until removed.
    pub const PAUSED: &str = "unifi.homelab.dev/paused";
    /// Per-resource drift poll interval (humantime), overriding the operator's default.
    pub const POLL_INTERVAL: &str = "unifi.homelab.dev/poll-interval";
    /// RFC 3339 time of the last create attempt, written before the console call.
    pub const EXTERNAL_CREATE_PENDING: &str = "unifi.homelab.dev/external-create-pending";
    /// RFC 3339 time the last create's id was recorded, written with `external-name`.
    pub const EXTERNAL_CREATE_SUCCEEDED: &str = "unifi.homelab.dev/external-create-succeeded";
    /// RFC 3339 time the last create was reported failed by the console.
    pub const EXTERNAL_CREATE_FAILED: &str = "unifi.homelab.dev/external-create-failed";

    #[cfg(test)]
    mod tests {
        #[test]
        fn annotations_live_under_the_api_group() {
            for key in [
                super::EXTERNAL_NAME,
                super::PAUSED,
                super::POLL_INTERVAL,
                super::EXTERNAL_CREATE_PENDING,
                super::EXTERNAL_CREATE_SUCCEEDED,
                super::EXTERNAL_CREATE_FAILED,
            ] {
                assert_eq!(
                    key.split_once('/').map(|(g, _)| g),
                    Some(crate::GROUP),
                    "{key}"
                );
            }
        }
    }
}
