//! `ProviderConfig`: how to reach one console and which of its sites to manage.

use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Condition;

/// Key in a Secret.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyRef {
    /// Secret in the ProviderConfig's namespace.
    pub name: String,
    /// Key holding the API key.
    #[serde(default = "default_api_key_key")]
    pub key: String,
}

fn default_api_key_key() -> String {
    "api-key".into()
}

/// Connection to a UniFi Network console. Managed resources in the same namespace select it
/// by name through `spec.providerConfigRef`.
#[derive(CustomResource, Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[kube(
    group = "unifi.homelab.dev",
    version = "v1alpha1",
    kind = "ProviderConfig",
    plural = "providerconfigs",
    namespaced,
    status = "ProviderConfigStatus",
    shortname = "upc",
    printcolumn = r#"{"name":"Console","type":"string","jsonPath":".spec.console"}"#,
    printcolumn = r#"{"name":"Site","type":"string","jsonPath":".status.siteName"}"#,
    printcolumn = r#"{"name":"Version","type":"string","jsonPath":".status.applicationVersion"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigSpec {
    /// Console address, for example `https://192.0.2.1` or `console.example.net:8443`. `https://`
    /// is assumed and the Integration API path is appended when missing.
    #[schemars(length(min = 1))]
    pub console: String,
    /// Site to manage, by name or internal reference. Required when the console has several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Secret holding the API key.
    pub api_key_secret_ref: SecretKeyRef,
    /// Accept the console's certificate without verification (factory self-signed certificate).
    #[serde(default)]
    pub insecure_skip_verify: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}
