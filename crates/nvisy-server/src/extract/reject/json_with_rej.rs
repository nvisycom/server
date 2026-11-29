//! Enhanced JSON extractor with improved error handling.
//!
//! This module provides [`Json`], an enhanced version of [`axum::Json`] with
//! better error messages, size limits, and `OpenAPI` documentation support.

use aide::generate::GenContext;
use aide::openapi::Operation;
use aide::{OperationInput, OperationOutput};
use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, FailedToBufferBody, JsonRejection};
use axum::extract::{FromRequest, Json as AxumJson, OptionalFromRequest, Request};
use axum::response::{IntoResponse, Response};
use derive_more::{Deref, DerefMut, From};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::sanitize_error_message;
use crate::response::{Error, ErrorKind, error_responses};

/// Enhanced JSON extractor with improved error handling.
///
/// This extractor provides better error messages compared to the
/// default Axum JSON extractor. It includes:
///
/// - Detailed error messages for different failure types
/// - Type-safe deserialization with proper error context
///
/// The [`FromRequest`] impl is derived: extraction delegates to [`axum::Json`]
/// and its [`JsonRejection`] is mapped into our [`Error`] by the `From` impl
/// below (that mapping is where the improved messages live).
///
/// # Size Limits
///
/// Request-body size limits apply via the router's body-limit layer; a body
/// that exceeds it is rejected before deserialization.
///
/// All errors are automatically converted to appropriate HTTP responses
/// with detailed error messages for better API debugging and user experience.
///
/// [`Json`]: AxumJson
#[must_use]
#[derive(Debug, Clone, Copy, Default, Deref, DerefMut, From, FromRequest)]
#[from_request(via(AxumJson), rejection(Error))]
pub struct Json<T>(pub T);

impl<T, S> OptionalFromRequest<S> for Json<T>
where
    T: DeserializeOwned + 'static,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, Self::Rejection> {
        // A zero-length body is absent, whatever the headers say: a client that
        // sends `Content-Type: application/json` and no payload means "nothing",
        // not malformed JSON. Buffering goes through axum's `Bytes` extractor, so
        // the router's body limit still applies.
        let (parts, body) = req.into_parts();
        let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(|rejection| Error::from(JsonRejection::from(rejection)))?;
        if bytes.is_empty() {
            return Ok(None);
        }

        // A non-empty body is present, so it must be JSON: a missing or wrong
        // Content-Type and malformed JSON are all rejected, never read as absent
        // (a body sent without its Content-Type would otherwise be ignored).
        let req = Request::from_parts(parts, Body::from(bytes));
        <AxumJson<T> as FromRequest<S>>::from_request(req, state)
            .await
            .map(|AxumJson(value)| Some(Self(value)))
            .map_err(Into::into)
    }
}

impl<T> IntoResponse for Json<T>
where
    T: Serialize,
{
    #[inline]
    fn into_response(self) -> Response {
        AxumJson(self.0).into_response()
    }
}

impl From<JsonRejection> for Error {
    fn from(rejection: JsonRejection) -> Self {
        match rejection {
            JsonRejection::JsonDataError(err) => {
                ErrorKind::BadRequest
                    .with_message("Invalid request data format")
                    .with_context(format!(
                        "JSON deserialization failed: {}. Verify that all required fields are present, have correct types, and match the expected schema.",
                        sanitize_error_message(&err.to_string())
                    ))
            }
            JsonRejection::JsonSyntaxError(err) => {
                ErrorKind::BadRequest
                    .with_message("Invalid JSON syntax in request body")
                    .with_context(format!(
                        "JSON parsing failed: {}. Ensure the request body contains well-formed JSON with proper syntax.",
                        sanitize_error_message(&err.to_string())
                    ))
            }
            JsonRejection::MissingJsonContentType(_) => {
                ErrorKind::UnsupportedMediaType
                    .with_message("Invalid content type")
                    .with_context("Request must have Content-Type header set to 'application/json'. Include the header: Content-Type: application/json")
            }
            // A body that trips the router's size limit is a distinct, typed
            // variant — match it rather than sniffing the Display string.
            JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(
                FailedToBufferBody::LengthLimitError(_),
            )) => ErrorKind::PayloadTooLarge
                .with_message("Request body too large")
                .with_context(
                    "Request body exceeds the maximum allowed size. Consider reducing the payload size or splitting into multiple requests.",
                ),
            JsonRejection::BytesRejection(err) => ErrorKind::BadRequest
                .with_message("Failed to read request body")
                .with_context(format!(
                    "Request body processing failed: {}. Body may be corrupted, incomplete, or connection interrupted.",
                    sanitize_error_message(&err.to_string())
                )),
            // `JsonRejection` is `#[non_exhaustive]`; a future variant lands here.
            _ => ErrorKind::BadRequest
                .with_message("Invalid JSON request body")
                .with_context("The request body could not be processed as JSON."),
        }
    }
}

impl<T> OperationInput for Json<T>
where
    T: JsonSchema,
{
    fn operation_input(ctx: &mut GenContext, operation: &mut Operation) {
        axum::Json::<T>::operation_input(ctx, operation);
    }

    fn inferred_early_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<aide::openapi::StatusCode>, aide::openapi::Response)> {
        error_responses(ctx, operation, &[400, 413, 415])
    }
}

impl<T> OperationOutput for Json<T>
where
    T: JsonSchema + Serialize,
{
    type Inner = T;

    fn operation_response(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Option<aide::openapi::Response> {
        AxumJson::<T>::operation_response(ctx, operation)
    }

    fn inferred_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<aide::openapi::StatusCode>, aide::openapi::Response)> {
        AxumJson::<T>::inferred_responses(ctx, operation)
    }
}

#[cfg(test)]
mod tests {
    use axum::http::header::CONTENT_TYPE;
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Payload {}

    fn json_request(body: &'static str) -> Request {
        Request::builder()
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    }

    async fn optional(body: &'static str) -> Result<Option<Json<Payload>>, Error> {
        <Json<Payload> as OptionalFromRequest<()>>::from_request(json_request(body), &()).await
    }

    #[tokio::test]
    async fn an_empty_body_is_absent_even_with_a_json_content_type() {
        assert!(optional("").await.unwrap().is_none());
        assert!(optional("{}").await.unwrap().is_some());
        assert!(
            optional("{").await.is_err(),
            "malformed JSON is still rejected"
        );
    }

    #[tokio::test]
    async fn a_body_without_a_content_type_is_rejected_not_absent() {
        let request = Request::builder()
            .body(Body::from(r#"{"acceptInvite": false}"#))
            .unwrap();
        let extracted =
            <Json<Payload> as OptionalFromRequest<()>>::from_request(request, &()).await;
        let Err(error) = extracted else {
            panic!("a present body needs its JSON content type");
        };
        assert_eq!(error.kind(), ErrorKind::UnsupportedMediaType);

        let empty = Request::builder().body(Body::empty()).unwrap();
        let extracted = <Json<Payload> as OptionalFromRequest<()>>::from_request(empty, &()).await;
        assert!(
            extracted.unwrap().is_none(),
            "no body at all is still absent"
        );
    }
}
