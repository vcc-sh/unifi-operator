//! Prometheus metrics: one registry, the families the controllers record into, and the
//! `reqwest-metered` families every console client shares.
//!
//! Metric names and labels are a public contract (dashboards and alerts match on them): add,
//! never rename. Labels never carry a URL, a console id, a console name or a secret.

use std::{
    borrow::Cow,
    collections::HashMap,
    fmt::{self, Write as _},
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, SystemTime},
};

pub mod resources;

use kube::runtime::reflector::Store;
use parking_lot::Mutex;
use prometheus_client::{
    encoding::{EncodeLabelSet, EncodeLabelValue, LabelValueEncoder, text},
    metrics::{counter::Counter, family::Family, gauge::Gauge, histogram::Histogram},
    registry::{Registry, Unit},
};
use reqwest_metered::Families;
use strum::IntoStaticStr;

use crate::{metrics::resources::ResourceCollector, reconcile::ManagedResource};

/// Prefix of every series.
pub const PREFIX: &str = "unifi_operator";
/// Sub-prefix of the console client series (`unifi_operator_http_client_…`).
pub const HTTP_CLIENT_PREFIX: &str = "http_client";
/// Histogram buckets for a reconcile, in seconds: one console round trip is tens of
/// milliseconds, a create with references a few seconds, a backed-off retry up to a minute.
pub const RECONCILE_BUCKETS: [f64; 10] = [0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0];

/// How a reconcile ended.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum ReconcileOutcome {
    Ok,
    Error,
    Paused,
}

/// A console call that changed something.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum ExternalAction {
    Create,
    Update,
    Delete,
}

impl EncodeLabelValue for ReconcileOutcome {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for ExternalAction {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for crate::crd::ConditionType {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

impl EncodeLabelValue for crate::crd::ConditionStatus {
    fn encode(&self, encoder: &mut LabelValueEncoder) -> fmt::Result {
        encoder.write_str(self.into())
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabels {
    kind: Cow<'static, str>,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ReconcileLabels {
    kind: Cow<'static, str>,
    outcome: ReconcileOutcome,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ErrorLabels {
    kind: Cow<'static, str>,
    reason: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ActionLabels {
    kind: Cow<'static, str>,
    action: ExternalAction,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ResourceLabels {
    kind: Cow<'static, str>,
    namespace: String,
    name: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderLabels {
    namespace: String,
    name: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderInfoLabels {
    namespace: String,
    name: String,
    application_version: String,
}

/// The registry and every family the operator records into. One per process, shared through
/// `Context`; the HTTP server encodes it on each scrape.
#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    /// The console client families; each ProviderConfig's client gets a handle via
    /// [`Metrics::module_for`].
    pub http: Families,
    reconciles: Family<ReconcileLabels, Counter>,
    reconcile_duration: Family<KindLabels, Histogram>,
    reconcile_errors: Family<ErrorLabels, Counter>,
    external_actions: Family<ActionLabels, Counter>,
    resource_last_reconcile: Family<ResourceLabels, Gauge<f64, AtomicU64>>,
    provider_ready: Family<ProviderLabels, Gauge>,
    provider_info: Family<ProviderInfoLabels, Gauge>,
    /// The `provider_info` series currently exposed per provider, so a version change or an
    /// outage removes the old series instead of leaving it at 1 beside the new one.
    provider_versions: Mutex<HashMap<(String, String), String>>,
    controller_stream_errors: Family<KindLabels, Counter>,
    resources: Arc<ResourceCollector>,
}

impl Default for Metrics {
    fn default() -> Self {
        let mut registry = Registry::with_prefix(PREFIX);
        let http = Families::default();
        http.register(registry.sub_registry_with_prefix(HTTP_CLIENT_PREFIX));

        let reconciles = Family::<ReconcileLabels, Counter>::default();
        registry.register(
            "reconciles",
            "Reconciles by kind and outcome",
            reconciles.clone(),
        );
        let reconcile_duration = Family::<KindLabels, Histogram>::new_with_constructor(|| {
            Histogram::new(RECONCILE_BUCKETS)
        });
        registry.register_with_unit(
            "reconcile_duration",
            "Duration of a reconcile, paused ones included",
            Unit::Seconds,
            reconcile_duration.clone(),
        );
        let reconcile_errors = Family::<ErrorLabels, Counter>::default();
        registry.register(
            "reconcile_errors",
            "Failed reconciles by kind and error reason",
            reconcile_errors.clone(),
        );
        let external_actions = Family::<ActionLabels, Counter>::default();
        registry.register(
            "external_actions",
            "Console objects created, updated or deleted by the operator",
            external_actions.clone(),
        );
        let resource_last_reconcile = Family::<ResourceLabels, Gauge<f64, AtomicU64>>::default();
        registry.register_with_unit(
            "resource_last_reconcile_timestamp",
            "Unix time of the last completed reconcile of a resource",
            Unit::Seconds,
            resource_last_reconcile.clone(),
        );
        let provider_ready = Family::<ProviderLabels, Gauge>::default();
        registry.register(
            "provider_ready",
            "1 when the ProviderConfig's console answered the last check, else 0",
            provider_ready.clone(),
        );
        let provider_info = Family::<ProviderInfoLabels, Gauge>::default();
        registry.register(
            "provider_info",
            "Network application version of a reachable ProviderConfig's console",
            provider_info.clone(),
        );
        let controller_stream_errors = Family::<KindLabels, Counter>::default();
        registry.register(
            "controller_stream_errors",
            "Controller watch stream errors by kind (not reconcile failures)",
            controller_stream_errors.clone(),
        );
        let resources = Arc::new(ResourceCollector::default());
        registry.register_collector(Box::new(resources.clone()));

        Self {
            registry,
            http,
            reconciles,
            reconcile_duration,
            reconcile_errors,
            external_actions,
            resource_last_reconcile,
            provider_ready,
            provider_info,
            provider_versions: Mutex::new(HashMap::new()),
            controller_stream_errors,
            resources,
        }
    }
}

impl Metrics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The registry in the OpenMetrics text format.
    pub fn encode(&self) -> Result<String, fmt::Error> {
        let mut out = String::new();
        text::encode(&mut out, &self.registry)?;
        Ok(out)
    }

    /// A recording handle for the console client of one ProviderConfig
    /// (`module="<namespace>/<name>"`).
    pub fn module_for(&self, namespace: &str, name: &str) -> reqwest_metered::Metrics {
        self.http.module(format!("{namespace}/{name}"))
    }

    /// A reconcile of `kind` ended with `outcome` after `elapsed`.
    pub fn reconciled(
        &self,
        kind: impl Into<Cow<'static, str>>,
        outcome: ReconcileOutcome,
        elapsed: Duration,
    ) {
        let kind = kind.into();
        self.reconciles
            .get_or_create(&ReconcileLabels {
                kind: kind.clone(),
                outcome,
            })
            .inc();
        self.reconcile_duration
            .get_or_create(&KindLabels { kind })
            .observe(elapsed.as_secs_f64());
    }

    /// A reconcile of `kind` failed with `err`; the reason is the error's variant.
    pub fn reconcile_error(
        &self,
        kind: impl Into<Cow<'static, str>>,
        err: &crate::reconcile::Error,
    ) {
        self.reconcile_errors
            .get_or_create(&ErrorLabels {
                kind: kind.into(),
                reason: err.into(),
            })
            .inc();
    }

    /// The operator changed a console object.
    pub fn external_action(&self, kind: impl Into<Cow<'static, str>>, action: ExternalAction) {
        self.external_actions
            .get_or_create(&ActionLabels {
                kind: kind.into(),
                action,
            })
            .inc();
    }

    /// A resource completed a reconcile at `at`.
    pub fn resource_reconciled(
        &self,
        kind: impl Into<Cow<'static, str>>,
        namespace: &str,
        name: &str,
        at: SystemTime,
    ) {
        let unix = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        self.resource_last_reconcile
            .get_or_create(&ResourceLabels {
                kind: kind.into(),
                namespace: namespace.to_string(),
                name: name.to_string(),
            })
            .set(unix);
    }

    /// A resource left the cluster: drop its per-resource series.
    pub fn resource_gone(&self, kind: impl Into<Cow<'static, str>>, namespace: &str, name: &str) {
        self.resource_last_reconcile.remove(&ResourceLabels {
            kind: kind.into(),
            namespace: namespace.to_string(),
            name: name.to_string(),
        });
    }

    /// A ProviderConfig was checked: `ready` with the console's `version`, or not. An
    /// unreachable provider keeps no `provider_info` series, stale or otherwise.
    pub fn provider(&self, namespace: &str, name: &str, ready: bool, version: Option<&str>) {
        self.provider_ready
            .get_or_create(&ProviderLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
            })
            .set(i64::from(ready));
        let key = (namespace.to_string(), name.to_string());
        let current = version.filter(|_| ready).map(str::to_string);
        let previous = {
            let mut versions = self.provider_versions.lock();
            match &current {
                Some(v) => versions.insert(key, v.clone()),
                None => versions.remove(&key),
            }
        };
        if let Some(old) = previous.filter(|old| Some(old) != current.as_ref()) {
            self.provider_info.remove(&ProviderInfoLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
                application_version: old,
            });
        }
        if let Some(v) = current {
            self.provider_info
                .get_or_create(&ProviderInfoLabels {
                    namespace: namespace.to_string(),
                    name: name.to_string(),
                    application_version: v,
                })
                .set(1);
        }
    }

    /// Read `kind`'s resources from `store` on every scrape (counts by condition, and each
    /// resource's conditions).
    pub fn register_store<K: ManagedResource>(&self, store: Store<K>) {
        self.resources.register(store);
    }

    /// A ProviderConfig left the cluster: drop its series so a stale `provider_ready=0` cannot
    /// keep an alert firing for an object that no longer exists.
    pub fn provider_gone(&self, namespace: &str, name: &str) {
        let key = (namespace.to_string(), name.to_string());
        self.provider_ready.remove(&ProviderLabels {
            namespace: namespace.to_string(),
            name: name.to_string(),
        });
        if let Some(version) = self.provider_versions.lock().remove(&key) {
            self.provider_info.remove(&ProviderInfoLabels {
                namespace: namespace.to_string(),
                name: name.to_string(),
                application_version: version,
            });
        }
    }

    /// A controller's watch stream reported an error that was not a reconcile failure.
    pub fn stream_error(&self, kind: impl Into<Cow<'static, str>>) {
        self.controller_stream_errors
            .get_or_create(&KindLabels { kind: kind.into() })
            .inc();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use reqwest_metered::{MethodLabel, RouteLabel};

    use super::*;

    #[test]
    fn reconcile_outcome_and_duration_are_recorded() {
        let m = Metrics::new();
        m.reconciled(
            "Network",
            ReconcileOutcome::Error,
            Duration::from_millis(120),
        );
        let out = m.encode().unwrap();
        assert!(
            out.contains(r#"unifi_operator_reconciles_total{kind="Network",outcome="error"} 1"#),
            "{out}"
        );
        assert!(
            out.contains(r#"unifi_operator_reconcile_duration_seconds_count{kind="Network"} 1"#),
            "{out}"
        );
    }

    #[test]
    fn provider_info_is_removed_when_not_ready() {
        let m = Metrics::new();
        m.provider("unifi", "default", true, Some("11.1.61"));
        let out = m.encode().unwrap();
        assert!(
            out.contains(
                r#"unifi_operator_provider_info{namespace="unifi",name="default",application_version="11.1.61"} 1"#
            ),
            "{out}"
        );
        assert!(
            out.contains(r#"unifi_operator_provider_ready{namespace="unifi",name="default"} 1"#),
            "{out}"
        );
        m.provider("unifi", "default", false, None);
        let out = m.encode().unwrap();
        assert!(
            out.contains(r#"unifi_operator_provider_ready{namespace="unifi",name="default"} 0"#),
            "{out}"
        );
        assert!(!out.contains("unifi_operator_provider_info{"), "{out}");
    }

    #[test]
    fn a_new_version_replaces_the_old_provider_info_series() {
        let m = Metrics::new();
        m.provider("unifi", "default", true, Some("11.1.61"));
        m.provider("unifi", "default", true, Some("11.2.0"));
        let out = m.encode().unwrap();
        assert!(!out.contains(r#"application_version="11.1.61""#), "{out}");
        assert!(out.contains(r#"application_version="11.2.0"} 1"#), "{out}");
    }

    #[test]
    fn a_gone_provider_has_no_ready_or_info_series() {
        let m = Metrics::new();
        m.provider("unifi", "default", true, Some("11.1.61"));
        m.provider_gone("unifi", "default");
        let out = m.encode().unwrap();
        assert!(!out.contains("unifi_operator_provider_ready{"), "{out}");
        assert!(!out.contains("unifi_operator_provider_info{"), "{out}");
    }

    #[test]
    fn a_gone_resource_has_no_last_reconcile_series() {
        let m = Metrics::new();
        m.resource_reconciled(
            "Network",
            "unifi",
            "iot",
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        );
        assert!(m.encode().unwrap().contains(
            r#"unifi_operator_resource_last_reconcile_timestamp_seconds{kind="Network",namespace="unifi",name="iot"} 1700000000"#
        ));
        m.resource_gone("Network", "unifi", "iot");
        assert!(
            !m.encode()
                .unwrap()
                .contains("resource_last_reconcile_timestamp_seconds{")
        );
    }

    #[test]
    fn errors_actions_and_stream_errors_are_counted() {
        let m = Metrics::new();
        m.reconcile_error(
            "FirewallZone",
            &crate::reconcile::Error::Provider("down".into()),
        );
        m.external_action("Network", ExternalAction::Update);
        m.stream_error("Network");
        let out = m.encode().unwrap();
        assert!(
            out.contains(
                r#"unifi_operator_reconcile_errors_total{kind="FirewallZone",reason="provider"} 1"#
            ),
            "{out}"
        );
        assert!(
            out.contains(
                r#"unifi_operator_external_actions_total{kind="Network",action="update"} 1"#
            ),
            "{out}"
        );
        assert!(
            out.contains(r#"unifi_operator_controller_stream_errors_total{kind="Network"} 1"#),
            "{out}"
        );
    }

    #[test]
    fn http_client_families_carry_the_sub_prefix_and_provider_module() {
        let m = Metrics::new();
        m.module_for("unifi", "default")
            .inc_retry(MethodLabel::Get, RouteLabel("getInfo"));
        let out = m.encode().unwrap();
        assert!(
            out.contains(
                r#"unifi_operator_http_client_retries_total{module="unifi/default",method="GET",path="getInfo"} 1"#
            ),
            "{out}"
        );
    }
}
