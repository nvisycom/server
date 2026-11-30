//! The deployment's sign-up policy.

use crate::response::{ErrorKind, Result};

/// Whether new accounts can be created.
///
/// Gates both ways an account comes into existence: password sign-up, and a
/// first OIDC sign-in whose identity matches no account. Existing accounts sign
/// in either way, and an OIDC identity still links to an existing account with
/// the same verified email.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct SignupConfig {
    /// Whether new accounts can be created, by password sign-up or by a first
    /// OIDC sign-in. Existing accounts can sign in either way
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "signup-enabled",
            env = "SIGNUP_ENABLED",
            default_value_t = true,
            action = clap::ArgAction::Set
        )
    )]
    pub enabled: bool,
}

impl Default for SignupConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl SignupConfig {
    /// Rejects account creation when sign-up is disabled.
    ///
    /// # Errors
    ///
    /// `Forbidden` if sign-up is disabled.
    pub fn ensure_enabled(self) -> Result<()> {
        if self.enabled {
            Ok(())
        } else {
            Err(ErrorKind::Forbidden.with_message("Sign-up is disabled on this server"))
        }
    }
}
