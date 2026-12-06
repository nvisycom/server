//! Deployment configuration for the cloud file-service OAuth apps.
//!
//! One [`clap::Args`]-derived struct per provider (behind the `cli` feature),
//! mirroring how `NatsConfig` and `PgConfig` are configured. [`OAuthAppsConfig`]
//! resolves these into an [`OAuthApps`] and a [`FileService`].

use nvisy_core::Secret;

use super::{FileService, OAuthApps};
use crate::oauth::OAuthApp;

/// One provider's OAuth app credentials.
///
/// Each provider gets its own struct (rather than one flattened four times)
/// because clap-derive cannot prefix a flattened struct's args, so the client
/// id / secret flags — and their `long`/`id` — are declared per provider to avoid
/// collisions when the four are flattened together.
///
/// The redirect URI is *not* here: the server exposes a single OAuth callback
/// route shared by every provider, so it is passed to
/// [`OAuthAppsConfig::build`], not configured per provider.
macro_rules! provider_app_config {
    (
        $(#[$meta:meta])*
        $name:ident,
        $provider:literal,
        $id_long:literal, $id_env:literal,
        $secret_long:literal, $secret_env:literal
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default)]
        #[cfg_attr(feature = "cli", derive(clap::Args))]
        pub struct $name {
            #[doc = concat!($provider, " OAuth app client id. Set with the client secret to enable the connector.")]
            #[cfg_attr(
                feature = "cli",
                arg(
                    id = $id_long,
                    long = $id_long,
                    env = $id_env,
                    value_parser = nvisy_core::parse_non_empty,
                    help = concat!($provider, " OAuth app client id. Set with the client secret to enable the connector."),
                )
            )]
            pub client_id: Option<String>,
            #[doc = concat!($provider, " OAuth app client secret.")]
            #[cfg_attr(
                feature = "cli",
                arg(
                    id = $secret_long,
                    long = $secret_long,
                    env = $secret_env,
                    value_parser = nvisy_core::parse_secret,
                    help = concat!($provider, " OAuth app client secret."),
                )
            )]
            pub client_secret: Option<Secret<String>>,
        }

                impl $name {
            /// The [`OAuthApp`], present only when the client id and secret are
            /// both set.
            fn to_app(&self, redirect_uri: &str) -> Option<OAuthApp> {
                Some(OAuthApp {
                    client_id: self.client_id.clone()?,
                    client_secret: self.client_secret.clone()?,
                    redirect_uri: redirect_uri.to_owned(),
                })
            }
        }
    };
}

provider_app_config!(
    /// Google Drive OAuth app credentials.
    GoogleDriveConfig,
    "Google Drive",
    "google-drive-client-id",
    "GOOGLE_DRIVE_CLIENT_ID",
    "google-drive-client-secret",
    "GOOGLE_DRIVE_CLIENT_SECRET"
);
provider_app_config!(
    /// Dropbox OAuth app credentials.
    DropboxConfig,
    "Dropbox",
    "dropbox-client-id",
    "DROPBOX_CLIENT_ID",
    "dropbox-client-secret",
    "DROPBOX_CLIENT_SECRET"
);
provider_app_config!(
    /// `OneDrive` OAuth app credentials.
    OneDriveConfig,
    "OneDrive",
    "onedrive-client-id",
    "ONEDRIVE_CLIENT_ID",
    "onedrive-client-secret",
    "ONEDRIVE_CLIENT_SECRET"
);
provider_app_config!(
    /// Box OAuth app credentials.
    BoxConfig,
    "Box",
    "box-client-id",
    "BOX_CLIENT_ID",
    "box-client-secret",
    "BOX_CLIENT_SECRET"
);

/// Deployment configuration for the cloud file-service OAuth apps: one
/// credential struct per provider. A provider whose client id and secret are not
/// both set, or built without a callback URI, is left unconfigured and cannot be
/// connected.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct OAuthAppsConfig {
    /// Google Drive OAuth app.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub google_drive: GoogleDriveConfig,
    /// Dropbox OAuth app.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub dropbox: DropboxConfig,
    /// `OneDrive` OAuth app.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub onedrive: OneDriveConfig,
    /// Box OAuth app.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub box_app: BoxConfig,
}

impl OAuthAppsConfig {
    /// Resolves this configuration into the configured [`OAuthApps`], each
    /// returning to `redirect_uri`, the callback every provider shares.
    ///
    /// Every provider is left unconfigured without a callback: no provider can
    /// complete an OAuth flow without one.
    #[must_use]
    pub fn into_apps(self, redirect_uri: Option<&str>) -> OAuthApps {
        let Some(redirect_uri) = redirect_uri else {
            // Warn when a provider is credentialed but there is no callback: that
            // configuration silently disables every connector, and a startup
            // warning surfaces the misconfiguration instead of leaving only a
            // per-request "not configured" error.
            if self.has_provider_credentials() {
                tracing::warn!(
                    "cloud file connectors are configured but have no OAuth callback URI; \
                     all connectors are disabled until the server's public URL is set",
                );
            }
            return OAuthApps::default();
        };

        OAuthApps {
            google_drive: self.google_drive.to_app(redirect_uri),
            dropbox: self.dropbox.to_app(redirect_uri),
            onedrive: self.onedrive.to_app(redirect_uri),
            box_app: self.box_app.to_app(redirect_uri),
        }
    }

    /// Whether any provider has a client id set, i.e. at least one connector is
    /// meant to be configured.
    #[must_use]
    fn has_provider_credentials(&self) -> bool {
        [
            &self.google_drive.client_id,
            &self.dropbox.client_id,
            &self.onedrive.client_id,
            &self.box_app.client_id,
        ]
        .into_iter()
        .any(Option::is_some)
    }

    /// Builds a [`FileService`] from this configuration, each provider returning
    /// to `redirect_uri`.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client cannot be built (see
    /// [`FileService::new`]).
    pub fn build(self, redirect_uri: Option<&str>) -> crate::Result<FileService> {
        FileService::new(&self.into_apps(redirect_uri))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_is_unset_when_credentials_are_missing() {
        let config = OAuthAppsConfig {
            // Both credentials set (non-empty) -> configured.
            google_drive: GoogleDriveConfig {
                client_id: Some("id".to_owned()),
                client_secret: Some(Secret::new("secret".to_owned())),
            },
            // Missing id -> unset.
            dropbox: DropboxConfig {
                client_id: None,
                client_secret: Some(Secret::new("secret".to_owned())),
            },
            // Partially set (missing secret) -> unset.
            onedrive: OneDriveConfig {
                client_id: Some("id".to_owned()),
                client_secret: None,
            },
            // All None -> unset.
            box_app: BoxConfig::default(),
        };

        let apps = config.into_apps(Some("https://example.com/callback"));
        assert!(apps.google_drive.is_some());
        assert!(apps.dropbox.is_none());
        assert!(apps.onedrive.is_none());
        assert!(apps.box_app.is_none());

        // The configured provider carries the shared redirect URI.
        assert_eq!(
            apps.google_drive.unwrap().redirect_uri,
            "https://example.com/callback"
        );
    }

    #[test]
    fn every_provider_unset_without_the_shared_redirect_uri() {
        // Credentials fully set, but no shared redirect URI -> nothing configured,
        // since no provider can complete an OAuth flow without the callback.
        let config = OAuthAppsConfig {
            google_drive: GoogleDriveConfig {
                client_id: Some("id".to_owned()),
                client_secret: Some(Secret::new("secret".to_owned())),
            },
            ..Default::default()
        };

        let apps = config.into_apps(None);
        assert!(apps.google_drive.is_none());
    }
}
