//! `unifictl`: inspect a UniFi Network console, export its configuration as files, and turn an
//! export into custom resources for the operator.

use std::{path::PathBuf, str::FromStr};

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use unifi_api::{ApiKey, Client, ConsoleAddress};

mod export;
mod import;

#[derive(Parser)]
#[command(version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Connection {
    /// Console address, for example `https://192.0.2.1` or `console.example.net:8443`.
    #[arg(long, env = "UNIFI_CONSOLE", value_parser = ConsoleAddress::from_str)]
    console: ConsoleAddress,
    #[command(flatten)]
    api_key: ApiKeySource,
    /// Accept the console's certificate without verification (factory self-signed certificate).
    #[arg(long, env = "UNIFI_INSECURE")]
    insecure: bool,
}

/// Exactly one of the two, enforced by clap.
#[derive(Args)]
#[group(required = true, multiple = false)]
struct ApiKeySource {
    /// API key (Settings > Control Plane > Integrations). Prefer the file or the environment
    /// variable over the command line, which other users of the machine can read.
    #[arg(
        long,
        env = "UNIFI_API_KEY",
        hide_env_values = true,
        value_parser = ApiKey::from_str
    )]
    api_key: Option<ApiKey>,
    /// Read the API key from this file instead.
    #[arg(long, env = "UNIFI_API_KEY_FILE")]
    api_key_file: Option<PathBuf>,
}

impl ApiKeySource {
    fn load(&self) -> Result<ApiKey> {
        if let Some(key) = &self.api_key {
            return Ok(key.clone());
        }
        let path = self.api_key_file.as_ref().context(
            "API key missing: set UNIFI_API_KEY, UNIFI_API_KEY_FILE or pass --api-key-file",
        )?;
        let contents = std::fs::read_to_string(path)
            .with_context(|| format!("read API key from {}", path.display()))?;
        ApiKey::try_new(contents).with_context(|| format!("API key in {}", path.display()))
    }
}

/// Commands that talk to a console carry the connection flags; `import` works offline.
#[derive(Subcommand)]
enum Command {
    /// Print the Network application version.
    Info(Connection),
    /// List the console's sites.
    Sites(Connection),
    /// Write every configuration object of a site to a directory of YAML files.
    Export {
        #[command(flatten)]
        connection: Connection,
        #[command(flatten)]
        args: export::ExportArgs,
    },
    /// Turn an export into custom resources that adopt the console's objects.
    Import(import::ImportArgs),
}

impl Connection {
    fn client(&self) -> Result<Client> {
        Ok(Client::builder(self.console.clone(), self.api_key.load()?)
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

    match Cli::parse().command {
        Command::Info(connection) => {
            let info = connection.client()?.info().await?;
            println!("network application {}", info.application_version);
            println!("api document       {}", unifi_api::SPEC_VERSION);
        }
        Command::Sites(connection) => {
            for site in connection.client()?.sites().await? {
                println!("{}\t{}\t{}", site.id, site.internal_reference, site.name);
            }
        }
        Command::Export { connection, args } => export::run(&connection.client()?, args).await?,
        Command::Import(args) => import::run(args)?,
    }
    Ok(())
}
