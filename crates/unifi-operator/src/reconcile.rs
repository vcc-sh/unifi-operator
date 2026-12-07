//! The generic reconciler: one implementation of the Crossplane managed-resource lifecycle,
//! parameterised by [`External`] for the per-kind API calls.
//!
//! Each reconcile: resolve the provider, build the desired object from `spec.forProvider`
//! (resolving references), find the console object by external name, then create, update,
//! or only report, as `spec.managementPolicies` allows. The outcome lands in `status`.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fmt::Debug,
    future::Future,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use chrono::{DateTime, SecondsFormat, Utc};
use expunge::{Expunge, Expunged};
use futures::StreamExt;
use kube::{
    Api, CustomResourceExt, Resource, ResourceExt,
    api::{Patch, PatchParams},
    core::{DynamicObject, NamespaceResourceScope},
    runtime::{
        Controller, controller,
        controller::Action,
        finalizer::{self, Event, finalizer},
        reflector::{ObjectRef, Store},
        watcher,
    },
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    FINALIZER, MANAGER, annotations,
    crd::{
        Condition, ConditionType, DeletionPolicy, ManagementPolicies, ManagementPolicy,
        ProviderConfig, ProviderConfigRef, Reason, merge_conditions,
    },
    kinds::{AclRule, FirewallPolicy, FirewallZone, KubeResolver, Network, TrafficMatchingList},
    metrics::{ExternalAction, Metrics, ReconcileOutcome},
    provider::Providers,
    refs::{RefKind, diff, kind_for, references, resolve_refs},
    secrets::{KubeSecretResolver, Sensitive, resolve_secret_refs},
};

/// The `IntoStaticStr` form (snake_case variant name) is the `reason` label of
/// `unifi_operator_reconcile_errors_total`: a public contract, so variants are renamed with care.
#[derive(Debug, thiserror::Error, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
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

/// What a console delete found: an object to remove, or none (someone else removed it first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deletion {
    Deleted,
    AlreadyGone,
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
    pub metrics: Arc<Metrics>,
    /// Consecutive failures per object, for [`error_policy`]'s backoff. Never held across an
    /// await, hence a plain mutex.
    failures: Mutex<HashMap<String, u32>>,
}

impl Context {
    pub fn new(kube: kube::Client, default_poll: Duration) -> Self {
        let metrics = Metrics::new();
        Self {
            kube,
            providers: Providers::new(metrics.clone()),
            default_poll,
            metrics,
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
    ) -> impl Future<Output = Result<Deletion, Error>> + Send;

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
#[tracing::instrument(skip_all, fields(
    kind = %K::kind(&()),
    resource = %obj.name_any(),
    namespace = %obj.namespace().unwrap_or_default(),
))]
pub async fn reconcile<K: External>(obj: Arc<K>, ctx: Arc<Context>) -> Result<Action, Error> {
    let started = Instant::now();
    let result = reconcile_inner::<K>(obj.clone(), ctx.clone()).await;
    let kind = K::kind(&());
    let namespace = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    let outcome = match &result {
        Ok(Reconciled::Paused(_)) => ReconcileOutcome::Paused,
        Ok(Reconciled::Done(_)) => {
            ctx.metrics
                .resource_reconciled(kind.clone(), &namespace, &name, SystemTime::now());
            ReconcileOutcome::Ok
        }
        Ok(Reconciled::Gone(_)) => {
            ctx.metrics.resource_gone(kind.clone(), &namespace, &name);
            ReconcileOutcome::Ok
        }
        Err(_) => ReconcileOutcome::Error,
    };
    ctx.metrics.reconciled(kind, outcome, started.elapsed());
    result.map(Reconciled::into_action)
}

/// How a reconcile ended, for the metrics the wrapper records.
#[derive(Debug)]
enum Reconciled {
    /// The resource is paused; nothing was checked.
    Paused(Action),
    /// Applied: the resource exists and was brought in line (or found in line).
    Done(Action),
    /// The resource is leaving the cluster: cleanup ran, or it vanished under the finalizer.
    Gone(Action),
}

impl Reconciled {
    fn into_action(self) -> Action {
        match self {
            Self::Paused(a) | Self::Done(a) | Self::Gone(a) => a,
        }
    }
}

async fn reconcile_inner<K: External>(obj: Arc<K>, ctx: Arc<Context>) -> Result<Reconciled, Error> {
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
        return Ok(Reconciled::Paused(Action::await_change()));
    }

    let deleting = obj.meta().deletion_timestamp.is_some();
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
    let outcome = finalizer_outcome(result, deleting);
    if outcome.is_ok() {
        ctx.failures.lock().remove(&key);
    }
    outcome
}

/// The finalizer wrapper's result as ours. A 404 while adding or removing the finalizer means
/// the object was deleted under us (two reconciles race on a delete, and a rename is a delete
/// plus a create); its deletion was the point, so that is not a failure, and the object is
/// gone either way.
fn finalizer_outcome(
    result: Result<Action, finalizer::Error<Error>>,
    deleting: bool,
) -> Result<Reconciled, Error> {
    match result {
        Ok(action) if deleting => Ok(Reconciled::Gone(action)),
        Ok(action) => Ok(Reconciled::Done(action)),
        Err(finalizer::Error::ApplyFailed(e) | finalizer::Error::CleanupFailed(e)) => Err(e),
        Err(
            finalizer::Error::AddFinalizer(kube::Error::Api(r))
            | finalizer::Error::RemoveFinalizer(kube::Error::Api(r)),
        ) if r.is_not_found() => {
            debug!("object gone before its finalizer was updated");
            Ok(Reconciled::Gone(Action::await_change()))
        }
        Err(other) => Err(Error::Finalizer(other.to_string())),
    }
}

async fn apply<K: External>(api: &Api<K>, obj: &K, ctx: &Context) -> Result<Action, Error> {
    let namespace = obj.namespace().unwrap_or_default();
    let name = obj.name_any();
    let policies = obj.management_policies();

    // A create whose result was never recorded: the console may hold the object under an id
    // this resource does not know. Creating again would duplicate it and adopting by name could
    // pick the wrong one, so nothing happens until a human resolves it. An external name set by
    // hand is that resolution.
    if obj.annotations().get(annotations::EXTERNAL_NAME).is_none()
        && let Some(since) = create_incomplete(obj.annotations())
    {
        let message = format!(
            "a create started at {} never recorded its result; set the {} annotation to the \
             console id of the object (look it up by name), or delete and recreate this resource",
            since.to_rfc3339_opts(SecondsFormat::Secs, true),
            annotations::EXTERNAL_NAME,
        );
        warn!("create incomplete");
        let incomplete = Condition::new(
            ConditionType::Ready,
            false,
            Reason::CreateIncomplete,
            message,
        );
        write_managed_status(api, obj, None, obj.external_name(), vec![incomplete]).await?;
        return Ok(Action::requeue(poll_interval(obj, ctx)));
    }

    let cx = ctx
        .providers
        .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
        .await?;

    // Desired state: forProvider with references and secrets resolved, validated through the
    // API type. Guarded from the moment it holds secrets.
    let mut raw = serde_json::to_value(obj.params())?;
    let resolved = async {
        resolve_refs(&mut raw, &KubeResolver::new(ctx.kube.clone(), &namespace)).await?;
        resolve_secret_refs(
            &mut raw,
            &KubeSecretResolver::new(ctx.kube.clone(), &namespace),
        )
        .await
    }
    .await;
    if let Err(e) = resolved {
        let Some(waiting) = waiting_on(&e) else {
            return Err(e);
        };
        info!(on = %e, "waiting");
        write_managed_status(api, obj, None, obj.external_name(), vec![waiting]).await?;
        return Ok(Action::requeue(WAIT_FOR_REFERENCE));
    }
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
            info!(external = %id, "adopted by name");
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
            // Bracketed by timestamps so a create whose outcome is lost (the process dies
            // between the POST and recording the id) is detected on the next reconcile
            // instead of being repeated.
            annotate(api, &name, [(annotations::EXTERNAL_CREATE_PENDING, now())]).await?;
            let created = match K::create(&cx, desired.to_value()).await {
                Ok(created) => created,
                Err(e) => {
                    if let Err(record) =
                        annotate(api, &name, [(annotations::EXTERNAL_CREATE_FAILED, now())]).await
                    {
                        warn!(error = %record, "failed create not recorded");
                    }
                    return Err(e);
                }
            };
            // No id in the response leaves `pending` newest, which is the honest state.
            let id = K::external_name_of(&created).ok_or_else(|| {
                Error::Invalid("console returned a created object without an id".into())
            })?;
            info!(external = %id, "created");
            ctx.metrics
                .external_action(K::kind(&()), ExternalAction::Create);
            annotate(
                api,
                &name,
                [
                    (annotations::EXTERNAL_NAME, id.clone()),
                    (annotations::EXTERNAL_CREATE_SUCCEEDED, now()),
                ],
            )
            .await?;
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
            info!(external = %id, fields = ?drift, "updated");
            ctx.metrics
                .external_action(K::kind(&()), ExternalAction::Update);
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
    let wants_delete = K::SUPPORTS_CREATE
        && obj.deletion_policy() == DeletionPolicy::Delete
        && obj.management_policies().allows(ManagementPolicy::Delete);
    if let (true, Some(id)) = (wants_delete, obj.external_name()) {
        let namespace = obj.namespace().unwrap_or_default();
        let cx = ctx
            .providers
            .context(&ctx.kube, &namespace, &obj.provider_config_ref().name)
            .await?;
        match K::delete(&cx, &id).await? {
            Deletion::Deleted => {
                info!(external = %id, "deleted from console");
                ctx.metrics
                    .external_action(K::kind(&()), ExternalAction::Delete);
            }
            Deletion::AlreadyGone => debug!(external = %id, "already gone from console"),
        }
    } else {
        debug!("orphaning console object");
    }
    Ok(Action::await_change())
}

/// How soon a resource waiting on a reference is checked again. Short, because the watches on
/// referenced kinds usually wake it earlier; this is the fallback.
const WAIT_FOR_REFERENCE: Duration = Duration::from_secs(30);

/// The condition to report when `err` means "not yet" rather than "failed": a referenced
/// resource has no external name, or a referenced Secret does not exist.
fn waiting_on(err: &Error) -> Option<Condition> {
    match err {
        Error::UnresolvedRef { .. } | Error::UnresolvedSecret { .. } => Some(Condition::new(
            ConditionType::Ready,
            false,
            Reason::ReferenceNotReady,
            err.to_string(),
        )),
        Error::Kube(_)
        | Error::Api(_)
        | Error::Provider(_)
        | Error::Invalid(_)
        | Error::Serde(_)
        | Error::Finalizer(_) => None,
    }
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
    let delay = retry_delay(err, attempts);
    ctx.metrics.reconcile_error(K::kind(&()), err);
    warn!(kind = K::kind(&()).as_ref(), name = obj.name_any(), attempts, error = %err, retry_in_s = delay.as_secs(), "reconcile failed");
    Action::requeue(delay)
}

/// Longest wait between attempts, whether backed off or asked for by the console.
const MAX_RETRY: Duration = Duration::from_secs(600);

/// Delay before the next attempt. When the console answered 429 with a `Retry-After`, that is
/// the wait (at least a second, at most [`MAX_RETRY`]); otherwise exponential backoff.
fn retry_delay(err: &Error, attempts: u32) -> Duration {
    match err {
        Error::Api(e) if e.is_rate_limited() => e
            .retry_after()
            .map(|asked| asked.clamp(Duration::from_secs(1), MAX_RETRY))
            .unwrap_or_else(|| backoff(attempts)),
        _ => backoff(attempts),
    }
}

/// Delay before retry number `attempt` (counted from 1).
fn backoff(attempt: u32) -> Duration {
    let doublings = attempt.saturating_sub(1).min(7);
    Duration::from_secs(5u64.saturating_mul(1u64 << doublings)).min(MAX_RETRY)
}

/// The `poll-interval` annotation when it parses, otherwise the operator's default.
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

/// When a create started and neither succeeded nor failed was recorded afterwards.
pub(crate) fn create_incomplete(annotations: &BTreeMap<String, String>) -> Option<DateTime<Utc>> {
    let at = |key: &str| {
        annotations
            .get(key)
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    let pending = at(annotations::EXTERNAL_CREATE_PENDING)?;
    let settled = [
        at(annotations::EXTERNAL_CREATE_SUCCEEDED),
        at(annotations::EXTERNAL_CREATE_FAILED),
    ]
    .into_iter()
    .flatten()
    .max();
    settled.is_none_or(|t| pending > t).then_some(pending)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

async fn annotate<K: ManagedResource>(
    api: &Api<K>,
    name: &str,
    annotations: impl IntoIterator<Item = (&'static str, String)>,
) -> Result<(), Error> {
    let annotations: BTreeMap<&str, String> = annotations.into_iter().collect();
    api.patch(
        name,
        &PatchParams::default(),
        &Patch::Merge(json!({ "metadata": { "annotations": annotations } })),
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
/// Kinds that `K`'s `forProvider` can reference, read from its CRD schema (`…Ref`/`…Refs`
/// property names), so the watches below stay in step with the generated types.
pub fn referenced_kinds<K: ManagedResource>() -> Vec<RefKind> {
    fn walk(node: &Value, out: &mut Vec<RefKind>) {
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(props)) = map.get("properties") {
                    for (key, prop) in props {
                        if (key.ends_with("Ref") || key.ends_with("Refs"))
                            && !key.ends_with("SecretRef")
                            && let Some(kind) = kind_for(key)
                            && !out.contains(&kind)
                        {
                            out.push(kind);
                        }
                        walk(prop, out);
                    }
                }
                map.iter()
                    .filter(|(k, _)| *k != "properties")
                    .for_each(|(_, v)| walk(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Ok(crd) = serde_json::to_value(K::crd()) {
        walk(&crd, &mut out);
    }
    out
}

/// Log one item of a controller's output stream and record what the metrics need from it.
///
/// `ObjectNotFound` is a requeue that outlived its object (a resource deleted inside its poll
/// interval, or whose finalizer was removed by hand): not an error, but the last chance to drop
/// the object's series, which `gone` does. Anything else that is not a reconcile failure is a
/// stream error.
pub(crate) fn observe_stream_item<K, E>(
    metrics: &Metrics,
    kind: impl Into<Cow<'static, str>>,
    item: &Result<(ObjectRef<K>, Action), controller::Error<Error, E>>,
    gone: impl FnOnce(&ObjectRef<DynamicObject>),
) where
    K: Resource,
    K::DynamicType: Debug,
    E: std::error::Error,
{
    match item {
        Ok((obj, action)) => debug!(object = %obj, ?action, "reconciled"),
        // Already logged by the error policy with the retry delay.
        Err(e @ controller::Error::ReconcilerFailed(..)) => debug!(error = %e, "reconcile failed"),
        Err(controller::Error::ObjectNotFound(obj)) => {
            debug!(object = %obj, "object gone before its requeue");
            gone(obj);
        }
        Err(e) => {
            metrics.stream_error(kind);
            warn!(error = %e, "controller error")
        }
    }
}

/// Resources in `store` that reference `(kind, name)` in `namespace`.
fn dependents<K: ManagedResource>(
    store: &Store<K>,
    kind: RefKind,
    namespace: Option<&str>,
    name: &str,
) -> Vec<ObjectRef<K>> {
    store
        .state()
        .into_iter()
        .filter(|obj| obj.namespace().as_deref() == namespace)
        .filter(|obj| {
            serde_json::to_value(obj.params()).is_ok_and(|params| {
                references(&params)
                    .iter()
                    .any(|(k, n)| *k == kind && n == name)
            })
        })
        .map(|obj| ObjectRef::from_obj(&*obj))
        .collect()
}

/// Re-reconcile the `K`s that reference an `R` whenever that `R` changes (it may just have
/// gained its external name).
fn watch_referenced<K: External, R: ManagedResource>(
    controller: Controller<K>,
    kube: &kube::Client,
    kind: RefKind,
) -> Controller<K>
where
    K::DynamicType: Default + Debug + Clone + Eq + std::hash::Hash + Unpin,
{
    let store = controller.store();
    controller.watches(
        Api::<R>::all(kube.clone()),
        watcher::Config::default(),
        move |referenced: R| {
            dependents(
                &store,
                kind,
                referenced.namespace().as_deref(),
                &referenced.name_any(),
            )
        },
    )
}

/// Run the controller for one kind until `shutdown` is cancelled (in-flight reconciles finish
/// first) or its watch stream ends.
pub async fn run_controller<K: External>(ctx: Arc<Context>, shutdown: CancellationToken)
where
    K::DynamicType: Default + Debug + Clone + Eq + std::hash::Hash + Unpin,
{
    let api: Api<K> = Api::all(ctx.kube.clone());
    let referenced = referenced_kinds::<K>();
    info!(kind = K::kind(&()).as_ref(), ?referenced, "watching");
    let mut controller = Controller::new(api, watcher::Config::default());
    ctx.metrics.register_store(controller.store());
    for kind in referenced {
        controller = match kind {
            RefKind::Network => watch_referenced::<K, Network>(controller, &ctx.kube, kind),
            RefKind::FirewallZone => {
                watch_referenced::<K, FirewallZone>(controller, &ctx.kube, kind)
            }
            RefKind::FirewallPolicy => {
                watch_referenced::<K, FirewallPolicy>(controller, &ctx.kube, kind)
            }
            RefKind::TrafficMatchingList => {
                watch_referenced::<K, TrafficMatchingList>(controller, &ctx.kube, kind)
            }
            RefKind::AclRule => watch_referenced::<K, AclRule>(controller, &ctx.kube, kind),
        };
    }
    // A changed ProviderConfig (new console, rotated key) re-reconciles what uses it.
    let store = controller.store();
    controller = controller.watches(
        Api::<ProviderConfig>::all(ctx.kube.clone()),
        watcher::Config::default(),
        move |config: ProviderConfig| {
            let name = config.name_any();
            store
                .state()
                .into_iter()
                .filter(|obj| obj.namespace() == config.namespace())
                .filter(|obj| obj.provider_config_ref().name == name)
                .map(|obj| ObjectRef::from_obj(&*obj))
                .collect::<Vec<_>>()
        },
    );
    let metrics = ctx.metrics.clone();
    controller
        .graceful_shutdown_on(shutdown.cancelled_owned())
        .run(reconcile::<K>, error_policy::<K>, ctx)
        .for_each(|outcome| {
            let metrics = metrics.clone();
            async move {
                observe_stream_item(&metrics, K::kind(&()), &outcome, |gone| {
                    metrics.resource_gone(
                        K::kind(&()),
                        gone.namespace.as_deref().unwrap_or_default(),
                        &gone.name,
                    )
                });
            }
        })
        .await;
}

#[cfg(test)]
mod tests {
    use std::io;

    use serde_json::json;

    use super::*;

    /// A `Context` on a client that never connects (nothing in these tests talks to a cluster).
    fn offline_context() -> Arc<Context> {
        let config = kube::Config::new("http://127.0.0.1:1".parse().expect("literal url"));
        let kube = kube::Client::try_from(config).expect("offline client");
        Arc::new(Context::new(kube, Duration::from_secs(300)))
    }

    #[tokio::test]
    async fn a_requeue_for_a_deleted_object_is_not_a_stream_error() {
        let ctx = offline_context();
        ctx.metrics
            .resource_reconciled("FirewallZone", "unifi", "iot", SystemTime::now());
        let gone: Result<(ObjectRef<FirewallZone>, Action), controller::Error<Error, io::Error>> =
            Err(controller::Error::ObjectNotFound(Box::new(
                ObjectRef::<FirewallZone>::new("iot")
                    .within("unifi")
                    .erase(),
            )));
        observe_stream_item(&ctx.metrics, "FirewallZone", &gone, |r| {
            ctx.metrics.resource_gone(
                "FirewallZone",
                r.namespace.as_deref().unwrap_or_default(),
                &r.name,
            )
        });
        let out = ctx.metrics.encode().unwrap();
        assert!(!out.contains("controller_stream_errors_total{"), "{out}");
        assert!(!out.contains(r#"name="iot""#), "{out}");

        let broken: Result<(ObjectRef<FirewallZone>, Action), controller::Error<Error, io::Error>> =
            Err(controller::Error::QueueError(io::Error::other(
                "watch broke",
            )));
        observe_stream_item(&ctx.metrics, "FirewallZone", &broken, |_| {
            panic!("a stream error names no object")
        });
        let out = ctx.metrics.encode().unwrap();
        assert!(
            out.contains(r#"unifi_operator_controller_stream_errors_total{kind="FirewallZone"} 1"#),
            "{out}"
        );
    }

    #[tokio::test]
    async fn error_policy_counts_one_error_per_call() {
        let ctx = offline_context();
        let zone: Arc<FirewallZone> = Arc::new(
            serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "FirewallZone",
                "metadata": {"name": "lab", "namespace": "unifi", "uid": "lab"},
                "spec": {"forProvider": {"name": "lab", "networkRefs": []}}
            }))
            .expect("valid zone"),
        );
        let err = Error::Provider("down".into());
        error_policy::<FirewallZone>(zone.clone(), &err, ctx.clone());
        let out = ctx.metrics.encode().unwrap();
        assert!(
            out.contains(
                r#"unifi_operator_reconcile_errors_total{kind="FirewallZone",reason="provider"} 1"#
            ),
            "{out}"
        );
        error_policy::<FirewallZone>(zone, &err, ctx.clone());
        let out = ctx.metrics.encode().unwrap();
        assert!(
            out.contains(
                r#"unifi_operator_reconcile_errors_total{kind="FirewallZone",reason="provider"} 2"#
            ),
            "{out}"
        );
    }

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
    fn finalizer_gone_is_not_a_failure() {
        let api = |reason, code| {
            kube::Error::Api(
                kube::core::Status::failure("", reason)
                    .with_code(code)
                    .boxed(),
            )
        };
        let gone = || api("NotFound", 404);
        assert!(matches!(
            finalizer_outcome(Err(finalizer::Error::RemoveFinalizer(gone())), false),
            Ok(Reconciled::Gone(_))
        ));
        assert!(matches!(
            finalizer_outcome(Err(finalizer::Error::AddFinalizer(gone())), false),
            Ok(Reconciled::Gone(_))
        ));
        assert!(matches!(
            finalizer_outcome(Ok(Action::await_change()), true),
            Ok(Reconciled::Gone(_))
        ));
        assert!(matches!(
            finalizer_outcome(Ok(Action::await_change()), false),
            Ok(Reconciled::Done(_))
        ));
        let conflict = api("Conflict", 409);
        let err =
            finalizer_outcome(Err(finalizer::Error::RemoveFinalizer(conflict)), false).unwrap_err();
        assert!(matches!(err, Error::Finalizer(_)), "{err}");
        let err = finalizer_outcome(
            Err(finalizer::Error::CleanupFailed(Error::Provider("x".into()))),
            false,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Provider(_)), "{err}");
    }

    #[test]
    fn rate_limit_waits_as_long_as_the_console_asked() {
        let limited = |retry_after| {
            Error::Api(unifi_api::Error::Unexpected {
                status: unifi_api::StatusCode::TOO_MANY_REQUESTS,
                body: String::new(),
                retry_after,
            })
        };
        assert_eq!(
            retry_delay(&limited(Some(Duration::from_secs(42))), 1),
            Duration::from_secs(42)
        );
        assert_eq!(
            retry_delay(&limited(Some(Duration::ZERO)), 1),
            Duration::from_secs(1)
        );
        assert_eq!(
            retry_delay(&limited(Some(Duration::from_secs(3600))), 1),
            MAX_RETRY
        );
        assert_eq!(retry_delay(&limited(None), 3), backoff(3));
        assert_eq!(retry_delay(&Error::Provider("down".into()), 3), backoff(3));
        assert_eq!(backoff(1), Duration::from_secs(5));
        assert_eq!(backoff(20), MAX_RETRY);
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

    #[test]
    fn unresolved_references_and_secrets_mean_waiting_not_failure() {
        let waiting = waiting_on(&Error::UnresolvedRef {
            kind: RefKind::Network,
            name: "lan".into(),
        })
        .expect("a missing reference is waited for");
        assert_eq!(waiting.type_, ConditionType::Ready);
        assert_eq!(waiting.reason, Reason::ReferenceNotReady);
        assert!(
            waiting.message.contains("Network \"lan\""),
            "{}",
            waiting.message
        );

        let waiting = waiting_on(&Error::UnresolvedSecret {
            name: "wifi".into(),
            key: "home".into(),
        })
        .expect("a missing Secret is waited for");
        assert_eq!(waiting.reason, Reason::ReferenceNotReady);

        assert!(waiting_on(&Error::Invalid("bad".into())).is_none());
        assert!(waiting_on(&Error::Provider("down".into())).is_none());
    }

    #[test]
    fn referenced_kinds_come_from_the_schema() {
        use crate::kinds::{
            DnsPolicy, FirewallPolicy, FirewallPolicyOrdering, FirewallZone, Network, WifiBroadcast,
        };
        assert_eq!(referenced_kinds::<Network>(), [RefKind::FirewallZone]);
        assert_eq!(referenced_kinds::<FirewallZone>(), [RefKind::Network]);
        assert_eq!(referenced_kinds::<WifiBroadcast>(), [RefKind::Network]);
        let policy = referenced_kinds::<FirewallPolicy>();
        for kind in [
            RefKind::Network,
            RefKind::FirewallZone,
            RefKind::TrafficMatchingList,
        ] {
            assert!(policy.contains(&kind), "{policy:?}");
        }
        let ordering = referenced_kinds::<FirewallPolicyOrdering>();
        assert!(ordering.contains(&RefKind::FirewallPolicy), "{ordering:?}");
        assert!(ordering.contains(&RefKind::FirewallZone), "{ordering:?}");
        assert!(referenced_kinds::<DnsPolicy>().is_empty());
    }

    #[test]
    fn dependents_are_found_through_the_store() {
        use kube::runtime::reflector;

        use crate::kinds::FirewallZone;

        let zone = |ns: &str, name: &str, networks: &[&str]| -> FirewallZone {
            serde_json::from_value(json!({
                "apiVersion": "network.unifi.vcc.sh/v1alpha1", "kind": "FirewallZone",
                "metadata": {"name": name, "namespace": ns, "uid": name},
                "spec": {"forProvider": {
                    "name": name,
                    "networkRefs": networks.iter().map(|n| json!({"name": n})).collect::<Vec<_>>()
                }}
            }))
            .expect("valid zone")
        };
        let (store, mut writer) = reflector::store::<FirewallZone>();
        writer.apply_watcher_event(&watcher::Event::InitApply(zone(
            "a",
            "iot",
            &["lan", "iot"],
        )));
        writer.apply_watcher_event(&watcher::Event::InitApply(zone("a", "work", &["work"])));
        writer.apply_watcher_event(&watcher::Event::InitApply(zone("b", "other", &["lan"])));
        writer.apply_watcher_event(&watcher::Event::InitDone);

        let names = |refs: Vec<ObjectRef<FirewallZone>>| {
            let mut n: Vec<String> = refs.into_iter().map(|r| r.name).collect();
            n.sort();
            n
        };
        assert_eq!(
            names(dependents(&store, RefKind::Network, Some("a"), "lan")),
            ["iot"]
        );
        assert_eq!(
            names(dependents(&store, RefKind::Network, Some("b"), "lan")),
            ["other"]
        );
        assert!(dependents(&store, RefKind::Network, Some("a"), "guest").is_empty());
        assert!(dependents(&store, RefKind::FirewallZone, Some("a"), "lan").is_empty());
    }

    fn stamps(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn create_is_incomplete_only_while_pending_is_newest() {
        use annotations::{
            EXTERNAL_CREATE_FAILED as FAILED, EXTERNAL_CREATE_PENDING as PENDING,
            EXTERNAL_CREATE_SUCCEEDED as SUCCEEDED,
        };
        assert!(create_incomplete(&stamps(&[])).is_none());
        assert!(create_incomplete(&stamps(&[(PENDING, "2026-01-01T00:00:00Z")])).is_some());
        assert!(
            create_incomplete(&stamps(&[
                (PENDING, "2026-01-01T00:00:00Z"),
                (SUCCEEDED, "2026-01-01T00:00:01Z"),
            ]))
            .is_none()
        );
        assert!(
            create_incomplete(&stamps(&[
                (PENDING, "2026-01-01T00:00:00Z"),
                (FAILED, "2026-01-01T00:00:00.5Z"),
            ]))
            .is_none()
        );
        // A retry after a failure, whose own outcome was lost.
        assert!(
            create_incomplete(&stamps(&[
                (PENDING, "2026-01-01T00:00:02Z"),
                (SUCCEEDED, "2025-12-31T00:00:00Z"),
                (FAILED, "2026-01-01T00:00:01Z"),
            ]))
            .is_some()
        );
        // An unreadable pending stamp cannot prove anything started.
        assert!(create_incomplete(&stamps(&[(PENDING, "yesterday")])).is_none());
    }
}
