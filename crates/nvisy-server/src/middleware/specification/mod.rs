//! `OpenAPI` specification middleware with Scalar UI integration.
//!
//! This module provides `OpenAPI` documentation generation and serving capabilities
//! using the [`aide`] crate with Scalar UI for interactive API exploration.
//!
//! # Overview
//!
//! The specification module offers:
//! - Automatic `OpenAPI` spec generation from aide's [`ApiRouter`]
//! - Scalar UI for interactive API documentation
//! - Configurable paths for JSON spec and UI endpoints
//!
//! # Usage
//!
//! ```rust
//! use aide::axum::ApiRouter;
//! use axum::Router;
//! use nvisy_server::middleware::{OpenApiConfig, RouterOpenApiExt};
//!
//! let app: Router<()> = ApiRouter::new()
//!     .with_open_api(&OpenApiConfig::default());
//! ```
//!
//! [`aide`]: https://docs.rs/aide
//! [`ApiRouter`]: aide::axum::ApiRouter

use aide::axum::ApiRouter;
use aide::openapi::{Contact, License, OpenApi, SecurityScheme, Tag};
use aide::scalar::Scalar;
use aide::transform::TransformOpenApi;
use axum::routing::{Router, get};
use axum::{Extension, Json};
use indexmap::IndexMap;
use serde_json::Value;

use crate::extract::{BEARER_AUTH, SESSION_COOKIE_NAME};

#[cfg(any(test, feature = "test_util"))]
pub(crate) mod check;
mod description;

use self::description::plain_descriptions;

/// Tracing target for `OpenAPI` document assembly.
const TRACING_TARGET: &str = "nvisy_server::middleware::specification";

/// `OpenAPI` configuration for aide integration.
///
/// Configures the paths where the `OpenAPI` JSON specification and
/// Scalar UI will be served.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
#[must_use = "config does nothing unless you use it"]
pub struct OpenApiConfig {
    /// Path which exposes the `OpenAPI` JSON specification.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "OPENAPI_JSON_PATH", default_value = "/api/openapi.json")
    )]
    pub open_api_json: String,

    /// Path which exposes the Scalar API reference UI.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "OPENAPI_SCALAR_PATH", default_value = "/api/scalar")
    )]
    pub scalar_ui: String,
}

impl Default for OpenApiConfig {
    fn default() -> Self {
        Self {
            open_api_json: "/api/openapi.json".to_owned(),
            scalar_ui: "/api/scalar".to_owned(),
        }
    }
}

/// Extension trait for [`ApiRouter`] to add `OpenAPI` documentation with Scalar UI.
///
/// This trait provides convenient methods to generate and serve `OpenAPI` documentation
/// from your aide-annotated routes.
///
/// [`ApiRouter`]: aide::axum::ApiRouter
pub trait RouterOpenApiExt<S> {
    /// Adds `OpenAPI` documentation routes.
    ///
    /// This method:
    /// - Generates the `OpenAPI` specification from the router's API routes
    /// - Adds a route to serve the `OpenAPI` JSON specification
    /// - Adds a route to serve the Scalar API reference UI
    ///
    /// # Arguments
    ///
    /// * `config` - Configuration for `OpenAPI` and Scalar UI paths
    ///
    /// # Example
    ///
    /// ```rust
    /// use aide::axum::ApiRouter;
    /// use axum::Router;
    /// use nvisy_server::middleware::{OpenApiConfig, RouterOpenApiExt};
    ///
    /// let app: Router<()> = ApiRouter::new()
    ///     .with_open_api(&OpenApiConfig::default());
    /// ```
    fn with_open_api(self, config: &OpenApiConfig) -> Router<S>;

    /// Like [`with_open_api`](Self::with_open_api), but layers a caller-supplied
    /// transform on top of the built-in one.
    ///
    /// The built-in document metadata — the server's info block and the tags for
    /// every built-in route group — is applied first, then `transform` runs, so a
    /// caller can override the title/contact/license and add its own tags while
    /// keeping the built-ins. Schema normalization and the served routes are
    /// identical to [`with_open_api`](Self::with_open_api).
    ///
    /// A wrapping binary that contributes its own routes uses this to brand the
    /// combined document:
    ///
    /// ```rust
    /// # use aide::axum::ApiRouter;
    /// # use axum::Router;
    /// # use nvisy_server::middleware::{OpenApiConfig, RouterOpenApiExt};
    /// let app: Router<()> = ApiRouter::new().with_open_api_using(
    ///     &OpenApiConfig::default(),
    ///     |api| api.title("Cloud API").version("1.0"),
    /// );
    /// ```
    fn with_open_api_using<F>(self, config: &OpenApiConfig, transform: F) -> Router<S>
    where
        F: FnOnce(TransformOpenApi) -> TransformOpenApi;
}

impl<S> RouterOpenApiExt<S> for ApiRouter<S>
where
    S: Clone + Send + Sync + 'static,
{
    fn with_open_api(self, config: &OpenApiConfig) -> Router<S> {
        self.with_open_api_using(config, |api| api)
    }

    fn with_open_api_using<F>(self, config: &OpenApiConfig, transform: F) -> Router<S>
    where
        F: FnOnce(TransformOpenApi) -> TransformOpenApi,
    {
        async fn serve_openapi(Extension(api): Extension<OpenApi>) -> Json<OpenApi> {
            Json(api)
        }

        let mut api = OpenApi::default();

        // Add Scalar UI route and OpenAPI JSON route
        let scalar = Scalar::new(&config.open_api_json);
        let router = self
            .route(&config.scalar_ui, scalar.axum_route())
            .route(&config.open_api_json, get(serve_openapi));

        // Built-in metadata (info + route tags) first, then the caller's
        // transform, so a downstream can override info and append its own tags.
        let router = router.finish_api_with(&mut api, |api| transform(api_docs(api)));
        normalize_schemas(&mut api);
        router.layer(Extension(api))
    }
}

/// Normalizes the document for API clients: strips rustdoc link syntax from
/// every description, and removes the `null` variant schemars adds to
/// optional fields in the component schemas.
///
/// A derived `JsonSchema` takes each doc comment as its `description` word for
/// word, and aide copies a schema's description onto the responses that
/// return it, so the published types (the server's own, elide's, and the
/// runtime's) would carry rustdoc's ``[`Item`]`` and `[text](path)` links
/// throughout; each link keeps its text and drops its target.
///
/// schemars encodes `Option<T>` in one of two ways: for primitives as the union
/// `type: [T, null]`, and for referenced types (enums, structs) as
/// `anyOf: [T, { type: null }]`. Both rely on absence from `required` to signal
/// optionality. Optional response fields are omitted when absent rather than
/// serialized as `null` (each carries `skip_serializing_if = "Option::is_none"`),
/// so the `null` variant describes a value the API never emits and only widens
/// generated clients to `T | null`. Dropping it tightens each schema to match
/// what is actually sent.
///
/// This runs after schema generation because aide accumulates the component
/// schemas into `api.components` only once the router is finished. It is applied
/// automatically by [`with_open_api`](RouterOpenApiExt::with_open_api); it is
/// public so a binary that assembles and serves its own [`OpenApi`] document by
/// hand can apply the same normalization rather than reimplement it.
pub fn normalize_schemas(api: &mut OpenApi) {
    if let Some(components) = api.components.as_mut() {
        for schema in components.schemas.values_mut() {
            if let Some(object) = schema.json_schema.as_object_mut() {
                collapse_in_object(object);
            }
        }
    }

    // The descriptions sit in typed fields across paths, responses, and
    // schemas alike; one walk over the serialized document reaches them all.
    // It is read back from text, as `OpenApi` borrows its version string.
    let stripped = serde_json::to_value(&*api).and_then(|mut document| {
        plain_descriptions(&mut document);
        serde_json::from_str(&document.to_string())
    });
    match stripped {
        Ok(stripped) => *api = stripped,
        Err(err) => tracing::warn!(
            target: TRACING_TARGET,
            error = %err,
            "Could not strip rustdoc links from the OpenAPI descriptions",
        ),
    }
}

/// Recursively removes null variants from optional-field schemas within a value.
fn collapse_in_value(value: &mut Value) {
    match value {
        Value::Object(map) => collapse_in_object(map),
        Value::Array(items) => items.iter_mut().for_each(collapse_in_value),
        _ => {}
    }
}

/// Removes the `null` variant a schema object gained from an `Option<T>`, in
/// both the `type: [T, null]` and `anyOf: [T, { type: null }]` forms, then
/// recurses into nested schemas.
///
/// A `type` array that collapses to a single member becomes that member as a
/// plain string. An `anyOf` whose only remaining branch is a single schema is
/// hoisted into this object, preserving sibling keywords such as `description`.
///
/// When a `null` variant is removed, a `default: null` on the same field is
/// dropped too: it described the now-removed nullable branch, and a `null`
/// default left on a non-nullable field is a contradiction some client
/// generators mishandle (e.g. marking the field required).
fn collapse_in_object(map: &mut serde_json::Map<String, Value>) {
    let mut collapsed_null = false;

    if let Some(Value::Array(types)) = map.get_mut("type") {
        let before = types.len();
        types.retain(|entry| entry != "null");
        collapsed_null |= types.len() != before;
        if let [only] = types.as_slice() {
            let only = only.clone();
            map.insert("type".to_owned(), only);
        }
    }

    if let Some(Value::Array(variants)) = map.get_mut("anyOf") {
        let before = variants.len();
        variants.retain(|variant| variant.get("type") != Some(&Value::String("null".to_owned())));
        collapsed_null |= variants.len() != before;
        if let [Value::Object(only)] = variants.as_slice() {
            let only = only.clone();
            map.remove("anyOf");
            for (key, value) in only {
                map.entry(key).or_insert(value);
            }
        }
    }

    if collapsed_null && map.get("default") == Some(&Value::Null) {
        map.remove("default");
    }

    for nested in map.values_mut() {
        collapse_in_value(nested);
    }
}

/// Transforms the `OpenAPI` specification with info and tags.
///
/// This function configures the `OpenAPI` documentation with API info and
/// organized tags for different API sections.
fn api_docs(api: TransformOpenApi) -> TransformOpenApi {
    api.title("Nvisy API")
        .summary("Document detection and redaction platform")
        .description(
            "Nvisy provides intelligent detection of sensitive content in documents, \
            document redaction, and reviewer workflows. This API enables document \
            upload, detection analysis, redaction, and collaborative review across \
            your workspaces.",
        )
        .version(env!("CARGO_PKG_VERSION"))
        .tos("https://nvisy.com/legal/terms-of-service")
        .contact(Contact {
            name: Some("Nvisy Support".to_owned()),
            url: Some("https://nvisy.com".to_owned()),
            email: Some("hello@nvisy.com".to_owned()),
            ..Contact::default()
        })
        .license(License {
            name: "Apache-2.0".to_owned(),
            url: Some("https://www.apache.org/licenses/LICENSE-2.0".to_owned()),
            ..License::default()
        })
        .security_scheme(
            BEARER_AUTH,
            SecurityScheme::Http {
                scheme: "bearer".to_owned(),
                bearer_format: Some("JWT".to_owned()),
                description: Some(format!(
                    "The session JWT issued at sign-in, sent as `Authorization: Bearer <token>`. \
                     Browser clients may instead send the session in the `{SESSION_COOKIE_NAME}` \
                     cookie, with the CSRF header on unsafe methods."
                )),
                extensions: IndexMap::default(),
            },
        )
        .tag(Tag {
            name: "Health".into(),
            description: Some("Service health checks".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Capabilities".into(),
            description: Some("Read-only reference data describing this deployment".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Accounts".into(),
            description: Some("Account management and profile operations".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Identities".into(),
            description: Some("Account sign-in methods: password and linked providers".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Avatars".into(),
            description: Some("Public avatar image serving".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Authentication".into(),
            description: Some("Login, signup, and token management".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Workspaces".into(),
            description: Some("Workspace creation and management".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Activities".into(),
            description: Some("Workspace activity log and export".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Documents".into(),
            description: Some("Document upload, download, and management".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Analytics".into(),
            description: Some("Aggregate metrics over a workspace's documents".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Members".into(),
            description: Some("Workspace member management".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Invites".into(),
            description: Some("Workspace invitation handling".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "API Tokens".into(),
            description: Some("API token management".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Connections".into(),
            description: Some("External provider connections".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Connection Syncs".into(),
            description: Some("Connection synchronization runs".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Providers".into(),
            description: Some("Inference-provider configuration".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Detections".into(),
            description: Some("Detection analysis and redaction".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Redactions".into(),
            description: Some("Redactions produced from a detection, with reviewer edits".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Reviews".into(),
            description: Some("Document reviews, the review queue, and their discussion".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Policies".into(),
            description: Some("Redaction policy configuration".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Webhooks".into(),
            description: Some("Webhook configuration".into()),
            ..Default::default()
        })
        .tag(Tag {
            name: "Notifications".into(),
            description: Some("Account notification management".into()),
            ..Default::default()
        })
}

#[cfg(test)]
mod tests {
    use aide::openapi::{Components, OpenApi, SchemaObject};
    use serde_json::json;

    use super::normalize_schemas;

    #[test]
    fn collapses_null_unions_across_nested_schemas() {
        let mut api = OpenApi::default();
        let mut components = Components::default();
        components.schemas.insert(
            "Sample".to_owned(),
            SchemaObject {
                json_schema: json!({
                    "type": "object",
                    "properties": {
                        "required": { "type": "string" },
                        "optional": { "type": ["string", "null"] },
                        "enumeration": {
                            "description": "field description",
                            "anyOf": [
                                { "$ref": "#/components/schemas/Direction" },
                                { "type": "null" }
                            ]
                        },
                        "nested": {
                            "type": "object",
                            "properties": {
                                "count": { "type": ["integer", "null"] }
                            }
                        }
                    },
                    "required": ["required"]
                })
                .try_into()
                .expect("valid schema"),
                external_docs: None,
                example: None,
            },
        );
        api.components = Some(components);

        normalize_schemas(&mut api);

        let schema = api.components.as_ref().unwrap().schemas["Sample"]
            .json_schema
            .as_value();

        assert_eq!(
            schema.pointer("/properties/optional/type"),
            Some(&json!("string")),
            "optional primitive collapses to a plain string"
        );
        assert_eq!(
            schema.pointer("/properties/enumeration/$ref"),
            Some(&json!("#/components/schemas/Direction")),
            "optional referenced type hoists the non-null anyOf branch"
        );
        assert!(
            schema.pointer("/properties/enumeration/anyOf").is_none(),
            "the anyOf wrapper is removed once null is stripped"
        );
        assert_eq!(
            schema.pointer("/properties/enumeration/description"),
            Some(&json!("field description")),
            "the field's own description survives hoisting"
        );
        assert_eq!(
            schema.pointer("/properties/nested/properties/count/type"),
            Some(&json!("integer")),
            "null is stripped from nested schemas too"
        );
        assert_eq!(
            schema.pointer("/properties/required/type"),
            Some(&json!("string")),
            "non-nullable fields are unaffected"
        );
    }

    #[test]
    fn drops_null_default_when_the_null_variant_is_collapsed() {
        let mut api = OpenApi::default();
        let mut components = Components::default();
        components.schemas.insert(
            "Sample".to_owned(),
            SchemaObject {
                json_schema: json!({
                    "type": "object",
                    "properties": {
                        // Optional field with schemars' `default: null` — the null
                        // is stripped from the type, so the null default must go
                        // too (it would otherwise be a null default on a
                        // non-nullable field, which trips up client generators).
                        "optional": { "type": ["string", "null"], "default": null },
                        // A real default on a nullable field is preserved.
                        "defaulted": { "type": ["integer", "null"], "default": 7 },
                        // A null default on an already-non-nullable field is left
                        // alone (nothing was collapsed).
                        "plain": { "type": "string", "default": null }
                    }
                })
                .try_into()
                .expect("valid schema"),
                external_docs: None,
                example: None,
            },
        );
        api.components = Some(components);

        normalize_schemas(&mut api);

        let schema = api.components.as_ref().unwrap().schemas["Sample"]
            .json_schema
            .as_value();

        assert_eq!(
            schema.pointer("/properties/optional/type"),
            Some(&json!("string")),
            "the null variant is collapsed"
        );
        assert!(
            schema.pointer("/properties/optional/default").is_none(),
            "the now-invalid null default is dropped alongside the null variant"
        );
        assert_eq!(
            schema.pointer("/properties/defaulted/default"),
            Some(&json!(7)),
            "a real default survives the collapse"
        );
        assert_eq!(
            schema.pointer("/properties/plain/default"),
            Some(&json!(null)),
            "a null default is left alone when nothing was collapsed"
        );
    }

    /// Guards the invariant [`normalize_schemas`] relies on: because the spec
    /// strips `null` from every optional field's type, a response field that
    /// serialized `null` would make the schema lie. Every `Option<T>` field in
    /// a response type must therefore either omit itself when `None`
    /// (`skip_serializing_if`) or never serialize at all (`skip`).
    #[test]
    fn response_optionals_never_serialize_null() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/handler/response");

        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(dir).expect("response dir is readable") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }

            let source = std::fs::read_to_string(&path).expect("source is readable");
            let lines: Vec<&str> = source.lines().collect();
            for (index, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                let is_optional_field = trimmed.starts_with("pub ")
                    && !trimmed.starts_with("pub fn ")
                    && trimmed.contains(": Option<")
                    && !trimmed.contains("//");
                if !is_optional_field {
                    continue;
                }

                let start = index.saturating_sub(4);
                let context = lines[start..index].join("\n");
                let skipped = context.contains("skip_serializing_if")
                    || context.contains("serde(skip)")
                    || context.contains("serde(skip,")
                    || context.contains("serde(skip ");
                if !skipped {
                    let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    offenders.push(format!("{file}:{}  {}", index + 1, trimmed));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "response Option<T> fields missing `skip_serializing_if`/`skip` \
             (they would serialize null, which the OpenAPI schema strips):\n{}",
            offenders.join("\n")
        );
    }
}
