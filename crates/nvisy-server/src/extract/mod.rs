//! Request extractors with improved error handling and validation.
//!
//! This module provides a comprehensive suite of custom Axum extractors that enhance
//! the default functionality with better error messages, validation, logging, and
//! type safety. All extractors are designed to be drop-in replacements for their
//! standard Axum counterparts while providing additional features.

mod auth;
mod avatar_upload;
mod idempotency_key;
mod optional_body;
mod reject;
mod security_context;
mod valid;
mod workspace_context;

pub use crate::extract::auth::{
    AuthClaims, AuthState, AuthTransport, Authorized, BEARER_AUTH, CSRF_COOKIE_NAME,
    CSRF_HEADER_NAME, Permission, RequiredPermission, SESSION_COOKIE_NAME, SIGNED_IN_COOKIE_NAME,
    SessionToken, markers,
};
pub use crate::extract::avatar_upload::AvatarUpload;
pub use crate::extract::idempotency_key::IdempotencyKey;
pub use crate::extract::optional_body::OptionalBody;
pub use crate::extract::reject::{Json, Multipart, Path, Query};
pub use crate::extract::security_context::SecurityContext;
pub use crate::extract::valid::{ValidateJson, normalize, validators};
pub use crate::extract::workspace_context::WorkspaceContext;
