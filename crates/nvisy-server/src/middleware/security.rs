//! Security middleware for HTTP request protection.
//!
//! This module provides comprehensive security middleware including CORS
//! configuration, security headers, request body size limiting, and response
//! compression. The security stack protects against common web vulnerabilities
//! such as XSS, clickjacking, protocol downgrade attacks, and request smuggling.

use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::Method;
use axum::http::header::{self, HeaderName, HeaderValue};
use axum_client_ip::ClientIpSource;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use super::constants::{DEFAULT_MAX_BODY_SIZE, DEFAULT_MAX_FILE_BODY_SIZE};
use crate::args::TRACING_TARGET_CONFIG;
use crate::extract::CSRF_HEADER_NAME;
use crate::service::ConsoleConfig;

/// Extension trait for `axum::`[`Router`] to apply security middleware.
///
/// This trait provides convenient methods to add comprehensive security
/// middleware including CORS, security headers, compression, and body limits.
pub trait RouterSecurityExt<S> {
    /// Layers security middlewares with the provided configurations.
    ///
    /// This middleware stack applies CORS rules, security headers including
    /// HSTS and CSP, response compression, and request body size limits. CORS
    /// allows the console's origin alongside the configured ones.
    #[must_use]
    fn with_security(
        self,
        cors: &CorsConfig,
        console: &ConsoleConfig,
        upload: &UploadConfig,
        headers: &SecurityHeadersConfig,
        client_ip_source: &ClientIpSource,
    ) -> Self;

    /// Layers security middlewares with default configurations.
    ///
    /// Uses development-friendly CORS settings and production-ready security
    /// headers. For production deployments, prefer `with_security` with
    /// explicit configuration.
    #[must_use]
    fn with_default_security(self) -> Self;
}

impl<S> RouterSecurityExt<S> for Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    fn with_security(
        self,
        cors: &CorsConfig,
        console: &ConsoleConfig,
        upload: &UploadConfig,
        headers: &SecurityHeadersConfig,
        client_ip_source: &ClientIpSource,
    ) -> Self {
        let origins = cors.to_header_values(console);
        tracing::info!(
            target: TRACING_TARGET_CONFIG,
            ?origins,
            credentials = cors.allow_credentials,
            "CORS configuration"
        );
        let cors_layer = CorsLayer::new()
            .allow_origin(origins)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
            ])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                header::ACCEPT,
                // The CSRF token header a cookie-authenticated browser client
                // echoes on state-changing requests (double-submit check).
                HeaderName::from_static(CSRF_HEADER_NAME),
            ])
            .expose_headers([header::AUTHORIZATION])
            .allow_credentials(cors.allow_credentials)
            .max_age(cors.max_age);

        let mut router = self
            // Tells the `ClientIp` extractor where to read the caller's IP from
            // (the connection peer, or a named proxy header). Without this the
            // extractor cannot resolve an IP and `SecurityContext` records none.
            .layer(client_ip_source.clone().into_extension())
            .layer(DefaultBodyLimit::max(upload.max_body_bytes))
            // The router-wide hard ceiling must not sit below any per-route
            // default, or an ordinary request within `max_body_bytes` would be
            // rejected here first; use the larger of the two limits regardless of
            // how they are configured relative to each other.
            .layer(RequestBodyLimitLayer::new(upload.request_body_ceiling()))
            .layer(CompressionLayer::new())
            .layer(cors_layer)
            .layer(SetResponseHeaderLayer::overriding(
                header::STRICT_TRANSPORT_SECURITY,
                HeaderValue::from_str(&headers.hsts_header_value()).unwrap(),
            ))
            .layer(SetResponseHeaderLayer::overriding(
                header::X_FRAME_OPTIONS,
                HeaderValue::from_static(headers.frame_options.as_str()),
            ))
            .layer(SetResponseHeaderLayer::overriding(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ))
            .layer(SetResponseHeaderLayer::overriding(
                header::REFERRER_POLICY,
                HeaderValue::from_static(headers.referrer_policy.as_str()),
            ));

        if let Some(csp) = headers.content_security_policy.as_deref() {
            router = router.layer(SetResponseHeaderLayer::overriding(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_str(csp).unwrap(),
            ));
        }

        router
    }

    fn with_default_security(self) -> Self {
        self.with_security(
            &CorsConfig::default(),
            &ConsoleConfig::default(),
            &UploadConfig::default(),
            &SecurityHeadersConfig::default(),
            &ClientIpSource::ConnectInfo,
        )
    }
}

/// CORS (Cross-Origin Resource Sharing) configuration.
///
/// Controls which origins can access your API and what HTTP methods
/// and headers are allowed in cross-origin requests.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
#[must_use = "config does nothing unless you use it"]
pub struct CorsConfig {
    /// Additional allowed CORS origins (comma-separated), beyond the console's
    /// own origin (always allowed), each canonicalized to `scheme://host[:port]`.
    ///
    /// With neither these nor a console URL, localhost origins are allowed for
    /// development.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "CORS_ORIGINS", value_delimiter = ',', value_parser = nvisy_core::parse_origin)
    )]
    pub allowed_origins: Vec<String>,

    /// Maximum age for CORS preflight caching (e.g. `1h`).
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "CORS_MAX_AGE", default_value = "1h", value_parser = nvisy_core::parse_duration)
    )]
    pub max_age: Duration,

    /// Whether to allow credentials in CORS requests.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "CORS_ALLOW_CREDENTIALS", default_value = "true")
    )]
    pub allow_credentials: bool,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            max_age: Duration::from_hours(1),
            allow_credentials: true,
        }
    }
}

impl CorsConfig {
    /// The allowed origins as header values: the configured ones plus the
    /// console's, or the localhost development origins when there are none.
    ///
    /// # Panics
    ///
    /// Never in practice: the hardcoded localhost fallback origins are always
    /// valid header values. A configured origin is canonicalized when the config
    /// is parsed, and the console's origin is serialized as ASCII, so either is
    /// a valid header value; one that is not is skipped rather than panicked on.
    #[must_use]
    pub fn to_header_values(&self, console: &ConsoleConfig) -> Vec<HeaderValue> {
        let mut origins: Vec<HeaderValue> = Vec::new();
        for origin in self.allowed_origins.iter().cloned().chain(console.origin()) {
            if let Ok(origin) = origin.parse()
                && !origins.contains(&origin)
            {
                origins.push(origin);
            }
        }
        if origins.is_empty() {
            vec![
                "http://localhost:3000".parse().unwrap(),
                "http://localhost:8080".parse().unwrap(),
                "http://127.0.0.1:3000".parse().unwrap(),
                "http://127.0.0.1:8080".parse().unwrap(),
                "http://localhost:5173".parse().unwrap(),
            ]
        } else {
            origins
        }
    }
}

/// Request body size limits.
///
/// Bounds how large an incoming request body may be before it is rejected,
/// guarding against denial-of-service via oversized payloads. Two limits: a
/// tighter default for ordinary JSON requests, and a larger one for file
/// uploads (which stream to object storage rather than buffer in memory).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
#[must_use = "config does nothing unless you use it"]
pub struct UploadConfig {
    /// Maximum size in bytes for an ordinary request body (non-upload routes).
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "MAX_BODY_BYTES", default_value_t = DEFAULT_MAX_BODY_SIZE)
    )]
    pub max_body_bytes: usize,

    /// Maximum size in bytes for a file upload request body.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "MAX_FILE_BODY_BYTES", default_value_t = DEFAULT_MAX_FILE_BODY_SIZE)
    )]
    pub max_file_body_bytes: usize,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: DEFAULT_MAX_BODY_SIZE,
            max_file_body_bytes: DEFAULT_MAX_FILE_BODY_SIZE,
        }
    }
}

impl UploadConfig {
    /// The server-wide hard file-upload limit in bytes, as a `u64` for comparison
    /// against measured upload sizes and workspace caps.
    #[must_use]
    pub fn max_file_bytes(&self) -> u64 {
        u64::try_from(self.max_file_body_bytes).unwrap_or(u64::MAX)
    }

    /// The router-wide request-body ceiling: the larger of the two limits.
    ///
    /// This backs the single `RequestBodyLimitLayer` wrapping every route, so it
    /// must never sit below the per-route default (`max_body_bytes`) — otherwise
    /// an ordinary request the default would allow gets rejected by the ceiling
    /// first. The per-route `DefaultBodyLimit`s enforce the finer limits beneath
    /// it.
    #[must_use]
    pub fn request_body_ceiling(&self) -> usize {
        self.max_body_bytes.max(self.max_file_body_bytes)
    }
}

/// Security headers configuration for the application.
///
/// Configures various HTTP security headers that protect against
/// common web vulnerabilities including XSS, clickjacking, and MITM attacks.
#[derive(Debug, Clone)]
#[must_use = "config does nothing unless you use it"]
pub struct SecurityHeadersConfig {
    /// HSTS max age in seconds. Forces browsers to use HTTPS for this duration.
    pub hsts_max_age_seconds: u64,

    /// Whether to include subdomains in HSTS policy.
    pub hsts_include_subdomains: bool,

    /// Content Security Policy directives controlling resource loading.
    pub content_security_policy: Option<String>,

    /// X-Frame-Options value protecting against clickjacking.
    pub frame_options: FrameOptions,

    /// Referrer-Policy controlling referrer information in requests.
    pub referrer_policy: ReferrerPolicy,
}

impl Default for SecurityHeadersConfig {
    fn default() -> Self {
        Self {
            hsts_max_age_seconds: 31_536_000,
            hsts_include_subdomains: true,
            content_security_policy: Some(
                "default-src 'self'; \
                 script-src 'self' 'unsafe-inline'; \
                 style-src 'self' 'unsafe-inline'; \
                 img-src 'self' data:; \
                 connect-src 'self'; \
                 frame-ancestors 'none'; \
                 base-uri 'self'; \
                 form-action 'self'"
                    .to_owned(),
            ),
            frame_options: FrameOptions::Deny,
            referrer_policy: ReferrerPolicy::StrictOriginWhenCrossOrigin,
        }
    }
}

impl SecurityHeadersConfig {
    /// Returns the HSTS header value as a string.
    #[must_use]
    pub fn hsts_header_value(&self) -> String {
        if self.hsts_include_subdomains {
            format!("max-age={}; includeSubDomains", self.hsts_max_age_seconds)
        } else {
            format!("max-age={}", self.hsts_max_age_seconds)
        }
    }
}

/// X-Frame-Options header values controlling frame embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOptions {
    /// The page cannot be displayed in a frame, regardless of the site.
    Deny,
    /// The page can only be displayed in a frame on the same origin.
    SameOrigin,
}

impl FrameOptions {
    /// Returns the header value string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "DENY",
            Self::SameOrigin => "SAMEORIGIN",
        }
    }
}

/// Referrer-Policy header values controlling referrer information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferrerPolicy {
    /// No referrer information is sent.
    NoReferrer,
    /// Sends only the origin as the referrer.
    Origin,
    /// Sends full URL for same-origin, only origin for cross-origin.
    StrictOriginWhenCrossOrigin,
}

impl ReferrerPolicy {
    /// Returns the header value string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoReferrer => "no-referrer",
            Self::Origin => "origin",
            Self::StrictOriginWhenCrossOrigin => "strict-origin-when-cross-origin",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CorsConfig, UploadConfig};
    use crate::service::ConsoleConfig;

    #[test]
    fn cors_allows_the_console_alongside_configured_origins() {
        let cors = CorsConfig {
            allowed_origins: vec!["https://other.example".to_owned()],
            ..CorsConfig::default()
        };
        let console = ConsoleConfig {
            url: Some("https://App.Example.com/console".to_owned()),
        };
        assert_eq!(
            cors.to_header_values(&console),
            ["https://other.example", "https://app.example.com"]
        );
        let repeated = CorsConfig {
            allowed_origins: vec!["https://app.example.com".to_owned()],
            ..CorsConfig::default()
        };
        assert_eq!(
            repeated.to_header_values(&console),
            ["https://app.example.com"]
        );
        assert!(
            CorsConfig::default()
                .to_header_values(&ConsoleConfig::default())
                .contains(&"http://localhost:3000".parse().unwrap())
        );
    }

    #[test]
    fn request_body_ceiling_is_never_below_the_default_body_limit() {
        // A misconfiguration where the ordinary-request default exceeds the file
        // limit must still admit ordinary requests: the router-wide ceiling is the
        // larger of the two, so it never rejects a request the default allows.
        let config = UploadConfig {
            max_body_bytes: 8 * 1024 * 1024,
            max_file_body_bytes: 4 * 1024 * 1024,
        };
        assert_eq!(config.request_body_ceiling(), 8 * 1024 * 1024);

        // In the usual configuration (file limit larger), the file limit governs.
        let config = UploadConfig {
            max_body_bytes: 4 * 1024 * 1024,
            max_file_body_bytes: 12 * 1024 * 1024,
        };
        assert_eq!(config.request_body_ceiling(), 12 * 1024 * 1024);
    }
}
