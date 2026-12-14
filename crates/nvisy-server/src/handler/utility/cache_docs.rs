//! `OpenAPI` documentation helper for responses a client revalidates.

use aide::OperationOutput;
use aide::openapi::{
    Header, HeaderStyle, ParameterSchemaOrContent, ReferenceOr, Response, SchemaObject,
};
use aide::transform::TransformOperation;
use axum_extra::headers::{Header as _, IfNoneMatch};
use indexmap::IndexMap;
use schemars::json_schema;

/// Documents a response a client caches and revalidates with `If-None-Match`.
pub trait CacheDocs<'a> {
    /// Documents the `200` response `R` and the `304 Not Modified` a request
    /// gets when its `If-None-Match` names the current `ETag`, described by
    /// `unchanged`. Both carry the `ETag` and `Cache-Control` headers.
    ///
    /// The handler returns a plain `Response` (to answer either status), which
    /// aide cannot introspect, so this declares both responses and their
    /// headers for spec-driven clients. It also describes the operation's
    /// `If-None-Match` parameter, which the handler's typed header declares.
    fn cached_response<R: OperationOutput>(self, unchanged: &str) -> Self;
}

impl<'a> CacheDocs<'a> for TransformOperation<'a> {
    fn cached_response<R: OperationOutput>(self, unchanged: &str) -> Self {
        self.parameter_untyped(IfNoneMatch::name().as_str(), |param| {
            param.description(
                "The `ETag` of a cached copy of this response: when it is still current, the \
                 response is `304 Not Modified` without a body.",
            )
        })
        .response_with::<200, R, _>(|mut res| {
            add_cache_headers(res.inner());
            res
        })
        .response_with::<304, (), _>(|res| {
            let mut res = res.description(unchanged);
            add_cache_headers(res.inner());
            res
        })
    }
}

/// Adds the `ETag` and `Cache-Control` headers to `response`.
fn add_cache_headers(response: &mut Response) {
    response.headers.insert(
        "ETag".to_owned(),
        string_header(
            "Tag of the response's current version: send it in `If-None-Match` to \
             revalidate a cached copy.",
        ),
    );
    response.headers.insert(
        "Cache-Control".to_owned(),
        string_header(
            "`private, no-cache`: a client may keep the response but revalidates it \
             before each use.",
        ),
    );
}

/// A required string response header described by `description`.
fn string_header(description: &str) -> ReferenceOr<Header> {
    ReferenceOr::Item(Header {
        description: Some(description.to_owned()),
        style: HeaderStyle::Simple,
        required: true,
        deprecated: None,
        format: ParameterSchemaOrContent::Schema(SchemaObject {
            json_schema: json_schema!({ "type": "string" }),
            example: None,
            external_docs: None,
        }),
        example: None,
        examples: IndexMap::default(),
        extensions: IndexMap::default(),
    })
}
