//! The generic reconciler: one implementation of the Crossplane managed-resource lifecycle,
//! parameterised by [`External`] for the per-kind API calls.
//!
//! Each reconcile: resolve the provider, build the desired object from `spec.forProvider`
//! (resolving references), find the console object by external name, then create, update,
//! or only report, as `spec.managementPolicies` allows. The outcome lands in `status`.

use std::{collections::HashMap, fmt::Debug, future::Future, sync::Arc, time::Duration};

use expunge::{Expunge, Expunged};
use futures::StreamExt;
use kube::{
    Api, CustomResourceExt, Resource, ResourceExt,
    api::{Patch, PatchParams},
    core::NamespaceResourceScope,
    runtime::{
        Controller,
        controller::Action,
        finalizer::{Event, finalizer},
        watcher,
    },
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    FINALIZER, MANAGER, annotations,
    crd::{
        Condition, ConditionType, DeletionPolicy, ManagementPolicies, ManagementPolicy,
        ProviderConfigRef, Reason, merge_conditions,
    },
    kinds::KubeResolver,
    provider::Providers,
    refs::{RefKind, diff, resolve_refs},
    secrets::{KubeSecretResolver, Sensitive, resolve_secret_refs},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes: {0}")]
    Kube(#[from] kube::Error),
    #[error("console: {0}")]
    Api(#[from] unifi_api::Error),
    #[error("provider: {0}")]
    Provider(String),
    #[error("invalid spec: {0}")]
    Invalid(String),
    #[error("{kind} {name:?} not found or has no external name yet")]
    UnresolvedRef { kind: RefKind, name: String },
    #[error("Secret {name:?} not found or has no key {key:?}")]
    UnresolvedSecret { name: String, key: String },
    #[error("serialization: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("finalizer: {0}")]
    Finalizer(String),
}

/// An API client bound to one site.
#[derive(Clone)]
pub struct ExternalContext {
    pub client: unifi_api::Client,
    pub site: Uuid,
    pub site_name: String,
}

/// Shared by every controller.
pub struct Context {
    pub kube: kube::Client,
    pub providers: Providers,
    pub default_poll: Duration,
    /// Consecutive failures per object, for [`error_policy`]'s backoff. Never held across an
    /// await, hence a plain mutex.
    failures: Mutex<HashMap<String, u32>>,
}

impl Context {
    pub fn new(kube: kube::Client, default_poll: Duration) -> Self {
        Self {
            kube,
            providers: Providers::default(),
            default_poll,
            failures: Mutex::new(HashMap::new()),
        }
    }
}

/// The fields every managed custom resource has; implemented by the `managed_kind!` macro.
pub trait ManagedResource:
    Resource<DynamicType = (), Scope = NamespaceResourceScope>
    + CustomResourceExt
    + Clone
    + DeserializeOwned
    + Serialize
    + Debug
    + Send
    + Sync
    + 'static
{
    /// The `spec.forProvider` type (a `Spec*` type from `unifi-api`, or a hand-written one).
    type Params: Serialize + DeserializeOwned + Clone + Send + Sync;

    fn params(&self) -> &Self::Params;
    fn provider_config_ref(&self) -> &ProviderConfigRef;
    fn management_policies(&self) -> &ManagementPolicies;
    fn deletion_policy(&self) -> DeletionPolicy;
    fn status_external_name(&self) -> Option<&str>;
    fn conditions(&self) -> &[Condition];

    /// The console id: the Crossplane annotation first, then what status recorded.
    fn external_name(&self) -> Option<String> {
        self.annotations()
            .get(annotations::EXTERNAL_NAME)
            .cloned()
            .or_else(|| self.status_external_name().map(str::to_owned))
    }
}

/// The per-kind API calls. Everything takes and returns JSON so the reconciler can compare
/// desired and observed state uniformly; implementations convert through the API types.
pub trait External: ManagedResource {
    /// The API's create/update body type; `forProvider` (with references resolved) must
    /// deserialize into it, which is how the spec is validated before any call is made.
    type Body: Serialize + DeserializeOwned + Send;

    /// False for kinds that only ever exist on the console (orderings); the operator then
    /// never creates or deletes, and derives the external name from the desired body.
    const SUPPORTS_CREATE: bool = true;

    fn external_name_from_body(_body: &Value) -> Option<String> {
        None
    }

    fn external_name_of(observed: &Value) -> Option<String> {
        observed
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    fn observe(
        cx: &ExternalContext,
        external: &str,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;

    fn create(
        cx: &ExternalContext,
        body: Value,
    ) -> impl Future<Output = Result<Value, Error>> + Send;

    fn update(
        cx: &ExternalContext,
        external: &str,
        body: Value,
    ) -> impl Future<Output = Result<Value, Error>> + Send;

    fn delete(
        cx: &ExternalContext,
        external: &str,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Locate an existing console object matching the desired one (by name) when no external
    /// name is known, so `Observe`-only resources can adopt without an annotation.
    fn find(
        _cx: &ExternalContext,
        _body: &Value,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send {
        async { Ok(None) }
    }
}

/// Parse a console id.
pub fn uuid(external: &str) -> Result<Uuid, Error> {
    external
        .parse()
        .map_err(|_| Error::Invalid(format!("external name {external:?} is not a UUID")))
}

/// Entry point for every managed kind's controller.
pub async fn reconcile<K: External>(obj: Arc<K>, ctx: Arc<Context>) -> Result<Action, Error> {
    let namespace = obj.namespace().unwrap_or_default();
    let api: Api<K> = Api::namespaced(ctx.kube.clone(), &namespace);
    let paused = obj
        .annotations()
        .get(annotations::PAUSED)
        .is_some_and(|v| v == "true")
        || obj.management_policies().is_paused();
    if paused {
        let conditions = vec![Condition::new(
            ConditionType::Synced,
            false,
            Reason::ReconcilePaused,
            "reconciliation paused",
        )];
        write_managed_status(&api, &obj, None, obj.external_name(), conditions).await?;
        return Ok(Action::await_change());
    }

    let result = finalizer(&api, FINALIZER, obj.clone(), |event| {
        let ctx = ctx.clone();
        let api = api.clone();
        async move {
            match event {
                Event::Apply(obj) => match apply::<K>(&api, &obj, &ctx).await {
                    Ok(action) => Ok(action),
                    Err(e) => {
                        let conditions = vec![Condition::new(
                            ConditionType::Synced,
                            false,
                            Reason::ReconcileError,
                            e.to_string(),
                        )];
                        if let Err(w) =
                            write_managed_status(&api, &obj, None, obj.external_name(), conditions)
                                .await
                        {
                            warn!(error = %w, "could not record reconcile error");
                        }
                        Err(e)
                    }
                },
                Event::Cleanup(obj) => cleanup::<K>(&obj, &ctx).await,
            }
        }
    })
    .await;

    let key = format!("{}/{namespace}/{}", K::kind(&()), obj.name_any());
    match result {
        Ok(action) => {
            ctx.failures.lock().remove(&key);
            Ok(action)
        }
        Err(kube::runtime::finalizer::Error::ApplyFailed(e))
        | Err(kube::runtime::finalizer::Error::CleanupFailed(e)) => Err(e),
        Err(other) => Err(Error::Finalizer(other.to_string())),
    }
}

async fn apply<K: External>(api: &Api<K>, obj: &K, ctx: &Context) -> Result<Action, Error> {
    let namespace = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    let policies = obj.management_policies();
    let cx = ctx
        .providers
        .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
        .await?;

    // Desired state: forProvider with references and secrets resolved, validated through the
    // API type. Guarded from the moment it holds secrets.
    let mut raw = serde_json::to_value(obj.params())?;
    resolve_refs(&mut raw, &KubeResolver::new(ctx.kube.clone(), &namespace)).await?;
    resolve_secret_refs(
        &mut raw,
        &KubeSecretResolver::new(ctx.kube.clone(), &namespace),
    )
    .await?;
    let raw = Sensitive::new(raw);
    let body = K::Body::deserialize(&*raw).map_err(|e| {
        Error::Invalid(format!("forProvider does not form a valid API object: {e}"))
    })?;
    let desired = Sensitive::new(serde_json::to_value(&body)?);
    // The generated type cannot zeroize; at least it does not outlive this statement.
    drop(body);

    let mut external = obj
        .external_name()
        .or_else(|| K::external_name_from_body(&desired));
    let mut observed = match &external {
        Some(id) => K::observe(&cx, id).await?,
        None => None,
    };
    if observed.is_none()
        && external.is_none()
        && K::SUPPORTS_CREATE
        && let Some(found) = K::find(&cx, &desired).await?
    {
        external = K::external_name_of(&found);
        if let Some(id) = &external {
            info!(kind = K::kind(&()).as_ref(), name, external = %id, "adopted by name");
            observed = K::observe(&cx, id).await?;
        }
    }

    let mut conditions = Vec::new();
    match plan(
        observed.as_ref(),
        &desired,
        external.as_deref(),
        policies,
        K::SUPPORTS_CREATE,
    )? {
        Step::Create => {
            let created = K::create(&cx, desired.to_value()).await?;
            let id = K::external_name_of(&created).ok_or_else(|| {
                Error::Invalid("console returned a created object without an id".into())
            })?;
            info!(kind = K::kind(&()).as_ref(), name, external = %id, "created");
            set_external_name(api, &name, &id).await?;
            external = Some(id);
            conditions.push(ready());
            conditions.push(in_sync());
            observed = Some(created);
        }
        Step::Missing { why } => {
            conditions.push(Condition::new(
                ConditionType::Ready,
                false,
                Reason::Unavailable,
                why,
            ));
        }
        Step::InSync => {
            conditions.push(ready());
            conditions.push(in_sync());
        }
        Step::Update { id, drift } => {
            let updated = K::update(&cx, &id, desired.to_value()).await?;
            info!(kind = K::kind(&()).as_ref(), name, external = %id, fields = ?drift, "updated");
            let remaining = diff(&desired, &updated);
            conditions.push(ready());
            conditions.push(if remaining.is_empty() {
                in_sync()
            } else {
                Condition::new(
                    ConditionType::UpToDate,
                    false,
                    Reason::Drift,
                    format!("differs after update at {}", summarize(&remaining)),
                )
            });
            observed = Some(updated);
        }
        Step::Drift { drift } => {
            conditions.push(ready());
            conditions.push(Condition::new(
                ConditionType::UpToDate,
                false,
                Reason::UpdateNotAllowed,
                format!("console differs at {}", summarize(&drift)),
            ));
        }
    }
    conditions.push(Condition::new(
        ConditionType::Synced,
        true,
        Reason::ReconcileSuccess,
        "",
    ));

    let at_provider = observed.map(|v| Expunged::from(ConsoleObject(v)));
    write_managed_status(api, obj, at_provider, external, conditions).await?;
    Ok(Action::requeue(poll_interval(obj, ctx)))
}

async fn cleanup<K: External>(obj: &K, ctx: &Context) -> Result<Action, Error> {
    let name = obj.name_any();
    let wants_delete = K::SUPPORTS_CREATE
        && obj.deletion_policy() == DeletionPolicy::Delete
        && obj.management_policies().allows(ManagementPolicy::Delete);
    if let (true, Some(id)) = (wants_delete, obj.external_name()) {
        let namespace = obj.namespace().unwrap_or_default();
        let cx = ctx
            .providers
            .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
            .await?;
        K::delete(&cx, &id).await?;
        info!(kind = K::kind(&()).as_ref(), name, external = %id, "deleted from console");
    } else {
        debug!(
            kind = K::kind(&()).as_ref(),
            name, "orphaning console object"
        );
    }
    Ok(Action::await_change())
}

fn ready() -> Condition {
    Condition::new(ConditionType::Ready, true, Reason::Available, "")
}

fn in_sync() -> Condition {
    Condition::new(ConditionType::UpToDate, true, Reason::InSync, "")
}

/// What to do about the console object, from what was observed and what the management
/// policies allow. Pure, so the lifecycle rules are testable without a cluster.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// No console object, and the operator may create one.
    Create,
    /// No console object, and the operator may not create one.
    Missing { why: String },
    /// The console object matches `forProvider`.
    InSync,
    /// The console object differs, and the operator may update it.
    Update { id: String, drift: Vec<String> },
    /// The console object differs, and the operator may only report it.
    Drift { drift: Vec<String> },
}

fn plan(
    observed: Option<&Value>,
    desired: &Value,
    external: Option<&str>,
    policies: &ManagementPolicies,
    supports_create: bool,
) -> Result<Step, Error> {
    let Some(current) = observed else {
        if supports_create && policies.allows(ManagementPolicy::Create) {
            return Ok(Step::Create);
        }
        let why = match external {
            Some(id) => format!("console has no object {id}"),
            None => "no matching console object; set the external-name annotation or allow Create"
                .into(),
        };
        return Ok(Step::Missing { why });
    };
    let drift = diff(desired, current);
    if drift.is_empty() {
        Ok(Step::InSync)
    } else if policies.allows(ManagementPolicy::Update) {
        let id = external.ok_or_else(|| Error::Invalid("update without external name".into()))?;
        Ok(Step::Update {
            id: id.to_string(),
            drift,
        })
    } else {
        Ok(Step::Drift { drift })
    }
}

/// Exponential backoff per object: 5 s, 10 s, 20 s, … capped at 10 min.
pub fn error_policy<K: External>(obj: Arc<K>, err: &Error, ctx: Arc<Context>) -> Action {
    let key = format!(
        "{}/{}/{}",
        K::kind(&()),
        obj.namespace().unwrap_or_default(),
        obj.name_any()
    );
    let attempts = {
        let mut failures = ctx.failures.lock();
        let n = failures.entry(key).or_insert(0);
        *n = n.saturating_add(1);
        *n
    };
    let delay = backoff(attempts);
    warn!(kind = K::kind(&()).as_ref(), name = obj.name_any(), attempts, error = %err, retry_in_s = delay.as_secs(), "reconcile failed");
    Action::requeue(delay)
}

/// Delay before retry number `attempt` (counted from 1).
fn backoff(attempt: u32) -> Duration {
    let doublings = attempt.saturating_sub(1).min(7);
    Duration::from_secs(5u64.saturating_mul(1u64 << doublings).min(600))
}

/// The `crossplane.io/poll-interval` annotation when it parses, otherwise the operator's default.
fn poll_interval<K: ManagedResource>(obj: &K, ctx: &Context) -> Duration {
    obj.annotations()
        .get(annotations::POLL_INTERVAL)
        .and_then(|s| humantime::parse_duration(s).ok())
        .unwrap_or(ctx.default_poll)
}

fn summarize(paths: &[String]) -> String {
    const MAX: usize = 8;
    let shown: Vec<&str> = paths.iter().take(MAX).map(String::as_str).collect();
    if paths.len() > MAX {
        format!("{} (+{} more)", shown.join(", "), paths.len() - MAX)
    } else {
        shown.join(", ")
    }
}

async fn set_external_name<K: ManagedResource>(
    api: &Api<K>,
    name: &str,
    id: &str,
) -> Result<(), Error> {
    api.patch(
        name,
        &PatchParams::default(),
        &Patch::Merge(json!({ "metadata": { "annotations": { annotations::EXTERNAL_NAME: id } } })),
    )
    .await?;
    Ok(())
}

/// A console object as the API returned it. Expunging it redacts the secret fields, so only an
/// [`Expunged`] one can reach `status.atProvider`.
pub struct ConsoleObject(pub Value);

impl Expunge for ConsoleObject {
    fn expunge(mut self) -> Self {
        unifi_api::redact::redact(&mut self.0);
        self
    }
}

async fn write_managed_status<K: ManagedResource>(
    api: &Api<K>,
    obj: &K,
    at_provider: Option<Expunged<ConsoleObject>>,
    external_name: Option<String>,
    conditions: Vec<Condition>,
) -> Result<(), Error> {
    let conditions = merge_conditions(obj.conditions(), conditions, obj.meta().generation);
    let status = json!({
        "atProvider": at_provider.as_deref().map(|o| &o.0),
        "externalName": external_name,
        "observedGeneration": obj.meta().generation,
        "conditions": conditions,
    });
    write_status(api, &obj.name_any(), status).await
}

/// Merge-patch the status subresource.
pub async fn write_status<K>(api: &Api<K>, name: &str, status: Value) -> Result<(), Error>
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug,
{
    api.patch_status(
        name,
        &PatchParams::apply(MANAGER),
        &Patch::Merge(json!({ "status": status })),
    )
    .await?;
    Ok(())
}

/// Run the controller for one kind until shutdown.
pub async fn run_controller<K: External>(ctx: Arc<Context>)
where
    K::DynamicType: Default + Debug + Clone + Eq + std::hash::Hash + Unpin,
{
    let api: Api<K> = Api::all(ctx.kube.clone());
    info!(kind = K::kind(&()).as_ref(), "watching");
    Controller::new(api, watcher::Config::default())
        .shutdown_on_signal()
        .run(reconcile::<K>, error_policy::<K>, ctx)
        .for_each(|outcome| async move {
            match outcome {
                Ok((obj, action)) => debug!(object = %obj, ?action, "reconciled"),
                Err(e) => warn!(error = %e, "controller error"),
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn policies(list: &[ManagementPolicy]) -> ManagementPolicies {
        ManagementPolicies(list.to_vec())
    }

    #[test]
    fn missing_object_is_created_only_when_allowed() {
        let desired = json!({"name": "iot"});
        let all = ManagementPolicies::default();
        assert_eq!(
            plan(None, &desired, None, &all, true).unwrap(),
            Step::Create
        );
        assert_eq!(
            plan(None, &desired, None, &all, false).unwrap(),
            Step::Missing {
                why: "no matching console object; set the external-name annotation or allow Create"
                    .into()
            },
            "orderings are never created"
        );
        let observe = policies(&[ManagementPolicy::Observe]);
        assert_eq!(
            plan(None, &desired, Some("x"), &observe, true).unwrap(),
            Step::Missing {
                why: "console has no object x".into()
            }
        );
    }

    #[test]
    fn drift_is_fixed_only_when_update_is_allowed() {
        let desired = json!({"name": "iot", "networkIds": ["a", "b"]});
        let current = json!({"id": "z", "name": "iot", "networkIds": ["a"]});
        assert_eq!(
            plan(
                Some(&current),
                &desired,
                Some("z"),
                &ManagementPolicies::default(),
                true
            )
            .unwrap(),
            Step::Update {
                id: "z".into(),
                drift: vec!["networkIds[len 2 != 1]".into()]
            }
        );
        assert_eq!(
            plan(
                Some(&current),
                &desired,
                Some("z"),
                &policies(&[ManagementPolicy::Observe]),
                true
            )
            .unwrap(),
            Step::Drift {
                drift: vec!["networkIds[len 2 != 1]".into()]
            }
        );
        let same = json!({"id": "z", "name": "iot", "networkIds": ["a", "b"]});
        assert_eq!(
            plan(
                Some(&same),
                &desired,
                Some("z"),
                &ManagementPolicies::default(),
                true
            )
            .unwrap(),
            Step::InSync
        );
    }

    #[test]
    fn update_without_external_name_is_an_error() {
        let desired = json!({"name": "iot"});
        let current = json!({"name": "other"});
        let err = plan(
            Some(&current),
            &desired,
            None,
            &ManagementPolicies::default(),
            true,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
    }

    #[test]
    fn console_objects_are_redacted_when_expunged() {
        let o = Expunged::from(ConsoleObject(json!({"name": "x", "passphrase": "hunter2"})));
        assert_eq!(
            o.0,
            json!({"name": "x", "passphrase": unifi_api::redact::REDACTED})
        );
    }

    #[test]
    fn backoff_doubles_from_five_seconds_and_caps() {
        let secs: Vec<u64> = (1..=10).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [5, 10, 20, 40, 80, 160, 320, 600, 600, 600]);
        assert_eq!(backoff(u32::MAX).as_secs(), 600);
    }
}
