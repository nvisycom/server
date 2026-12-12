//! Where the deployment's web console lives.

use url::Url;

/// The deployment's web console: where the links someone else opens lead.
///
/// The console builds links for other people to open in a browser: a
/// certificate's verification page, an invite, the page the desktop app opens
/// to sign in. The API and the console are usually served from different
/// origins, so only the server can say where the console is.
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ConsoleConfig {
    /// The public URL of the web console, such as `https://app.example.com`.
    /// Reported by the auth capabilities as `consoleUrl`, and linked from each
    /// certificate's QR code. Absent means clients need the console's URL from
    /// elsewhere, and certificates carry no link
    #[cfg_attr(
        feature = "cli",
        arg(id = "console-url", long = "console-url", env = "CONSOLE_URL", value_parser = nvisy_core::parse_base_url)
    )]
    pub url: Option<String>,
}

impl ConsoleConfig {
    /// The console's URL, without a trailing slash, when one is set.
    #[must_use]
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref().map(|url| url.trim_end_matches('/'))
    }

    /// The console's origin (`scheme://host[:port]`, lowercase), when the
    /// console's URL is set. CORS and the sign-in redirect always allow it.
    #[must_use]
    pub fn origin(&self) -> Option<String> {
        let url = Url::parse(self.url()?).ok()?;
        Some(url.origin().ascii_serialization().to_ascii_lowercase())
    }

    /// The console's page at `path`, which starts with `/`, when the console's
    /// URL is set.
    #[must_use]
    pub fn page(&self, path: &str) -> Option<String> {
        self.url().map(|url| format!("{url}{path}"))
    }

    /// The console's page that verifies the certificate `reference`, when the
    /// console's URL is set.
    #[must_use]
    pub fn verify_url(&self, reference: &str) -> Option<String> {
        self.page(&format!("/verify/{reference}"))
    }
}

#[cfg(test)]
mod tests {
    use super::ConsoleConfig;

    fn console(url: &str) -> ConsoleConfig {
        ConsoleConfig {
            url: Some(url.to_owned()),
        }
    }

    #[test]
    fn the_url_is_reported_without_a_trailing_slash() {
        assert_eq!(
            console("https://app.example.com").url(),
            Some("https://app.example.com")
        );
        assert_eq!(
            console("https://example.com/console/").url(),
            Some("https://example.com/console")
        );
    }

    #[test]
    fn the_origin_drops_the_path_and_default_port() {
        assert_eq!(
            console("HTTPS://App.Example.com:443/console/").origin(),
            Some("https://app.example.com".to_owned())
        );
        assert_eq!(ConsoleConfig::default().origin(), None);
    }

    #[test]
    fn the_verify_page_sits_under_the_console() {
        assert_eq!(
            console("https://example.com/console").verify_url("CERT-48210375"),
            Some("https://example.com/console/verify/CERT-48210375".to_owned())
        );
        assert_eq!(ConsoleConfig::default().verify_url("CERT-48210375"), None);
    }
}
