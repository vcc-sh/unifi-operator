//! Custom resource types.

use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod managed;
pub mod provider_config;
pub mod schema;

pub use managed::*;
pub use provider_config::{ProviderConfig, ProviderConfigSpec, ProviderConfigStatus, SecretKeyRef};

/// Reference to a `ProviderConfig` in the resource's namespace.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfigRef {
    pub name: String,
}

impl Default for ProviderConfigRef {
    fn default() -> Self {
        Self {
            name: "default".into(),
        }
    }
}

/// What the operator may do to the external object. Crossplane semantics: `*` is everything,
/// an empty list pauses reconciliation.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum ManagementPolicy {
    #[serde(rename = "*")]
    All,
    Observe,
    Create,
    Update,
    Delete,
    LateInitialize,
}

/// The `managementPolicies` list with its default of `["*"]`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(transparent)]
pub struct ManagementPolicies(pub Vec<ManagementPolicy>);

impl Default for ManagementPolicies {
    fn default() -> Self {
        Self(vec![ManagementPolicy::All])
    }
}

impl ManagementPolicies {
    pub fn allows(&self, policy: ManagementPolicy) -> bool {
        self.0
            .iter()
            .any(|p| *p == ManagementPolicy::All || *p == policy)
    }

    pub fn is_paused(&self) -> bool {
        self.0.is_empty()
    }

    pub fn observe_only(&self) -> bool {
        !self.is_paused()
            && !self.allows(ManagementPolicy::Create)
            && !self.allows(ManagementPolicy::Update)
            && !self.allows(ManagementPolicy::Delete)
    }
}

/// What happens to the console object when the custom resource is deleted. Defaults to
/// `Orphan`: deleting a resource never removes configuration from the console unless asked.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum DeletionPolicy {
    #[default]
    Orphan,
    Delete,
}

/// The conditions every managed resource reports. Sorted in this order in `status.conditions`.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
pub enum ConditionType {
    /// The console object exists.
    Ready,
    /// The last reconcile completed.
    Synced,
    /// Operator-specific: the console object matches `forProvider`.
    UpToDate,
}

/// `metav1.ConditionStatus`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum ConditionStatus {
    True,
    False,
    Unknown,
}

impl From<bool> for ConditionStatus {
    fn from(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }
}

/// Why a condition has its status.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub enum Reason {
    Available,
    Unavailable,
    ReconcileSuccess,
    ReconcileError,
    ReconcilePaused,
    InSync,
    Drift,
    UpdateNotAllowed,
}

/// A status condition, in the shape of `metav1.Condition`.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub type_: ConditionType,
    pub status: ConditionStatus,
    pub reason: Reason,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transition_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}

impl Condition {
    pub fn new(
        type_: ConditionType,
        status: impl Into<ConditionStatus>,
        reason: Reason,
        message: impl Into<String>,
    ) -> Self {
        Self {
            type_,
            status: status.into(),
            reason,
            message: message.into(),
            last_transition_time: None,
            observed_generation: None,
        }
    }

    pub fn is_true(&self) -> bool {
        self.status == ConditionStatus::True
    }
}

/// Merge new conditions into the existing list, keeping `lastTransitionTime` where status and
/// reason did not change.
pub fn merge_conditions(
    existing: &[Condition],
    mut new: Vec<Condition>,
    generation: Option<i64>,
) -> Vec<Condition> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    for c in &mut new {
        c.observed_generation = generation;
        c.last_transition_time = existing
            .iter()
            .find(|e| e.type_ == c.type_ && e.status == c.status && e.reason == c.reason)
            .and_then(|e| e.last_transition_time.clone())
            .or_else(|| Some(now.clone()));
    }
    new.sort_by_key(|c| c.type_);
    new
}

/// Parse a Go-style duration such as `5m`, `1h30m`, `90s`. `None` for anything else,
/// including values too large for a [`Duration`].
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut total = 0f64;
    let mut number = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() || c == '.' {
            number.push(c);
        } else {
            let n: f64 = number.parse().ok()?;
            number.clear();
            total += match c {
                'h' => n * 3600.0,
                'm' => n * 60.0,
                's' => n,
                _ => return None,
            };
        }
    }
    if !number.is_empty() {
        return None;
    }
    Duration::try_from_secs_f64(total).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policies_allow_everything() {
        let p = ManagementPolicies::default();
        assert!(p.allows(ManagementPolicy::Delete));
        assert!(!p.observe_only());
        let o = ManagementPolicies(vec![ManagementPolicy::Observe]);
        assert!(o.observe_only());
        assert!(!o.allows(ManagementPolicy::Update));
        assert!(ManagementPolicies(vec![]).is_paused());
    }

    #[test]
    fn policies_serialize_like_crossplane() {
        let json = serde_json::to_string(&ManagementPolicies::default()).unwrap();
        assert_eq!(json, r#"["*"]"#);
        let parsed: ManagementPolicies = serde_json::from_str(r#"["Observe","Update"]"#).unwrap();
        assert!(parsed.allows(ManagementPolicy::Update));
    }

    #[test]
    fn conditions_serialize_like_metav1() {
        let c = Condition::new(
            ConditionType::UpToDate,
            false,
            Reason::UpdateNotAllowed,
            "x",
        );
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({
                "type": "UpToDate", "status": "False", "reason": "UpdateNotAllowed", "message": "x"
            })
        );
    }

    #[test]
    fn transition_time_survives_unchanged_conditions() {
        let old = vec![Condition {
            last_transition_time: Some("2026-01-01T00:00:00Z".into()),
            ..Condition::new(ConditionType::Ready, true, Reason::Available, "")
        }];
        let merged = merge_conditions(
            &old,
            vec![
                Condition::new(ConditionType::Synced, false, Reason::ReconcileError, "boom"),
                Condition::new(ConditionType::Ready, true, Reason::Available, "still fine"),
            ],
            Some(3),
        );
        assert_eq!(merged[0].type_, ConditionType::Ready);
        assert_eq!(
            merged[0].last_transition_time.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(merged[0].observed_generation, Some(3));
        assert!(merged[1].last_transition_time.is_some());
    }

    #[test]
    fn go_durations() {
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("90s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("5"), None);
        assert_eq!(parse_duration("5d"), None);
        assert_eq!(parse_duration("100000000000000000000h"), None, "overflow");
    }
}
