//! Deployment configuration for OIDC sign-in providers.
//!
//! One [`clap::Args`]-derived struct per provider (behind the `cli` feature),
//! mirroring the cloud file-service OAuth config. A provider whose required
//! values are not all set is left unconfigured and cannot be used to sign in.

use nvisy_core::Secret;
use nvisy_postgres::types::IdentityProvider;

use crate::handler::oidc_callback_path;
use crate::service::ApiConfig;

/// A resolved OIDC provider: the credentials and issuer needed to run a sign-in.
///
/// Produced from a provider's config only when every required value is present,
/// so a partially-configured provider is simply absent rather than half-usable.
/// The client secret is masked in the [`Debug`] output.
#[derive(Debug, Clone)]
pub struct ResolvedOidcProvider {
    /// Which identity provider this is.
    pub provider: IdentityProvider,
    /// OIDC client id.
    pub client_id: String,
    /// OIDC client secret.
    pub client_secret: Secret<String>,
    /// The sign-in callback URL registered with the provider.
    pub redirect_uri: String,
    /// OIDC issuer URL used for discovery.
    pub issuer: String,
}

/// Defines one provider's OIDC config struct.
///
/// Each provider gets its own struct (rather than one flattened twice) because
/// clap-derive cannot prefix a flattened struct's args, so the flags — and their
/// `long`/`env` — are declared per provider to avoid collisions when both are
/// flattened into [`OidcConfig`].
macro_rules! oidc_provider_config {
    (
        $(#[$meta:meta])*
        $name:ident,
        provider = $provider:expr,
        display = $display:literal,
        default_issuer = $default_issuer:expr,
        $id_long:literal, $id_env:literal,
        $secret_long:literal, $secret_env:literal,
        $issuer_long:literal, $issuer_env:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default)]
        #[cfg_attr(feature = "cli", derive(clap::Args))]
        pub struct $name {
            #[doc = concat!($display, " sign-in OIDC client id. Set with the client secret, and the API's URL, to enable sign-in.")]
            #[cfg_attr(
                feature = "cli",
                arg(
                    id = $id_long,
                    long = $id_long,
                    env = $id_env,
                    value_parser = nvisy_core::parse_non_empty,
                    help = concat!($display, " sign-in OIDC client id. Set with the client secret, and the API's URL, to enable sign-in."),
                )
            )]
            pub client_id: Option<String>,
            #[doc = concat!($display, " sign-in OIDC client secret.")]
            #[cfg_attr(
                feature = "cli",
                arg(
                    id = $secret_long,
                    long = $secret_long,
                    env = $secret_env,
                    value_parser = nvisy_core::parse_secret,
                    help = concat!($display, " sign-in OIDC client secret."),
                )
            )]
            pub client_secret: Option<Secret<String>>,
            #[doc = concat!($display, " OIDC issuer URL, used for discovery. Falls back to the provider default when unset; one without a default must set it explicitly.")]
            #[cfg_attr(
                feature = "cli",
                arg(
                    id = $issuer_long,
                    long = $issuer_long,
                    env = $issuer_env,
                    value_parser = nvisy_core::parse_http_url,
                    help = concat!($display, " OIDC issuer URL, used for discovery. Falls back to the provider default when unset; one without a default must set it explicitly."),
                )
            )]
            pub issuer: Option<String>,
        }

                impl $name {
            /// The default issuer used when [`issuer`](Self::issuer) is unset, or
            /// `None` when the provider has no safe default and requires an
            /// explicit issuer.
            pub const DEFAULT_ISSUER: Option<&'static str> = $default_issuer;

            /// Resolves to a [`ResolvedOidcProvider`] returning to the `api`'s
            /// callback, present only when the client id and secret and the
            /// API's URL are all set *and* an issuer is available (either
            /// supplied or via [`DEFAULT_ISSUER`](Self::DEFAULT_ISSUER)).
            fn resolve(&self, api: &ApiConfig) -> Option<ResolvedOidcProvider> {
                Some(ResolvedOidcProvider {
                    provider: $provider,
                    client_id: self.client_id.clone()?,
                    client_secret: self.client_secret.clone()?,
                    redirect_uri: api.route(&oidc_callback_path($provider))?,
                    issuer: self
                        .issuer
                        .clone()
                        .or_else(|| Self::DEFAULT_ISSUER.map(str::to_owned))?,
                })
            }
        }
    };
}

oidc_provider_config!(
    /// Google sign-in credentials.
    GoogleOidcConfig,
    provider = IdentityProvider::Google,
    display = "Google",
    default_issuer = Some("https://accounts.google.com"),
    "google-client-id",
    "GOOGLE_CLIENT_ID",
    "google-client-secret",
    "GOOGLE_CLIENT_SECRET",
    "google-issuer",
    "GOOGLE_ISSUER"
);

oidc_provider_config!(
    /// Microsoft (Entra) sign-in credentials.
    ///
    /// Microsoft has **no default issuer** and must be pinned to a single tenant:
    /// `https://login.microsoftonline.com/{tenant-id}/v2.0`. The multi-tenant
    /// `common` endpoint is deliberately not a default: its discovery issuer is a
    /// `{tenantid}` template, not the concrete `iss` Entra stamps into the token
    /// (the signer's own tenant), so standard `iss` validation cannot be met with
    /// it; it also admits any tenant and personal accounts, which a deployment
    /// should opt into explicitly rather than inherit.
    MicrosoftOidcConfig,
    provider = IdentityProvider::Microsoft,
    display = "Microsoft (Entra)",
    default_issuer = None,
    "microsoft-client-id",
    "MICROSOFT_CLIENT_ID",
    "microsoft-client-secret",
    "MICROSOFT_CLIENT_SECRET",
    "microsoft-issuer",
    "MICROSOFT_ISSUER"
);

/// Deployment configuration for OIDC sign-in: one struct per supported provider.
///
/// Each provider is independently optional; a deployment enables Google, or
/// Microsoft, or both, or neither, by supplying the relevant credentials.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct OidcConfig {
    /// Google sign-in credentials.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub google: GoogleOidcConfig,
    /// Microsoft sign-in credentials.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub microsoft: MicrosoftOidcConfig,
    /// Additional frontend origins the sign-in callback may redirect to, beyond
    /// the console's own origin (always allowed), as a comma-separated list of `scheme://host[:port]` origins, each
    /// canonicalized so `https://App.Example.com:443/` matches a redirect to
    /// `https://app.example.com`.
    ///
    /// The callback returns the browser to a caller-supplied `redirectUri`; that
    /// URL must match one of these origins or the redirect is refused, so a
    /// caller cannot point the flow (which carries the minted session token) at an
    /// arbitrary attacker host. With neither these nor a console URL, no external
    /// redirect is allowed, and the callback renders a minimal in-page result.
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "oidc-allowed-redirect-origins",
            env = "OIDC_ALLOWED_REDIRECT_ORIGINS",
            value_delimiter = ',',
            value_parser = nvisy_core::parse_origin,
            num_args = 0..,
        )
    )]
    pub allowed_redirect_origins: Vec<String>,

    /// Allowed custom URL schemes the sign-in callback may deep-link to for
    /// native (desktop) app auth, as a comma-separated list of bare scheme names
    /// (e.g. `nvisy`), each lowercased.
    ///
    /// A desktop app opens the system browser to sign in and receives an API
    /// token via a custom-scheme deep-link (`nvisy://auth/callback?token=…`)
    /// rather than a cookie. A caller-supplied `redirectUri` whose scheme matches
    /// one of these is treated as a desktop flow; kept separate from the web
    /// [`allowed_redirect_origins`](Self::allowed_redirect_origins) because it is
    /// a scheme allow-list, not an origin allow-list. `http`/`https` are
    /// refused here. Empty means no desktop deep-link is allowed.
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "desktop-allowed-redirect-schemes",
            env = "DESKTOP_ALLOWED_REDIRECT_SCHEMES",
            value_delimiter = ',',
            value_parser = parse_desktop_scheme,
            num_args = 0..,
        )
    )]
    pub desktop_allowed_redirect_schemes: Vec<String>,
}

impl OidcConfig {
    /// The providers that are fully configured and therefore usable for sign-in,
    /// each returning to the `api`'s callback.
    #[must_use]
    pub fn resolved_providers(&self, api: &ApiConfig) -> Vec<ResolvedOidcProvider> {
        [self.google.resolve(api), self.microsoft.resolve(api)]
            .into_iter()
            .flatten()
            .collect()
    }
}

/// Parses a desktop deep-link scheme: a bare scheme name such as `nvisy`,
/// lowercased. `http` and `https` are web origins, never desktop schemes.
#[cfg(feature = "cli")]
fn parse_desktop_scheme(input: &str) -> Result<String, String> {
    let scheme = nvisy_core::parse_non_empty(input)?.to_ascii_lowercase();
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid {
        return Err(format!(
            "must be a bare URL scheme like nvisy, not {scheme}"
        ));
    }
    if matches!(scheme.as_str(), "http" | "https") {
        return Err(format!("{scheme} is a web origin, not a desktop scheme"));
    }
    Ok(scheme)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> ApiConfig {
        ApiConfig {
            url: Some("https://api.example.com".to_owned()),
        }
    }

    #[test]
    fn provider_resolves_only_when_all_required_values_set() {
        let config = OidcConfig {
            // Fully set -> resolves, issuer defaulted.
            google: GoogleOidcConfig {
                client_id: Some("id".to_owned()),
                client_secret: Some(Secret::new("secret".to_owned())),
                issuer: None,
            },
            // Missing secret -> unset.
            microsoft: MicrosoftOidcConfig {
                client_id: Some("id".to_owned()),
                client_secret: None,
                issuer: None,
            },
            ..Default::default()
        };

        let resolved = config.resolved_providers(&api());
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].provider, IdentityProvider::Google);
        assert_eq!(
            Some(resolved[0].issuer.as_str()),
            GoogleOidcConfig::DEFAULT_ISSUER
        );
        assert_eq!(
            resolved[0].redirect_uri,
            "https://api.example.com/auth/google/callback"
        );
        assert!(config.resolved_providers(&ApiConfig::default()).is_empty());
    }

    #[test]
    fn microsoft_requires_an_explicit_issuer() {
        // No default issuer: fully credentialed but no issuer -> unconfigured.
        let without_issuer = MicrosoftOidcConfig {
            client_id: Some("id".to_owned()),
            client_secret: Some(Secret::new("secret".to_owned())),
            issuer: None,
        };
        assert!(without_issuer.resolve(&api()).is_none());

        // Pinned to a concrete tenant -> resolves with that issuer.
        let with_issuer = MicrosoftOidcConfig {
            issuer: Some("https://login.microsoftonline.com/tenant-123/v2.0".to_owned()),
            ..without_issuer
        };
        let resolved = with_issuer.resolve(&api()).expect("configured");
        assert_eq!(
            resolved.issuer,
            "https://login.microsoftonline.com/tenant-123/v2.0"
        );
    }

    #[test]
    fn issuer_override_is_respected() {
        let config = MicrosoftOidcConfig {
            client_id: Some("id".to_owned()),
            client_secret: Some(Secret::new("secret".to_owned())),
            issuer: Some("https://login.microsoftonline.com/tenant-123/v2.0".to_owned()),
        };
        let resolved = config.resolve(&api()).expect("configured");
        assert_eq!(
            resolved.issuer,
            "https://login.microsoftonline.com/tenant-123/v2.0"
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn desktop_schemes_are_lowercased_and_web_schemes_refused() {
        assert_eq!(parse_desktop_scheme(" Nvisy "), Ok("nvisy".to_owned()));
        assert_eq!(parse_desktop_scheme("my-app"), Ok("my-app".to_owned()));
        for scheme in ["", "https", "HTTP", "nvisy://", "1app"] {
            assert!(parse_desktop_scheme(scheme).is_err(), "{scheme}");
        }
    }
}
