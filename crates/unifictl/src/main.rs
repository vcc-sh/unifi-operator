//! `unifictl`: inspect a UniFi Network console and export its configuration as files.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use unifi_api::Client;

mod export;
mod redact;

#[derive(Parser)]
#[command(version, about, propagate_version = true)]
struct Cli {
    #[command(flatten)]
    connection: Connection,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Connection {
    /// Console address, for example `https://192.0.2.1`.
    #[arg(long, env = "UNIFI_CONSOLE", global = true)]
    console: Option<String>,
    /// API key (Settings > Control Plane > Integrations). Prefer the file or the environment
    /// variable over the command line, which other users of the machine can read.
    #[arg(long, env = "UNIFI_API_KEY", hide_env_values = true, global = true)]
    api_key: Option<String>,
    /// Read the API key from this file instead.
    #[arg(
        long,
        env = "UNIFI_API_KEY_FILE",
        global = true,
        conflicts_with = "api_key"
    )]
    api_key_file: Option<PathBuf>,
    /// Accept the console's certificate without verification (factory self-signed certificate).
    #[arg(long, env = "UNIFI_INSECURE", global = true)]
    insecure: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Print the Network application version.
    Info,
    /// List the console's sites.
    Sites,
    /// Write every configuration object of a site to a directory of YAML files.
    Export(export::ExportArgs),
}

impl Connection {
    fn client(&self) -> Result<Client> {
        let console = self
            .console
            .as_deref()
            .context("console address missing: pass --console or set UNIFI_CONSOLE")?;
        let api_key = match (&self.api_key, &self.api_key_file) {
            (Some(key), _) => key.clone(),
            (None, Some(path)) => std::fs::read_to_string(path)
                .with_context(|| format!("read API key from {}", path.display()))?,
            (None, None) => anyhow::bail!(
                "API key missing: set UNIFI_API_KEY, UNIFI_API_KEY_FILE or pass --api-key-file"
            ),
        };
        Ok(Client::builder(console, api_key.trim())
            .accept_invalid_certs(self.insecure)
            .user_agent(concat!("unifictl/", env!("CARGO_PKG_VERSION")))
            .build()?)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let client = cli.connection.client()?;
    match cli.command {
        Command::Info => {
            let info = client.info().await?;
            println!("network application {}", info.application_version);
            println!("api document       {}", unifi_api::SPEC_VERSION);
        }
        Command::Sites => {
            for site in client.sites().await? {
                println!("{}\t{}\t{}", site.id, site.internal_reference, site.name);
            }
        }
        Command::Export(args) => export::run(&client, args).await?,
    }
    Ok(())
}
