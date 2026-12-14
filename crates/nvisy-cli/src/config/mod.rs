//! CLI configuration management.
//!
//! This module defines the complete CLI configuration hierarchy:
//!
//! ```text
//! Cli
//! ├── server: ServerConfig         # Host, port, TLS, shutdown
//! ├── middleware: MiddlewareArgs    # CORS, OpenAPI, recovery/timeouts
//! ├── service: ServiceArgs          # Postgres, NATS, S3, crypto, session keys, engine, health, sync, cloud files, uploads
//! ├── reqwest: ReqwestConfig        # HTTP client for webhook delivery
//! └── log_file: Option<PathBuf>     # Optional uncolored copy of the logs
//! ```
//!
//! The library config types derive their clap/env wiring directly behind a
//! `cli` feature, so they are flattened straight into the argument tree. All
//! configuration can be provided via CLI arguments or environment variables.
//! Use `--help` to see all available options.
//!
//! # Example
//!
//! ```bash
//! # Configure database and server
//! nvisy-cli --postgres-url "postgresql://..." --port 8080
//!
//! # Or via environment variables
//! POSTGRES_URL="postgresql://..." PORT=8080 nvisy-cli
//! ```

mod server;

use std::fs::File;
use std::path::PathBuf;
use std::process;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use nvisy_server::ServiceArgs;
use nvisy_server::middleware::MiddlewareArgs;
use nvisy_server::service::ServiceState;
use nvisy_webhook::reqwest::{ReqwestClient, ReqwestConfig};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::FormatFields;
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

pub use self::server::ServerConfig;
use crate::server::TRACING_TARGET_STARTUP;

/// Tracing target for configuration events.
pub const TRACING_TARGET_CONFIG: &str = "nvisy_cli::config";

/// Complete CLI configuration.
///
/// Combines all configuration groups for the nvisy server:
/// - [`ServerConfig`]: Network binding and TLS
/// - [`MiddlewareArgs`]: HTTP middleware (CORS, `OpenAPI`, recovery)
/// - [`ServiceArgs`]: External services, resources, and request limits
/// - [`ReqwestConfig`]: HTTP client configuration for webhook delivery
/// - A log file for an uncolored copy of the logs
#[derive(Debug, Clone, Parser)]
#[command(name = "nvisy")]
#[command(about = "Nvisy document processing server")]
#[command(version)]
pub struct Cli {
    /// Server network and lifecycle configuration.
    #[clap(flatten, next_help_heading = "Server")]
    pub server: ServerConfig,

    /// HTTP middleware configuration (CORS, `OpenAPI`, recovery/timeouts).
    #[clap(flatten)]
    pub middleware: MiddlewareArgs,

    /// External services, resources, and request limits (Postgres, NATS, S3,
    /// crypto, session keys, engine, health, sync, uploads).
    #[clap(flatten)]
    pub service: ServiceArgs,

    /// HTTP client configuration for webhook delivery.
    #[clap(flatten, next_help_heading = "Webhook HTTP client")]
    pub reqwest: ReqwestConfig,

    /// File that also receives the logs, without colors (overwritten on start).
    #[arg(long, env = "LOG_FILE", help_heading = "Logging")]
    pub log_file: Option<PathBuf>,
}

impl Cli {
    /// Loads environment variables from .env file (if enabled) and parses CLI arguments.
    ///
    /// This is the preferred way to initialize the CLI configuration as it ensures
    /// .env files are loaded before clap parses arguments, allowing environment
    /// variables from .env to be used as defaults.
    pub fn init() -> Self {
        Self::load_dotenv();
        Self::parse()
    }

    /// Loads environment variables from .env file if the dotenv feature is enabled.
    ///
    /// This should be called before parsing CLI arguments so that clap's `env`
    /// feature can pick up values from .env files.
    #[cfg(feature = "dotenv")]
    fn load_dotenv() {
        if let Err(err) = dotenvy::dotenv()
            && !err.not_found()
        {
            eprintln!("Warning: failed to load .env file: {err}");
        }
    }

    /// No-op when dotenv feature is disabled.
    #[cfg(not(feature = "dotenv"))]
    fn load_dotenv() {}

    /// Initializes tracing with environment-based filtering.
    ///
    /// Logs go to stdout and, when a log file is configured, to that file too.
    pub fn init_tracing(&self) -> anyhow::Result<()> {
        let filter = EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| EnvFilter::new("info"))
            .add_directive("async_nats=warn".parse().expect("valid log directive"));

        let file_layer = match &self.log_file {
            Some(path) => {
                let file = File::create(path)
                    .with_context(|| format!("failed to create log file {}", path.display()))?;
                Some(
                    fmt::layer()
                        .with_ansi(false)
                        .fmt_fields(PlainFields::default())
                        .with_writer(Arc::new(file)),
                )
            }
            None => None,
        };

        tracing_subscriber::registry()
            .with(filter)
            .with(fmt::layer())
            .with(file_layer)
            .init();

        Ok(())
    }

    /// Logs build information at debug level.
    fn log_build_info() {
        tracing::debug!(
            target: TRACING_TARGET_STARTUP,
            version = env!("CARGO_PKG_VERSION"),
            pid = process::id(),
            arch = std::env::consts::ARCH,
            os = std::env::consts::OS,
            features = ?Self::enabled_features(),
            "Build information"
        );
    }

    /// Logs configuration at startup (no sensitive information).
    ///
    /// Build and server settings are binary-specific and logged here; the
    /// middleware and service echoes are owned by their aggregates so a
    /// downstream reuses them.
    pub fn log(&self) {
        Self::log_build_info();
        self.server.log();
        self.middleware.log();
        self.service.log();
    }

    /// Returns a list of enabled compile-time features.
    fn enabled_features() -> Vec<&'static str> {
        [
            cfg!(feature = "tls").then_some("tls"),
            cfg!(feature = "dotenv").then_some("dotenv"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Initializes application state from CLI configuration.
    pub async fn service_state(&self) -> anyhow::Result<ServiceState> {
        let webhook = ReqwestClient::new(&self.reqwest).into_service();
        Ok(ServiceState::from_config(self.service.clone(), webhook).await?)
    }
}

/// Span and event field formatter for the log file.
///
/// Formats exactly like [`DefaultFields`], but as its own type: span fields are
/// formatted once per formatter type and cached, so sharing [`DefaultFields`]
/// with the colored stdout layer would copy its escape codes into the file.
#[derive(Debug, Default)]
struct PlainFields(DefaultFields);

impl<'writer> FormatFields<'writer> for PlainFields {
    fn format_fields<R: RecordFields>(
        &self,
        writer: Writer<'writer>,
        fields: R,
    ) -> std::fmt::Result {
        self.0.format_fields(writer, fields)
    }
}
