//! An optional request body, documented as optional.

use aide::OperationInput;
use aide::generate::GenContext;
use aide::openapi::{Operation, ReferenceOr, Response, StatusCode};
use axum::extract::{FromRequest, OptionalFromRequest, Request};

/// Extracts body extractor `E` when the request has a body, and `None` when it
/// has none.
///
/// A present body that fails `E`'s extraction, including one sent without its
/// content type, is still rejected, so a broken payload is never mistaken for an
/// absent one. In the `OpenAPI` spec the request
/// body is marked not required; aide's `Option<E>` would leave it required.
#[must_use]
#[derive(Debug, Clone, Copy, Default)]
pub struct OptionalBody<E>(pub Option<E>);

impl<E, S> FromRequest<S> for OptionalBody<E>
where
    E: OptionalFromRequest<S>,
    S: Send + Sync,
{
    type Rejection = E::Rejection;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        E::from_request(req, state).await.map(Self)
    }
}

impl<E: OperationInput> OperationInput for OptionalBody<E> {
    fn operation_input(ctx: &mut GenContext, operation: &mut Operation) {
        E::operation_input(ctx, operation);
        if let Some(ReferenceOr::Item(body)) = &mut operation.request_body {
            body.required = false;
        }
    }

    fn inferred_early_responses(
        ctx: &mut GenContext,
        operation: &mut Operation,
    ) -> Vec<(Option<StatusCode>, Response)> {
        E::inferred_early_responses(ctx, operation)
    }
}

#[cfg(test)]
mod tests {
    use aide::axum::ApiRouter;
    use aide::axum::routing::post;
    use aide::openapi::{OpenApi, ReferenceOr};
    use schemars::JsonSchema;
    use serde::Deserialize;

    use super::OptionalBody;
    use crate::extract::Json;

    #[derive(Deserialize, JsonSchema)]
    struct Body {
        value: u32,
    }

    async fn handler(OptionalBody(body): OptionalBody<Json<Body>>) -> String {
        body.map_or(0, |Json(body)| body.value).to_string()
    }

    #[test]
    fn documents_the_body_as_optional() {
        let mut api = OpenApi::default();
        let _router: axum::Router = ApiRouter::new()
            .api_route("/x", post(handler))
            .finish_api(&mut api);

        let paths = api.paths.expect("paths");
        let Some(ReferenceOr::Item(item)) = paths.paths.get("/x") else {
            panic!("missing /x");
        };
        let Some(ReferenceOr::Item(body)) =
            item.post.as_ref().and_then(|op| op.request_body.clone())
        else {
            panic!("missing request body");
        };
        assert!(!body.required);
        assert!(body.content.contains_key("application/json"));
    }
}
