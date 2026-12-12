//! Host-side glue for cloud file-service connectors.
//!
//! The OAuth apps and the connect/refresh logic live in the
//! [`nvisy_file_service`] crate ([`OAuthAppsConfig`], [`FileService`]). This
//! module adds only what is host-specific: [`FileConnectorsConfig`] flattens the
//! crate's config and adds the post-authorization redirect. Writing refreshed
//! tokens back through Postgres lives in this module's `persist_oauth` sibling
//! ([`persist_refreshed_tokens`]).
//!
//! [`persist_refreshed_tokens`]: super::persist_refreshed_tokens

use nvisy_file_service::FileService;
use nvisy_file_service::client::OAuthAppsConfig;
use url::Url;

use crate::Result;
use crate::handler::CONNECTION_OAUTH_CALLBACK_PATH;
use crate::service::{ApiConfig, ConsoleConfig};

/// The placeholder in the post-auth redirect path that names the workspace.
const WORKSPACE_HANDLE: &str = "{workspaceHandle}";

/// The console page the OAuth callback returns the browser to by default.
const DEFAULT_POST_AUTH_REDIRECT_PATH: &str = "/w/{workspaceHandle}/integrations";

/// Deployment configuration for cloud file-service connectors: the crate's
/// per-provider OAuth apps plus the host-side post-auth redirect.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct FileConnectorsConfig {
    /// The per-provider OAuth app credentials.
    #[cfg_attr(feature = "cli", command(flatten))]
    pub apps: OAuthAppsConfig,

    /// The console page the OAuth callback returns the browser to once the flow
    /// finishes, as a path under the console's URL. A `{workspaceHandle}`
    /// placeholder is substituted on success, and the callback appends a
    /// `connection=success|error` query. Without a console URL the callback
    /// shows a minimal in-page result instead
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            env = "FILE_SERVICE_POST_AUTH_REDIRECT_PATH",
            default_value = DEFAULT_POST_AUTH_REDIRECT_PATH,
            value_parser = parse_post_auth_redirect_path
        )
    )]
    pub post_auth_redirect_path: String,
}

impl Default for FileConnectorsConfig {
    fn default() -> Self {
        Self {
            apps: OAuthAppsConfig::default(),
            post_auth_redirect_path: DEFAULT_POST_AUTH_REDIRECT_PATH.to_owned(),
        }
    }
}

impl FileConnectorsConfig {
    /// Builds the [`FileService`], whose providers return to the `api`'s OAuth
    /// callback, and the post-auth redirect, a page of `console`.
    ///
    /// # Errors
    ///
    /// An error if the file service's HTTP client cannot be built.
    pub fn build(
        self,
        console: &ConsoleConfig,
        api: &ApiConfig,
    ) -> Result<(FileService, FileServiceRedirect)> {
        let callback = api.route(CONNECTION_OAUTH_CALLBACK_PATH);
        Ok((
            self.apps.build(callback.as_deref())?,
            FileServiceRedirect {
                console: console.clone(),
                path: self.post_auth_redirect_path,
            },
        ))
    }
}

/// Where the cloud file OAuth callback returns the browser when the flow
/// finishes: a page of the console, extracted from the state by the callback.
#[derive(Debug, Clone, Default)]
pub struct FileServiceRedirect {
    console: ConsoleConfig,
    path: String,
}

impl FileServiceRedirect {
    /// The console page for a flow in the workspace `workspace_handle`, when the
    /// console's URL is set. Without the workspace, a path that names it
    /// cannot be built, so the console's own URL is used instead.
    #[must_use]
    pub fn target(&self, workspace_handle: Option<&str>) -> Option<Url> {
        let target = match workspace_handle {
            Some(handle) => self
                .console
                .page(&self.path.replace(WORKSPACE_HANDLE, handle)),
            None if self.path.contains(WORKSPACE_HANDLE) => self.console.url().map(str::to_owned),
            None => self.console.page(&self.path),
        };
        // The console's URL and the path are each checked when the config is
        // parsed, so a target that does not parse is a bug, not a deployment's
        // misconfiguration.
        target.and_then(|target| Url::parse(&target).ok())
    }
}

/// Parses the post-auth redirect path: it starts with `/`, and forms a valid URL
/// under any console once its `{workspaceHandle}` placeholder is filled.
#[cfg(feature = "cli")]
fn parse_post_auth_redirect_path(input: &str) -> std::result::Result<String, String> {
    let path = nvisy_core::parse_non_empty(input)?;
    if !path.starts_with('/') || path.starts_with("//") {
        return Err("must be a path starting with a single `/`".to_owned());
    }
    let sample = path.replace(WORKSPACE_HANDLE, "workspace");
    url::Url::parse(&format!("https://console.example{sample}"))
        .map(|_| path)
        .map_err(|err| format!("must be a URL path: {err}"))
}

#[cfg(test)]
mod tests {
    use url::Url;

    use super::{DEFAULT_POST_AUTH_REDIRECT_PATH, FileServiceRedirect};
    use crate::service::ConsoleConfig;

    fn url(url: &str) -> Url {
        Url::parse(url).unwrap()
    }

    fn redirect(console: Option<&str>, path: &str) -> FileServiceRedirect {
        FileServiceRedirect {
            console: ConsoleConfig {
                url: console.map(str::to_owned),
            },
            path: path.to_owned(),
        }
    }

    #[test]
    fn the_workspace_page_sits_under_the_console() {
        let default = redirect(Some("https://app.example"), DEFAULT_POST_AUTH_REDIRECT_PATH);
        assert_eq!(
            default.target(Some("acme")),
            Some(url("https://app.example/w/acme/integrations"))
        );
        assert_eq!(
            redirect(
                Some("https://example.com/console/"),
                DEFAULT_POST_AUTH_REDIRECT_PATH
            )
            .target(Some("acme")),
            Some(url("https://example.com/console/w/acme/integrations"))
        );
    }

    #[test]
    fn without_the_workspace_the_console_itself_is_the_target() {
        assert_eq!(
            redirect(Some("https://app.example"), DEFAULT_POST_AUTH_REDIRECT_PATH).target(None),
            Some(url("https://app.example"))
        );
        assert_eq!(
            redirect(Some("https://app.example"), "/integrations").target(None),
            Some(url("https://app.example/integrations"))
        );
    }

    #[test]
    fn without_a_console_there_is_no_target() {
        assert_eq!(
            redirect(None, DEFAULT_POST_AUTH_REDIRECT_PATH).target(Some("acme")),
            None
        );
    }

    #[cfg(feature = "cli")]
    #[test]
    fn redirect_is_a_path() {
        use super::parse_post_auth_redirect_path;

        assert!(parse_post_auth_redirect_path(DEFAULT_POST_AUTH_REDIRECT_PATH).is_ok());
        assert!(parse_post_auth_redirect_path("/integrations?tab=files").is_ok());
        assert!(parse_post_auth_redirect_path("https://app.example/integrations").is_err());
        assert!(parse_post_auth_redirect_path("//evil.example/integrations").is_err());
        assert!(parse_post_auth_redirect_path("integrations").is_err());
    }
}
