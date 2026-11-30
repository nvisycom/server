//! Authentication and authorization module.
//!
//! This module provides comprehensive authentication and authorization functionality
//! for the nvisy API, including JWT token handling, session validation, and
//! permission checking at various levels.

mod auth_state;
mod authorized;
mod jwt_claims;
mod permission;
mod session_token;

pub use self::auth_state::{AuthState, BEARER_AUTH};
pub use self::authorized::{Authorized, RequiredPermission, markers};
pub use self::jwt_claims::AuthClaims;
pub use self::permission::Permission;
pub use self::session_token::{AuthTransport, SessionToken};

/// Name of the `HttpOnly` cookie that carries the session JWT for browser
/// clients. The same JWT reaches programmatic callers as an `Authorization:
/// Bearer` token instead.
pub const SESSION_COOKIE_NAME: &str = "nvisy.session";

/// Name of the readable (non-`HttpOnly`) cookie holding the CSRF token for the
/// double-submit check. It is deliberately readable by client script so the SPA
/// can echo it back in the [`CSRF_HEADER_NAME`] header.
pub const CSRF_COOKIE_NAME: &str = "nvisy.csrf";

/// Name of the readable cookie that hints a browser is signed in, so sibling
/// sites under a shared parent domain (a marketing site's header) can tell
/// without reaching the session. It holds no secret (its value is `1`), the
/// server never reads it, and it can outlive the session it hints at, so it
/// only ever steers navigation. Set only when a domain is configured for it.
pub const SIGNED_IN_COOKIE_NAME: &str = "nvisy.signed_in";

/// Request header a cookie-authenticated client must echo the CSRF token in, for
/// the double-submit check on state-changing requests.
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";
