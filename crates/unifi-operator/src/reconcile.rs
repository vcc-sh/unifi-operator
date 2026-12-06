//! The generic reconciler: one implementation of the Crossplane managed-resource lifecycle,
//! parameterised by [`External`] for the per-kind API calls.
//!
//! Each reconcile: resolve the provider, build the desired object from `spec.forProvider`
//! (resolving references), find the console object by external name, then create, update,
//! or only report, as `spec.managementPolicies` allows. The outcome lands in `status`.

use std::{collections::HashMap, fmt::Debug, future::Future, sync::Arc, time::Duration};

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
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::{
    FINALIZER, MANAGER, annotations,
    crd::{
        Condition, DeletionPolicy, ManagementPolicies, ManagementPolicy, ProviderConfigRef,
        condition, merge_conditions, parse_duration,
    },
    kinds::KubeResolver,
    provider::Providers,
    refs::{diff, resolve_refs},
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
    UnresolvedRef { kind: &'static str, name: String },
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
            condition::SYNCED,
            false,
            condition::RECONCILE_PAUSED,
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
                            condition::SYNCED,
                            false,
                            condition::RECONCILE_ERROR,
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
            ctx.failures.lock().await.remove(&key);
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

    // Desired state: forProvider with references resolved, validated through the API type.
    let mut desired = serde_json::to_value(obj.params())?;
    resolve_refs(
        &mut desired,
        &KubeResolver::new(ctx.kube.clone(), &namespace),
    )
    .await?;
    let body: K::Body = serde_json::from_value(desired).map_err(|e| {
        Error::Invalid(format!("forProvider does not form a valid API object: {e}"))
    })?;
    let desired = serde_json::to_value(&body)?;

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
    let generation_note = String::new();
    match observed {
        None => {
            if K::SUPPORTS_CREATE && policies.allows(ManagementPolicy::Create) {
                let created = K::create(&cx, desired.clone()).await?;
                external = K::external_name_of(&created);
                let id = external.clone().ok_or_else(|| {
                    Error::Invalid("console returned a created object without an id".into())
                })?;
                info!(kind = K::kind(&()).as_ref(), name, external = %id, "created");
                set_external_name(api, &name, &id).await?;
                conditions.push(Condition::new(
                    condition::READY,
                    true,
                    condition::AVAILABLE,
                    "",
                ));
                conditions.push(Condition::new(
                    condition::UP_TO_DATE,
                    true,
                    condition::IN_SYNC,
                    "",
                ));
                observed = Some(created);
            } else {
                let why = match &external {
                    Some(id) => format!("console has no object {id}"),
                    None => "no matching console object; set the external-name annotation or allow Create".into(),
                };
                conditions.push(Condition::new(
                    condition::READY,
                    false,
                    condition::UNAVAILABLE,
                    why,
                ));
            }
        }
        Some(ref current) => {
            let drift = diff(&desired, current);
            if drift.is_empty() {
                conditions.push(Condition::new(
                    condition::UP_TO_DATE,
                    true,
                    condition::IN_SYNC,
                    "",
                ));
            } else if policies.allows(ManagementPolicy::Update) {
                let id = external
                    .clone()
                    .ok_or_else(|| Error::Invalid("update without external name".into()))?;
                let updated = K::update(&cx, &id, desired.clone()).await?;
                info!(kind = K::kind(&()).as_ref(), name, external = %id, fields = ?drift, "updated");
                let remaining = diff(&desired, &updated);
                conditions.push(if remaining.is_empty() {
                    Condition::new(condition::UP_TO_DATE, true, condition::IN_SYNC, "")
                } else {
                    Condition::new(
                        condition::UP_TO_DATE,
                        false,
                        condition::DRIFT,
                        format!("differs after update at {}", summarize(&remaining)),
                    )
                });
                observed = Some(updated);
            } else {
                conditions.push(Condition::new(
                    condition::UP_TO_DATE,
                    false,
                    condition::UPDATE_NOT_ALLOWED,
                    format!("console differs at {}", summarize(&drift)),
                ));
            }
            conditions.push(Condition::new(
                condition::READY,
                true,
                condition::AVAILABLE,
                "",
            ));
        }
    }
    conditions.push(Condition::new(
        condition::SYNCED,
        true,
        condition::RECONCILE_SUCCESS,
        generation_note,
    ));

    let at_provider = observed.map(|mut v| {
        unifi_api::redact::redact(&mut v);
        v
    });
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

/// Exponential backoff per object: 5 s, 10 s, … capped at 10 min.
pub fn error_policy<K: External>(obj: Arc<K>, err: &Error, ctx: Arc<Context>) -> Action {
    let key = format!(
        "{}/{}/{}",
        K::kind(&()),
        obj.namespace().unwrap_or_default(),
        obj.name_any()
    );
    let attempts = {
        let mut failures = ctx.failures.blocking_lock_owned_fallback();
        let n = failures.entry(key).or_insert(0);
        *n = n.saturating_add(1);
        *n
    };
    let secs = 5u64.saturating_mul(1u64 << attempts.min(7)).min(600);
    warn!(kind = K::kind(&()).as_ref(), name = obj.name_any(), attempts, error = %err, retry_in_s = secs, "reconcile failed");
    Action::requeue(Duration::from_secs(secs))
}

trait BlockingLock<T> {
    fn blocking_lock_owned_fallback(&self) -> tokio::sync::MutexGuard<'_, T>;
}

impl<T> BlockingLock<T> for Mutex<T> {
    /// `error_policy` is synchronous; the map is only touched briefly, so a try-lock with a
    /// short spin is enough and never blocks the runtime.
    fn blocking_lock_owned_fallback(&self) -> tokio::sync::MutexGuard<'_, T> {
        loop {
            if let Ok(g) = self.try_lock() {
                return g;
            }
            std::thread::yield_now();
        }
    }
}

fn poll_interval<K: ManagedResource>(obj: &K, ctx: &Context) -> Duration {
    obj.annotations()
        .get(annotations::POLL_INTERVAL)
        .and_then(|s| parse_duration(s))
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

async fn write_managed_status<K: ManagedResource>(
    api: &Api<K>,
    obj: &K,
    at_provider: Option<Value>,
    external_name: Option<String>,
    conditions: Vec<Condition>,
) -> Result<(), Error> {
    let conditions = merge_conditions(obj.conditions(), conditions, obj.meta().generation);
    let status = json!({
        "atProvider": at_provider,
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
