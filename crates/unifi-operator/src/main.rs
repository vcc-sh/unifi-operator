//! `unifi-operator`: run the controllers, or print the CRDs.

use std::{sync::Arc, time::Duration};

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use kube::runtime::{Controller, controller::Action, watcher};
use tracing::warn;
use unifi_operator::{
    crd::{ProviderConfig, parse_duration},
    kinds::{
        self, AclRule, AclRuleOrdering, DnsPolicy, FirewallPolicy, FirewallPolicyOrdering,
        FirewallZone, Network, TrafficMatchingList, WifiBroadcast,
    },
    provider::reconcile_provider_config,
    reconcile::{Context, run_controller},
};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Watch the custom resources and reconcile them against the console.
    Run {
        /// How often an in-sync resource is re-checked for drift (Go duration).
        #[arg(long, env = "UNIFI_OPERATOR_POLL_INTERVAL", default_value = "5m")]
        poll_interval: String,
    },
    /// Print the CustomResourceDefinitions as a multi-document YAML stream.
    Crds,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,kube=warn".into()),
        )
        .json()
        .init();

    match Cli::parse().command {
        Command::Crds => {
            for crd in kinds::crds() {
                print!("---\n{}", serde_yaml_ng::to_string(&crd)?);
            }
            Ok(())
        }
        Command::Run { poll_interval } => {
            let poll = parse_duration(&poll_interval)
                .with_context(|| format!("invalid poll interval {poll_interval:?}"))?;
            let kube = kube::Client::try_default()
                .await
                .context("connect to the Kubernetes API")?;
            let ctx = Arc::new(Context::new(kube.clone(), poll));
            let providers = {
                let ctx = ctx.clone();
                async move {
                    use futures::StreamExt;
                    Controller::new(
                        kube::Api::<ProviderConfig>::all(kube),
                        watcher::Config::default(),
                    )
                    .shutdown_on_signal()
                    .run(
                        reconcile_provider_config,
                        |_, e, _| {
                            warn!(error = %e, "provider config reconcile failed");
                            Action::requeue(Duration::from_secs(30))
                        },
                        ctx,
                    )
                    .for_each(|_| async {})
                    .await;
                }
            };
            tokio::join!(
                providers,
                run_controller::<Network>(ctx.clone()),
                run_controller::<WifiBroadcast>(ctx.clone()),
                run_controller::<FirewallZone>(ctx.clone()),
                run_controller::<FirewallPolicy>(ctx.clone()),
                run_controller::<FirewallPolicyOrdering>(ctx.clone()),
                run_controller::<DnsPolicy>(ctx.clone()),
                run_controller::<AclRule>(ctx.clone()),
                run_controller::<AclRuleOrdering>(ctx.clone()),
                run_controller::<TrafficMatchingList>(ctx.clone()),
            );
            Ok(())
        }
    }
}
