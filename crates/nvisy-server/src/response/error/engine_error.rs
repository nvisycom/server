//! Redaction-engine error to HTTP error conversion.
//!
//! Maps `elide_runtime::elide::Error` onto an HTTP error by its kind. Two kinds are
//! caller errors: `MalformedInput` is a bad document the caller supplied, and
//! `Configuration` is an incoherent request or policy set (e.g. policies that can
//! detect but never redact, or a reviewer override naming an off-pipeline
//! policy). Every other kind — including `CapabilityUnavailable` (a codec or
//! renderer the build does not ship) — is a server-side processing fault. The
//! engine's own message travels along as context.

use elide_runtime::elide::ErrorKind as EngineErrorKind;
use elide_runtime::review::EditError;

use super::http_error::{Error as HttpError, ErrorKind};

impl From<elide_runtime::elide::Error> for HttpError {
    fn from(error: elide_runtime::elide::Error) -> Self {
        match error.kind() {
            EngineErrorKind::MalformedInput => ErrorKind::BadRequest
                .with_message("Document could not be processed")
                .with_context(error.to_string()),
            EngineErrorKind::Configuration => ErrorKind::BadRequest
                .with_message("The pipeline's policies cannot process this request")
                .with_context(error.to_string()),
            _ => ErrorKind::InternalServerError
                .with_message("Redaction engine failed")
                .with_context(error.to_string()),
        }
    }
}

impl From<EditError> for HttpError {
    /// A reviewer edit set that does not apply to the analysis is always a client
    /// error: both an unknown target (a stale or wrong-modality entity id) and a
    /// self-contradiction (two edits deciding one entity differently) are the
    /// caller's edits being wrong, so they map to a 400.
    fn from(error: EditError) -> Self {
        ErrorKind::BadRequest
            .with_message("A reviewer edit does not apply to this analysis")
            .with_context(error.to_string())
    }
}
