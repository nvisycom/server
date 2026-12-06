//! Aggregated service configuration, shared by the first-party CLI and any
//! downstream binary that embeds this server.
//!
//! [`ServiceArgs`] flattens every config [`ServiceState`] needs into one
//! `clap::Args` group, and [`ServiceState::from_config`] turns it into a running
//! state. A wrapping binary can `#[clap(flatten)]` this struct instead of
//! re-declaring the individual config types.
//!
//! A config is valid once parsed: every flag that takes a typed value names a
//! `value_parser` (see `nvisy_core::parse_http_url` and its siblings), so a
//! malformed or empty value fails at startup with an error naming the flag.
//! Services are built from a parsed config and never re-validate it, and an
//! unset optional setting is absent, never an empty string.
//!
//! The webhook client is deliberately *not* part of the aggregate: it is a
//! pluggable [`WebhookService`], passed to [`ServiceState::from_config`] so a
//! caller can choose its own implementation.
//!
//! [`ServiceState`]: crate::service::ServiceState
//! [`ServiceState::from_config`]: crate::service::ServiceState::from_config
//! [`WebhookService`]: nvisy_webhook::WebhookService

use nvisy_nats::NatsConfig;
use nvisy_postgres::PgConfig;

use crate::middleware::UploadConfig;
use crate::response::CookieConfig;
use crate::service::{
    ApiConfig, AuthKeysConfig, ConsoleConfig, CryptoConfig, EngineConfig, FileConnectorsConfig,
    HealthConfig, IntegrationConfig, OidcConfig, S3Config, SignupConfig,
};
use crate::worker::purge::PurgeConfig;

/// Tracing target for configuration echoes emitted by the config aggregates.
pub(crate) const TRACING_TARGET_CONFIG: &str = "nvisy_server::args";

/// Every external-service and resource config [`ServiceState`] is built from.
///
/// Grouped so a binary flattens one struct rather than every config it wraps;
/// [`ServiceState::from_config`] consumes it. The `clap::Args` derive is gated on
/// the `cli` feature.
///
/// [`ServiceState`]: crate::service::ServiceState
/// [`ServiceState::from_config`]: crate::service::ServiceState::from_config
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
#[must_use = "config does nothing unless you use it"]
pub struct ServiceArgs {
    /// Postgres database configuration.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "PostgreSQL"))]
    pub postgres: PgConfig,

    /// NATS configuration.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "NATS"))]
    pub nats: NatsConfig,

    /// S3-compatible blob storage configuration.
    #[cfg_attr(
        feature = "cli",
        clap(flatten, next_help_heading = "S3-compatible blob store")
    )]
    pub s3: S3Config,

    /// JWT session key paths.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Authentication"))]
    pub session_keys: AuthKeysConfig,

    /// Master encryption key path.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Encryption"))]
    pub crypto: CryptoConfig,

    /// Redaction engine configuration.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Engine"))]
    pub engine: EngineConfig,

    /// Health monitoring configuration.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Health"))]
    pub health: HealthConfig,

    /// Integration deployment configuration (endpoint policy, sync concurrency).
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Connections"))]
    pub integration: IntegrationConfig,

    /// Workspace purge configuration (soft-delete grace window).
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Workspace purge"))]
    pub purge: PurgeConfig,

    /// Cloud file-service OAuth app configuration.
    #[cfg_attr(
        feature = "cli",
        clap(flatten, next_help_heading = "Cloud file-service connectors (OAuth)")
    )]
    pub file_service: FileConnectorsConfig,

    /// OIDC sign-in provider configuration (Google, Microsoft).
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "OIDC sign-in"))]
    pub oidc: OidcConfig,

    /// Request body size limits (server-wide hard caps).
    #[cfg_attr(
        feature = "cli",
        clap(flatten, next_help_heading = "Request body size limits")
    )]
    pub upload: UploadConfig,

    /// Session-cookie policy (the `Secure` attribute) for browser clients.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Session cookies"))]
    pub cookie: CookieConfig,

    /// Sign-up policy (whether new accounts can be created).
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Sign-up"))]
    pub signup: SignupConfig,

    /// Where the deployment's web console lives.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "Web console"))]
    pub console: ConsoleConfig,

    /// Where the deployment's API is served.
    #[cfg_attr(feature = "cli", clap(flatten, next_help_heading = "API"))]
    pub api: ApiConfig,
}

impl ServiceArgs {
    /// Logs the service configuration at info level (no secrets).
    ///
    /// A binary calls this to echo its resolved service settings at startup; a
    /// downstream that flattens `ServiceArgs` gets the same echo without
    /// re-implementing it.
    pub fn log(&self) {
        tracing::info!(
            target: TRACING_TARGET_CONFIG,
            console_url = self.console.url(),
            api_url = self.api.url(),
            "Public URLs"
        );

        tracing::info!(
            target: TRACING_TARGET_CONFIG,
            max_body_bytes = self.upload.max_body_bytes,
            max_file_body_bytes = self.upload.max_file_body_bytes,
            "Upload configuration"
        );

        tracing::info!(
            target: TRACING_TARGET_CONFIG,
            postgres_max_connections = self.postgres.postgres_max_connections,
            postgres_connection_timeout = ?self.postgres.postgres_connection_timeout,
            postgres_idle_timeout = ?self.postgres.postgres_idle_timeout,
            "Database configuration"
        );
    }
}

/// Compile-time guard for the downstream-embedding contract: a wrapping state
/// `S` that embeds [`ServiceState`] (via [`FromRef`]) can carry its own
/// `ApiRouter<S>` routes through [`CustomRoutes<S>`] and compose them with the
/// built-ins via [`routes`]. Never executed; it exists so this contract cannot
/// regress silently.
///
/// [`routes`]: crate::routes
#[cfg(test)]
mod embed_contract {
    use aide::axum::ApiRouter;
    use axum::extract::FromRef;

    use crate::handler::{CustomRoutes, routes};
    use crate::service::ServiceState;

    #[derive(Clone)]
    struct CloudServiceState {
        inner: ServiceState,
    }

    impl FromRef<CloudServiceState> for ServiceState {
        fn from_ref(state: &CloudServiceState) -> Self {
            state.inner.clone()
        }
    }

    #[allow(dead_code)]
    fn composes(cloud: CloudServiceState) -> ApiRouter<CloudServiceState> {
        let cloud_route = ApiRouter::<CloudServiceState>::new();
        let custom = CustomRoutes::<CloudServiceState>::new().add_private_routes(cloud_route);
        routes(custom, cloud)
    }
}
