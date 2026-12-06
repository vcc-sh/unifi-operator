//! UniFi Network configuration as Kubernetes custom resources.
//!
//! Every managed kind follows the Crossplane managed-resource conventions (`spec.forProvider`,
//! `spec.managementPolicies`, `spec.providerConfigRef`, `status.atProvider`, `Ready`/`Synced`
//! conditions, the `crossplane.io/external-name` annotation) without requiring Crossplane.
//!
//! - [`crd`]: the custom resource types and the generated CRD manifests.
//! - [`reconcile`]: the generic reconciler, parameterised by [`reconcile::External`].
//! - [`kinds`]: one [`reconcile::External`] implementation per API object.
//! - [`provider`]: turns a `ProviderConfig` and its Secret into an API client.
//! - [`secrets`]: fills `…SecretRef` fields from Secrets without storing the values.

pub mod crd;
pub mod kinds;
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

/// Annotations shared with Crossplane tooling.
pub mod annotations {
    pub const EXTERNAL_NAME: &str = "crossplane.io/external-name";
    pub const PAUSED: &str = "crossplane.io/paused";
    pub const POLL_INTERVAL: &str = "crossplane.io/poll-interval";
}
