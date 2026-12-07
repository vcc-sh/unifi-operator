//! `ProviderConfig` + Secret -> an API client bound to one site.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use futures::StreamExt;
use k8s_openapi::api::core::v1::Secret;
use kube::{
    Api, ResourceExt,
    runtime::{Controller, controller, controller::Action, watcher},
};
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use unifi_api::{ApiKey, Client, ConsoleAddress};

use crate::{
    crd::{
        Condition, ConditionType, ProviderConfig, ProviderConfigStatus, Reason, merge_conditions,
    },
    metrics::Metrics,
    reconcile::{Context, Error, ExternalContext, write_status},
};

/// Client cache keyed by ProviderConfig; entries expire when the config or Secret changes, or
/// after [`Providers::TTL`] so a changed site list is noticed.
pub struct Providers {
    /// One slot per ProviderConfig. The outer mutex is never held across an await; the slot's
    /// async mutex is, so concurrent reconciles wait for one client to be built rather than
    /// each building their own.
    cache: Mutex<HashMap<(String, String), Slot>>,
    /// Every client records into these families, labelled by its ProviderConfig.
    metrics: Arc<Metrics>,
}

/// A ProviderConfig's cache entry, locked while a client is being built for it.
type Slot = Arc<tokio::sync::Mutex<Option<Cached>>>;

struct Cached {
    version: (String, String),
    context: ExternalContext,
    since: Instant,
}

impl Providers {
    pub const TTL: Duration = Duration::from_secs(600);

    pub fn new(metrics: Arc<Metrics>) -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            metrics,
        }
    }

    pub async fn context(
        &self,
        kube: &kube::Client,
        namespace: &str,
        name: &str,
    ) -> Result<ExternalContext, Error> {
        let configs: Api<ProviderConfig> = Api::namespaced(kube.clone(), namespace);
        let config = configs.get(name).await.map_err(|e| match e {
            kube::Error::Api(ref r) if r.code == 404 => {
                Error::Provider(format!("ProviderConfig {namespace}/{name} not found"))
            }
            other => Error::Kube(other),
        })?;
        let secrets: Api<Secret> = Api::namespaced(kube.clone(), namespace);
        let secret_ref = &config.spec.api_key_secret_ref;
        let secret = secrets.get(&secret_ref.name).await.map_err(|e| match e {
            kube::Error::Api(ref r) if r.code == 404 => Error::Provider(format!(
                "Secret {namespace}/{} referenced by ProviderConfig {name} not found",
                secret_ref.name
            )),
            other => Error::Kube(other),
        })?;

        let version = (
            config.resource_version().unwrap_or_default(),
            secret.resource_version().unwrap_or_default(),
        );
        let key = (namespace.to_string(), name.to_string());
        let slot = self.cache.lock().entry(key).or_default().clone();
        let mut cached = slot.lock().await;
        if let Some(c) = cached.as_ref()
            && c.version == version
            && c.since.elapsed() < Self::TTL
        {
            return Ok(c.context.clone());
        }

        let api_key = secret
            .data
            .as_ref()
            .and_then(|d| d.get(&secret_ref.key))
            .ok_or_else(|| {
                Error::Provider(format!(
                    "Secret {namespace}/{} has no key {:?}",
                    secret_ref.name, secret_ref.key
                ))
            })
            .and_then(|b| {
                ApiKey::try_new(String::from_utf8_lossy(&b.0)).map_err(|e| {
                    Error::Provider(format!(
                        "Secret {namespace}/{} key {:?}: {e}",
                        secret_ref.name, secret_ref.key
                    ))
                })
            })?;
        let console = ConsoleAddress::parse(&config.spec.console)
            .map_err(|e| Error::Provider(format!("ProviderConfig {namespace}/{name}: {e}")))?;
        let client = Client::builder(console, api_key)
            .accept_invalid_certs(config.spec.insecure_skip_verify)
            .user_agent(concat!("unifi-operator/", env!("CARGO_PKG_VERSION")))
            .metrics(self.metrics.module_for(namespace, name))
            .build()?;
        let site = client.site(config.spec.site.as_deref()).await?;
        info!(provider = %name, namespace, site = %site.name, "connected");
        let context = ExternalContext {
            client,
            site: site.id,
            site_name: site.name,
        };
        *cached = Some(Cached {
            version,
            context: context.clone(),
            since: Instant::now(),
        });
        Ok(context)
    }

    pub fn forget(&self, namespace: &str, name: &str) {
        self.cache
            .lock()
            .remove(&(namespace.to_string(), name.to_string()));
    }
}

/// Run the ProviderConfig controller until `shutdown` is cancelled or its watch stream ends.
pub async fn run_provider_controller(ctx: Arc<Context>, shutdown: CancellationToken) {
    info!(kind = "ProviderConfig", "watching");
    let metrics = ctx.metrics.clone();
    Controller::new(
        Api::<ProviderConfig>::all(ctx.kube.clone()),
        watcher::Config::default(),
    )
    .graceful_shutdown_on(shutdown.cancelled_owned())
    .run(
        reconcile_provider_config,
        |_, e, _| {
            warn!(error = %e, "provider config reconcile failed");
            Action::requeue(Duration::from_secs(30))
        },
        ctx,
    )
    .for_each(|outcome| {
        let metrics = metrics.clone();
        async move {
            match outcome {
                Ok((obj, action)) => debug!(object = %obj, ?action, "reconciled"),
                // Already logged by the error policy with the retry delay.
                Err(e @ controller::Error::ReconcilerFailed(..)) => {
                    debug!(error = %e, "reconcile failed")
                }
                // Deleted between the event and the reconcile; nothing to do for it.
                Err(e @ controller::Error::ObjectNotFound(_)) => {
                    debug!(error = %e, "object gone")
                }
                Err(e) => {
                    metrics.stream_error("ProviderConfig");
                    warn!(error = %e, "controller error")
                }
            }
        }
    })
    .await;
}

/// Keeps `ProviderConfig.status` current: application version, site, reachability.
pub async fn reconcile_provider_config(
    config: Arc<ProviderConfig>,
    ctx: Arc<Context>,
) -> Result<Action, Error> {
    let namespace = config.namespace().unwrap_or_default();
    let name = config.name_any();
    ctx.providers.forget(&namespace, &name);
    let api: Api<ProviderConfig> = Api::namespaced(ctx.kube.clone(), &namespace);
    let existing = config
        .status
        .as_ref()
        .map(|s| s.conditions.as_slice())
        .unwrap_or_default();
    let generation = config.metadata.generation;

    let outcome: Result<(ExternalContext, String), Error> = async {
        let cx = ctx.providers.context(&ctx.kube, &namespace, &name).await?;
        let info = cx.client.info().await?;
        Ok((cx, info.application_version))
    }
    .await;

    ctx.metrics.provider(
        &namespace,
        &name,
        outcome.is_ok(),
        outcome.as_ref().ok().map(|(_, version)| version.as_str()),
    );
    let status = match &outcome {
        Ok((cx, version)) => ProviderConfigStatus {
            application_version: Some(version.clone()),
            site_id: Some(cx.site.to_string()),
            site_name: Some(cx.site_name.clone()),
            conditions: merge_conditions(
                existing,
                vec![Condition::new(
                    ConditionType::Ready,
                    true,
                    Reason::Available,
                    format!("Network {version}, site {}", cx.site_name),
                )],
                generation,
            ),
        },
        Err(e) => {
            warn!(provider = %name, namespace, error = %e, "provider unavailable");
            ProviderConfigStatus {
                conditions: merge_conditions(
                    existing,
                    vec![Condition::new(
                        ConditionType::Ready,
                        false,
                        Reason::Unavailable,
                        e.to_string(),
                    )],
                    generation,
                ),
                ..config.status.clone().unwrap_or_default()
            }
        }
    };
    write_status(&api, &name, serde_json::to_value(status)?).await?;
    Ok(Action::requeue(match outcome {
        Ok(_) => Duration::from_secs(600),
        Err(_) => Duration::from_secs(60),
    }))
}
