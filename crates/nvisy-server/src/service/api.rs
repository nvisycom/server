//! Where the deployment's API is served.

/// The deployment's API, as a browser reaches it: where an OAuth provider
/// returns the browser once someone signs in or connects a cloud file service.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ApiConfig {
    /// The public URL of this API, such as `https://api.example.com`. Each OAuth
    /// callback URL registered with a provider is built from it:
    /// `/auth/google/callback` and `/auth/microsoft/callback` for sign-in, and
    /// `/connections/oauth/callback` for cloud file connections. Absent means
    /// no OAuth provider is enabled
    #[cfg_attr(
        feature = "cli",
        arg(id = "api-url", long = "api-url", env = "API_URL", value_parser = nvisy_core::parse_base_url)
    )]
    pub url: Option<String>,
}

impl ApiConfig {
    /// The API's URL, without a trailing slash, when one is set.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref().map(|url| url.trim_end_matches('/'))
    }

    /// The API's route at `path`, which starts with `/`, when the API's URL is
    /// set.
    #[must_use]
    pub fn route(&self, path: &str) -> Option<String> {
        self.url().map(|url| format!("{url}{path}"))
    }
}

#[cfg(test)]
mod tests {
    use super::ApiConfig;

    #[test]
    fn a_route_sits_under_the_api() {
        let api = ApiConfig {
            url: Some("https://example.com/api/".to_owned()),
        };
        assert_eq!(
            api.route("/auth/google/callback"),
            Some("https://example.com/api/auth/google/callback".to_owned())
        );
        assert_eq!(ApiConfig::default().route("/auth/google/callback"), None);
    }
}
