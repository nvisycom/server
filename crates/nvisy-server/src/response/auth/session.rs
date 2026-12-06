//! Browser-session cookie emission for cookie-transport (browser) clients.
//!
//! A browser signs in and receives the session JWT in an `HttpOnly` cookie
//! ([`SESSION_COOKIE_NAME`]) rather than in the response body, so the token is
//! never exposed to page script. Alongside it, a readable CSRF token cookie
//! ([`CSRF_COOKIE_NAME`]) is set for the double-submit check enforced on
//! state-changing requests. When a domain is configured for it, a readable
//! [`SIGNED_IN_COOKIE_NAME`] hint is set across that domain too, so a sibling
//! site can tell the browser is signed in.
//!
//! [`CookieConfig`] is the deployment policy.
//! [`WebSession`] emits the cookies for a freshly minted session, and
//! [`ClearedSession`] emits the pair that clears them on sign-out. Programmatic
//! (API / SDK) callers do not use cookies — they receive the JWT in the response
//! body and send it as an `Authorization: Bearer` header — so these types are
//! used only on the cookie-transport paths (browser login/signup, the OIDC
//! callback, and logout).
//!
//! [`SESSION_COOKIE_NAME`]: crate::extract::SESSION_COOKIE_NAME
//! [`CSRF_COOKIE_NAME`]: crate::extract::CSRF_COOKIE_NAME
//! [`SIGNED_IN_COOKIE_NAME`]: crate::extract::SIGNED_IN_COOKIE_NAME

use aide::OperationOutput;
use aide::generate::GenContext;
use aide::openapi::Operation;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum_extra::extract::CookieJar;
use axum_extra::extract::cookie::{Cookie, SameSite};
use base64::Engine;
use nvisy_postgres::types::session;

use crate::extract::{CSRF_COOKIE_NAME, SESSION_COOKIE_NAME, SIGNED_IN_COOKIE_NAME};

/// Session-cookie policy: the deployment-dependent attributes applied to the
/// session cookies.
///
/// [`secure`](Self::secure) is `true` by default and in production: a `Secure`
/// cookie is only sent over HTTPS, which is required for a bearer credential. It
/// must be set to `false` for local development served over plain HTTP, where
/// browsers silently drop `Secure` cookies and the session would never be set.
///
/// [`signed_in_domain`](Self::signed_in_domain) turns on the signed-in hint
/// cookie. The session and CSRF cookies stay on the API's own host either way.
///
/// This is pure policy; the cookies themselves are built by [`WebSession`] and
/// [`ClearedSession`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct CookieConfig {
    /// Whether session cookies carry the `Secure` attribute (HTTPS-only).
    ///
    /// Keep `true` in production. Set `false` only for local HTTP development, or
    /// the browser will not store the cookie.
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "cookie-secure",
            env = "COOKIE_SECURE",
            default_value_t = true,
            action = clap::ArgAction::Set
        )
    )]
    pub secure: bool,

    /// The domain the signed-in hint cookie is set for (e.g. `nvisy.com`), so
    /// every site under it can read it. Unset, the hint is not set.
    ///
    /// It must be the API's own host or a parent of it, or the browser drops
    /// the cookie. Only the hint is widened: the session and CSRF cookies are
    /// never shared with sibling sites.
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "signed-in-cookie-domain",
            env = "SIGNED_IN_COOKIE_DOMAIN",
            value_parser = parse_cookie_domain
        )
    )]
    pub signed_in_domain: Option<String>,
}

impl Default for CookieConfig {
    fn default() -> Self {
        // Production-safe default: `Secure` on. Dev over HTTP opts out explicitly.
        Self {
            secure: true,
            signed_in_domain: None,
        }
    }
}

/// Parses a cookie domain: a bare host name such as `nvisy.com`, lowercased,
/// without a scheme, port, or path.
#[cfg(feature = "cli")]
fn parse_cookie_domain(input: &str) -> Result<String, String> {
    let domain = nvisy_core::parse_non_empty(input)?.to_ascii_lowercase();
    let valid = domain
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if !valid {
        return Err(format!(
            "must be a bare host name like nvisy.com, not {domain}"
        ));
    }
    Ok(domain)
}

impl CookieConfig {
    /// Adds the signed-in hint to `jar` when a domain is configured for it: set
    /// to `1` for `max_age`, or cleared by a zero `max_age`. Readable by script,
    /// since sibling sites read it; it holds no secret.
    fn with_signed_in_hint(&self, jar: CookieJar, max_age: time::Duration) -> CookieJar {
        let Some(domain) = self.signed_in_domain.as_deref() else {
            return jar;
        };
        let value = if max_age.is_zero() { "" } else { "1" };
        let mut hint = cookie(
            SIGNED_IN_COOKIE_NAME,
            value.to_owned(),
            false,
            self.secure,
            max_age,
        );
        hint.set_domain(domain.to_owned());
        jar.add(hint)
    }
}

/// The maximum age applied to session/CSRF cookies: the session's absolute cap.
/// The idle bound is enforced server-side against the session row, so the cookie
/// itself only needs to survive up to the hard age limit.
fn cookie_max_age() -> time::Duration {
    time::Duration::seconds(session::MAX_AGE_SECS)
}

/// Builds a session-scoped cookie: `SameSite=Lax`, the whole site, `Secure` per
/// deployment. The session cookie is `HttpOnly`; the CSRF cookie deliberately is
/// not — the SPA reads it and echoes it in the CSRF header, and it is only
/// meaningful paired with the `HttpOnly` session cookie an attacker cannot read
/// or set cross-site. A zero `max_age` clears the cookie.
fn cookie(
    name: &'static str,
    value: String,
    http_only: bool,
    secure: bool,
    max_age: time::Duration,
) -> Cookie<'static> {
    Cookie::build((name, value))
        .http_only(http_only)
        .secure(secure)
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(max_age)
        .build()
}

/// Generates an unguessable CSRF token: URL-safe base64 of 32 CSPRNG bytes.
///
/// The value is a bearer-grade random string, so its bytes come from a
/// cryptographically secure RNG (`rand::rng()`), never a fast non-crypto one.
fn generate_csrf_token() -> String {
    use rand::Rng;

    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A freshly minted browser session, ready to be delivered as `Set-Cookie`.
///
/// Carries the session JWT and the deployment [`CookieConfig`]. It renders either
/// as a bare `204` sign-in response (via [`IntoResponse`]) or as a jar of cookies
/// to attach to another response (the OIDC callback attaches it to a redirect).
/// The token is delivered only in the `HttpOnly` cookie, never in a body.
#[must_use]
pub struct WebSession {
    jwt: String,
    config: CookieConfig,
}

impl WebSession {
    /// Wraps a minted session JWT with the cookie policy that will deliver it.
    #[inline]
    pub fn new(jwt: String, config: CookieConfig) -> Self {
        Self { jwt, config }
    }

    /// The session and CSRF cookies (and the signed-in hint, when configured)
    /// as a jar, to attach to a caller-built response — used by the OIDC
    /// callback, which sets them on a redirect.
    pub fn into_jar(self) -> CookieJar {
        let jar = CookieJar::new()
            .add(cookie(
                SESSION_COOKIE_NAME,
                self.jwt,
                true,
                self.config.secure,
                cookie_max_age(),
            ))
            .add(cookie(
                CSRF_COOKIE_NAME,
                generate_csrf_token(),
                false,
                self.config.secure,
                cookie_max_age(),
            ));
        self.config.with_signed_in_hint(jar, cookie_max_age())
    }
}

impl IntoResponse for WebSession {
    /// A `204 No Content` sign-in response that sets the session and CSRF cookies.
    fn into_response(self) -> Response {
        (StatusCode::NO_CONTENT, self.into_jar()).into_response()
    }
}

impl OperationOutput for WebSession {
    type Inner = ();

    fn operation_response(
        _ctx: &mut GenContext,
        _operation: &mut Operation,
    ) -> Option<aide::openapi::Response> {
        // The sign-in response carries no body (204 + Set-Cookie); the concrete
        // responses are documented on each operation via TransformOperation.
        None
    }

    fn inferred_responses(
        _ctx: &mut GenContext,
        _operation: &mut Operation,
    ) -> Vec<(Option<aide::openapi::StatusCode>, aide::openapi::Response)> {
        // Prevent aide from inferring a default 200; the 204 is documented explicitly.
        Vec::new()
    }
}

/// The cookies that clear a browser session on sign-out: the session and CSRF
/// cookies (and the signed-in hint, when configured) emptied and immediately
/// expired.
///
/// Logout performs token revocation and returns its own status, so this exposes
/// only [`into_jar`](Self::into_jar) (attached to that response) rather than an
/// [`IntoResponse`] of its own.
#[must_use]
pub struct ClearedSession {
    config: CookieConfig,
}

impl ClearedSession {
    /// A clearing effect under the given cookie policy.
    #[inline]
    pub fn new(config: CookieConfig) -> Self {
        Self { config }
    }

    /// The clearing session and CSRF cookies (and the signed-in hint, when
    /// configured) as a jar.
    pub fn into_jar(self) -> CookieJar {
        let jar = CookieJar::new()
            .add(cookie(
                SESSION_COOKIE_NAME,
                String::new(),
                true,
                self.config.secure,
                time::Duration::ZERO,
            ))
            .add(cookie(
                CSRF_COOKIE_NAME,
                String::new(),
                false,
                self.config.secure,
                time::Duration::ZERO,
            ));
        self.config.with_signed_in_hint(jar, time::Duration::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::{ClearedSession, CookieConfig, WebSession};
    use crate::extract::{CSRF_COOKIE_NAME, SESSION_COOKIE_NAME, SIGNED_IN_COOKIE_NAME};

    fn config(signed_in_domain: Option<&str>) -> CookieConfig {
        CookieConfig {
            signed_in_domain: signed_in_domain.map(str::to_owned),
            ..CookieConfig::default()
        }
    }

    #[test]
    fn the_hint_is_set_for_the_configured_domain_only() {
        let jar = WebSession::new("jwt".to_owned(), config(Some("nvisy.com"))).into_jar();

        let hint = jar.get(SIGNED_IN_COOKIE_NAME).expect("the hint is set");
        assert_eq!(hint.value(), "1");
        assert_eq!(hint.domain(), Some("nvisy.com"));
        assert_eq!(hint.http_only(), Some(false));
        for name in [SESSION_COOKIE_NAME, CSRF_COOKIE_NAME] {
            let cookie = jar.get(name).expect("the session cookies are set");
            assert_eq!(cookie.domain(), None, "{name} stays on the API host");
        }
    }

    #[cfg(feature = "cli")]
    #[test]
    fn a_cookie_domain_is_a_bare_host_name() {
        assert_eq!(
            super::parse_cookie_domain(" Nvisy.com "),
            Ok("nvisy.com".to_owned())
        );
        assert!(super::parse_cookie_domain("https://nvisy.com").is_err());
        assert!(super::parse_cookie_domain("nvisy.com:443").is_err());
        assert!(super::parse_cookie_domain("").is_err());
    }

    #[test]
    fn without_a_domain_there_is_no_hint() {
        let jar = WebSession::new("jwt".to_owned(), config(None)).into_jar();
        assert!(jar.get(SIGNED_IN_COOKIE_NAME).is_none());

        let jar = ClearedSession::new(config(None)).into_jar();
        assert!(jar.get(SIGNED_IN_COOKIE_NAME).is_none());
    }

    #[test]
    fn sign_out_clears_the_hint_on_its_domain() {
        let jar = ClearedSession::new(config(Some("nvisy.com"))).into_jar();

        let hint = jar.get(SIGNED_IN_COOKIE_NAME).expect("the hint is cleared");
        assert_eq!(hint.value(), "");
        assert_eq!(hint.domain(), Some("nvisy.com"));
        assert_eq!(hint.max_age(), Some(time::Duration::ZERO));
    }
}
