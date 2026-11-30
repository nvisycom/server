//! HTTP error handling with builder pattern for dynamic error responses.
//!
//! This module provides comprehensive HTTP error handling with a builder pattern
//! that allows for dynamic error messages and resource-specific context.

use std::borrow::Cow;
use std::fmt;

use aide::OperationOutput;
use aide::generate::GenContext;
use aide::openapi::Operation;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use strum::EnumIter;

use super::ErrorResponse;

/// Tracing target for request errors.
const TRACING_TARGET: &str = "nvisy_server::response::error";

/// A resource a request addressed, named in its not-found message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum Resource {
    /// An account.
    Account,
    /// An account API token.
    #[strum(to_string = "API token")]
    ApiToken,
    /// An account or workspace avatar version.
    Avatar,
    /// A workspace connection.
    Connection,
    /// A connection sync run.
    #[strum(to_string = "Connection sync")]
    ConnectionSync,
    /// A detection.
    Detection,
    /// A document.
    Document,
    /// A workspace invitation.
    #[strum(to_string = "Invitation")]
    Invite,
    /// A workspace membership.
    #[strum(to_string = "Workspace member")]
    Member,
    /// A notification.
    Notification,
    /// A policy.
    Policy,
    /// A policy version.
    #[strum(to_string = "Policy version")]
    PolicyVersion,
    /// A provider.
    Provider,
    /// A redaction.
    Redaction,
    /// A review.
    Review,
    /// A review comment.
    #[strum(to_string = "Review comment")]
    ReviewComment,
    /// A webhook.
    Webhook,
    /// A workspace.
    Workspace,
}

/// The error type for HTTP handlers in the server.
///
/// This error type provides a comprehensive way to handle HTTP errors with proper
/// status codes, messages, and optional context information.
#[derive(Clone)]
#[must_use = "errors do nothing unless serialized"]
pub struct Error {
    /// The error category, which determines the HTTP status and default message.
    pub kind: ErrorKind,
    /// Debugging context appended to the response, if any.
    pub context: Option<Cow<'static, str>>,
    /// A custom user-facing message overriding the kind's default, if any.
    pub message: Option<Cow<'static, str>>,
}

impl Error {
    /// Creates a new [`Error`] with the specified kind.
    #[inline]
    pub fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            context: None,
            message: None,
        }
    }

    /// Creates a [`NotFound`](ErrorKind::NotFound) error for the given resource.
    pub fn not_found(resource: Resource) -> Self {
        Self::new(ErrorKind::NotFound).with_message(format!("{resource} not found"))
    }

    /// Creates the [`Conflict`](ErrorKind::Conflict) raised when a document's
    /// bytes are gone before the detection or redaction that needs them: released
    /// on retention, or the document deleted.
    pub fn document_content_gone() -> Self {
        Self::new(ErrorKind::Conflict).with_message("The document's content is no longer available")
    }
}

impl Error {
    /// Attaches context information to the error.
    ///
    /// Context provides additional information about what went wrong,
    /// which will be included in the error response for debugging.
    #[inline]
    pub fn with_context(self, context: impl Into<Cow<'static, str>>) -> Self {
        Self {
            context: Some(context.into()),
            ..self
        }
    }

    /// Sets a custom user-friendly message for the error.
    #[inline]
    pub fn with_message(self, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            message: Some(message.into()),
            ..self
        }
    }

    /// Returns the error kind.
    ///
    /// A convenience over the public [`kind`](Self::kind) field for the common
    /// `error.kind() == ErrorKind::X` check, returning it by copy from `&self`.
    #[inline]
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
}

impl Default for Error {
    #[inline]
    fn default() -> Self {
        Self {
            kind: ErrorKind::default(),
            context: None,
            message: None,
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let response = self.kind.response();

        let mut debug_struct = f.debug_struct("Error");
        debug_struct
            .field("kind", &self.kind)
            .field("name", &response.name)
            .field("status", &response.status)
            .field("message", &response.message);

        if let Some(ref context) = self.context {
            debug_struct.field("context", context);
        }

        if let Some(ref message) = self.message {
            debug_struct.field("custom_message", message);
        }

        debug_struct.finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let response = self.kind.response();
        let message = self.message.as_deref().unwrap_or("Unknown error");

        write!(f, "{} ({}): {}", response.name, response.status, message)?;

        if let Some(ref context) = self.context {
            write!(f, " - {context}")?;
        }

        Ok(())
    }
}

impl std::error::Error for Error {}

impl IntoResponse for Error {
    /// The one place a request error is logged: at `error` for a server fault,
    /// at `debug` for a client error (expected, and the client is told).
    fn into_response(self) -> Response {
        let status = self.kind.status_code();
        if status.is_server_error() {
            tracing::error!(
                target: TRACING_TARGET,
                %status,
                kind = ?self.kind,
                message = self.message.as_deref(),
                context = self.context.as_deref(),
                "Request failed",
            );
        } else {
            tracing::debug!(
                target: TRACING_TARGET,
                %status,
                kind = ?self.kind,
                message = self.message.as_deref(),
                context = self.context.as_deref(),
                "Request rejected",
            );
        }

        // The kind supplies the defaults (name, status, and fallback message);
        // this error's own fields override the message and add the per-occurrence
        // context.
        let defaults = self.kind.response();
        ErrorResponse {
            name: defaults.name,
            message: self.message.unwrap_or(defaults.message),
            context: self.context,
            status: defaults.status,
        }
        .into_response()
    }
}

impl From<ErrorKind> for Error {
    #[inline]
    fn from(kind: ErrorKind) -> Self {
        Self::new(kind)
    }
}

/// A specialized [`Result`] type for HTTP operations.
///
/// This is the standard result type used throughout the nvisy server
/// for operations that can fail with an HTTP error.
///
/// [`Result`]: std::result::Result
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Comprehensive enumeration of all possible HTTP error kinds.
///
/// Each variant corresponds to a specific HTTP status code and error scenario.
/// The variants are organized by HTTP status code family.
#[must_use = "error kinds do nothing unless used to create errors"]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, EnumIter)]
pub enum ErrorKind {
    // 4xx Client Errors
    /// 400 Bad Request - Missing required path parameter
    MissingPathParam,
    /// 400 Bad Request - Invalid request data
    BadRequest,
    /// 401 Unauthorized - Missing authentication token
    MissingAuthToken,
    /// 401 Unauthorized - Malformed authentication token
    MalformedAuthToken,
    /// 401 Unauthorized - Invalid credentials
    Unauthorized,
    /// 403 Forbidden - Access denied
    Forbidden,
    /// 404 Not Found - Resource not found
    NotFound,
    /// 409 Conflict - Conflicting resource state
    Conflict,
    /// 413 Payload Too Large - Request body exceeds the allowed size
    PayloadTooLarge,
    /// 415 Unsupported Media Type - The request body is not in a supported format
    UnsupportedMediaType,
    /// 429 Too Many Requests - Rate limit exceeded
    TooManyRequests,

    // 5xx Server Errors
    /// 500 Internal Server Error - Unexpected server error
    #[default]
    InternalServerError,
    /// 501 Not Implemented - Feature not yet implemented
    NotImplemented,
    /// 503 Service Unavailable - The server is temporarily overloaded
    ServiceUnavailable,
}

impl ErrorKind {
    /// Converts this error kind into a full [`Error`].
    #[inline]
    pub fn into_error(self) -> Error {
        Error::new(self)
    }

    /// Creates an [`Error`] with the specified context.
    ///
    /// This is a convenience method for creating contextual errors.
    #[inline]
    pub fn with_context(self, context: impl Into<Cow<'static, str>>) -> Error {
        Error::new(self).with_context(context)
    }

    /// Creates an [`Error`] with the specified message.
    ///
    /// This is a convenience method for creating errors with custom messages.
    #[inline]
    pub fn with_message(self, message: impl Into<Cow<'static, str>>) -> Error {
        Error::new(self).with_message(message)
    }

    /// Returns the default [`ErrorResponse`] for this kind: its machine-readable
    /// name, HTTP status, and default user-facing message.
    ///
    /// This match is the single source of truth for each variant's wire
    /// metadata — a new variant is described in exactly one place — and
    /// [`status_code`](Self::status_code) reads its status from here.
    #[inline]
    pub const fn response(self) -> ErrorResponse<'static> {
        match self {
            Self::MissingPathParam => ErrorResponse::new(
                "missing_path_param",
                "Missing path parameter",
                StatusCode::BAD_REQUEST,
            ),
            Self::BadRequest => ErrorResponse::new(
                "bad_request",
                "Invalid request data",
                StatusCode::BAD_REQUEST,
            ),
            Self::MissingAuthToken => ErrorResponse::new(
                "missing_auth_token",
                "Missing auth token",
                StatusCode::UNAUTHORIZED,
            ),
            Self::MalformedAuthToken => ErrorResponse::new(
                "malformed_auth_token",
                "Malformed auth token",
                StatusCode::UNAUTHORIZED,
            ),
            Self::Unauthorized => ErrorResponse::new(
                "unauthorized",
                "Invalid credentials",
                StatusCode::UNAUTHORIZED,
            ),
            Self::Forbidden => {
                ErrorResponse::new("forbidden", "Resource access denied", StatusCode::FORBIDDEN)
            }
            Self::NotFound => {
                ErrorResponse::new("not_found", "Resource not found", StatusCode::NOT_FOUND)
            }
            Self::Conflict => {
                ErrorResponse::new("conflict", "Resource state conflict", StatusCode::CONFLICT)
            }
            Self::PayloadTooLarge => ErrorResponse::new(
                "payload_too_large",
                "Payload too large",
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            Self::UnsupportedMediaType => ErrorResponse::new(
                "unsupported_media_type",
                "Unsupported media type",
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ),
            Self::TooManyRequests => ErrorResponse::new(
                "too_many_requests",
                "Rate limit exceeded",
                StatusCode::TOO_MANY_REQUESTS,
            ),
            Self::InternalServerError => ErrorResponse::new(
                "internal_server_error",
                "Internal server error",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            Self::NotImplemented => ErrorResponse::new(
                "not_implemented",
                "Not implemented",
                StatusCode::NOT_IMPLEMENTED,
            ),
            Self::ServiceUnavailable => ErrorResponse::new(
                "service_unavailable",
                "Service unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        }
    }

    /// Returns the HTTP status code for this error kind.
    #[inline]
    #[must_use]
    pub fn status_code(self) -> StatusCode {
        self.response().status
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.response().name.as_ref())
    }
}

impl IntoResponse for ErrorKind {
    #[inline]
    fn into_response(self) -> Response {
        Error::new(self).into_response()
    }
}

impl OperationOutput for Error {
    type Inner = ErrorResponse<'static>;

    fn operation_response(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Option<aide::openapi::Response> {
        axum::Json::<ErrorResponse<'static>>::operation_response(ctx, operation)
    }

    fn inferred_responses(
        _ctx: &mut GenContext,
        _operation: &mut Operation,
    ) -> Vec<(Option<aide::openapi::StatusCode>, aide::openapi::Response)> {
        // Return empty vec to prevent aide from adding a default 200 response.
        // Error responses should be explicitly documented via TransformOperation.
        Vec::new()
    }
}

/// The `OpenAPI` responses an extractor rejects with, one per status `code`, each
/// documented with the [`ErrorResponse`] body every error carries. Returned
/// from an extractor's `inferred_early_responses`, so a handler's docs list
/// only what its body adds.
pub fn error_responses(
    ctx: &mut GenContext,
    operation: &mut Operation,
    codes: &[u16],
) -> Vec<(Option<aide::openapi::StatusCode>, aide::openapi::Response)> {
    let Some(response) = Error::operation_response(ctx, operation) else {
        return Vec::new();
    };
    codes
        .iter()
        .map(|&code| {
            let description = StatusCode::from_u16(code)
                .ok()
                .and_then(|status| status.canonical_reason())
                .unwrap_or("Error")
                .to_owned();
            let response = aide::openapi::Response {
                description,
                ..response.clone()
            };
            (Some(aide::openapi::StatusCode::Code(code)), response)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_http_error() {
        let error = Error::default();
        assert_eq!(error.kind(), ErrorKind::InternalServerError);
        let _ = error.into_response();
    }

    #[test]
    fn error_from_kind() {
        let error = Error::new(ErrorKind::NotFound);
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let _ = error.into_response();
    }

    #[test]
    fn error_with_context() {
        let error = ErrorKind::BadRequest.with_context("Invalid format");
        assert_eq!(error.context.as_deref(), Some("Invalid format"));
        let _ = error.into_response();
    }

    #[test]
    fn error_with_message() {
        let error = ErrorKind::NotFound.with_message("Custom not found message");
        assert_eq!(error.message.as_deref(), Some("Custom not found message"));
        let _ = error.into_response();
    }

    #[test]
    fn error_builder_chaining() {
        let error = ErrorKind::NotFound
            .with_message("Document not found")
            .with_context("ID: 123");

        assert_eq!(error.kind, ErrorKind::NotFound);
        assert_eq!(error.message.as_deref(), Some("Document not found"));
        assert_eq!(error.context.as_deref(), Some("ID: 123"));
    }

    #[test]
    fn std_fmt_display() {
        let error = ErrorKind::NotFound
            .with_message("Resource not found")
            .with_context("ID: 123");

        let display = format!("{error}");
        assert!(display.contains("not_found"));
        assert!(display.contains("404"));
        assert!(display.contains("Resource not found"));
        assert!(display.contains("ID: 123"));
    }

    #[test]
    fn std_fmt_debug() {
        let error = ErrorKind::Forbidden
            .with_message("Access denied")
            .with_context("User lacks permissions");

        let debug = format!("{error:?}");
        assert!(debug.contains("Forbidden"));
        assert!(debug.contains("Access denied"));
    }

    #[test]
    fn std_error_trait() {
        let error = Error::new(ErrorKind::BadRequest);
        let _: &dyn std::error::Error = &error;
    }

    #[test]
    fn every_error_kind_has_a_client_or_server_response() {
        use strum::IntoEnumIterator;

        // Iterating the variants (rather than a hand-kept list) means a newly
        // added `ErrorKind` is covered here automatically.
        for kind in ErrorKind::iter() {
            let response = kind.response();
            assert!(!response.name.is_empty(), "{kind:?} has an empty name");
            assert!(
                response.status.as_u16() >= 400,
                "{kind:?} maps to a non-error status"
            );
            let _ = kind.into_response();
        }
    }
}
