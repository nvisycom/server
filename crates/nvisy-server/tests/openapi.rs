//! Checks on the generated `OpenAPI` document for the full built-in router.
//!
//! Requires the `test_util` feature (which brings up the container helpers) and
//! Docker; run with `cargo test -p nvisy-server --features test_util`.

#![cfg(feature = "test_util")]

use nvisy_server::extract::validators::NON_BLANK_PATTERN;
use nvisy_server::test_util::{RustSyntax, TestApp, rust_in_descriptions};
use serde_json::Value;

/// Every operation's security requirement names a scheme the document declares,
/// so a generated client knows how to send the credential.
#[tokio::test]
async fn every_security_requirement_names_a_declared_scheme() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    let schemes = &spec["components"]["securitySchemes"];
    assert_eq!(schemes["BearerAuth"]["type"], "http");
    assert_eq!(schemes["BearerAuth"]["scheme"], "bearer");

    let paths = spec["paths"].as_object().expect("the spec has paths");
    let mut secured = 0;
    for (path, item) in paths {
        for (method, operation) in item.as_object().expect("a path item is an object") {
            let Some(requirements) = operation.get("security").and_then(Value::as_array) else {
                continue;
            };
            for requirement in requirements {
                for name in requirement
                    .as_object()
                    .expect("a requirement is an object")
                    .keys()
                {
                    assert!(
                        schemes.get(name).is_some(),
                        "{method} {path} requires undeclared scheme `{name}`",
                    );
                    secured += 1;
                }
            }
        }
    }
    assert!(
        secured > 0,
        "authenticated operations declare a requirement"
    );
}

/// The detection create operation declares the optional `Idempotency-Key`
/// header it accepts, with the length bound the server enforces.
#[tokio::test]
async fn detection_create_declares_the_idempotency_key() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    let parameters = spec["paths"]["/workspaces/{workspaceId}/detections"]["post"]["parameters"]
        .as_array()
        .expect("the operation has parameters");
    let header = parameters
        .iter()
        .find(|p| p["in"] == "header" && p["name"] == "Idempotency-Key")
        .expect("the Idempotency-Key header is declared");
    // `required: false` is the default, so the document may omit it.
    assert!(
        header
            .get("required")
            .is_none_or(|required| required == false)
    );
    assert_eq!(header["schema"]["minLength"], 1);
    assert_eq!(header["schema"]["maxLength"], 255);
}

/// The entity endpoints declare the conditional-request contract: the
/// `If-None-Match` header they accept, and the `ETag` and `Cache-Control` headers
/// on both the full response and the `304`.
#[tokio::test]
async fn entity_endpoints_declare_their_conditional_requests() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    for path in [
        "/workspaces/{workspaceId}/detections/{detectionId}/entities",
        "/workspaces/{workspaceId}/detections/{detectionId}/entities/{entityId}",
    ] {
        let operation = &spec["paths"][path]["get"];
        let parameters = operation["parameters"]
            .as_array()
            .expect("the operation has parameters");
        // Header names are case-insensitive; the typed header declares it lowercase.
        let if_none_match = parameters
            .iter()
            .find(|p| {
                p["in"] == "header"
                    && p["name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("If-None-Match"))
            })
            .unwrap_or_else(|| panic!("{path} declares If-None-Match"));
        assert!(
            if_none_match.get("required").is_none_or(|r| r == false),
            "{path}: If-None-Match is optional",
        );
        assert!(
            if_none_match["description"]
                .as_str()
                .is_some_and(|d| !d.is_empty()),
            "{path}: If-None-Match is described",
        );
        for status in ["200", "304"] {
            let headers = &operation["responses"][status]["headers"];
            assert!(
                headers.get("ETag").is_some(),
                "{path} {status} declares ETag"
            );
            assert!(
                headers.get("Cache-Control").is_some(),
                "{path} {status} declares Cache-Control",
            );
        }
    }
}

/// Operations whose body may be omitted document it as not required.
#[tokio::test]
async fn optional_request_bodies_are_not_required() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    for path in [
        "/workspaces/{workspaceId}/detections/{detectionId}/redactions",
        "/workspaces/{workspaceId}/connections/{connectionId}/picker-token",
        "/invites/code/{inviteCode}",
    ] {
        let body = &spec["paths"][path]["post"]["requestBody"];
        assert!(body.is_object(), "{path} documents a request body");
        assert!(
            body.get("required")
                .is_none_or(|required| required == false),
            "{path} marks its optional body as required",
        );
    }
}

/// Schema bounds match what the server enforces, so a generated client rejects
/// what the server would.
#[tokio::test]
async fn schema_bounds_match_the_server() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;
    let schemas = &spec["components"]["schemas"];

    let limit = spec["paths"]["/workspaces"]["get"]["parameters"]
        .as_array()
        .expect("the operation has parameters")
        .iter()
        .find(|p| p["name"] == "limit")
        .expect("the limit parameter is declared");
    assert_eq!(limit["schema"]["minimum"], 1);
    assert_eq!(limit["schema"]["maximum"], 100);

    let sources = schemas["CreateWorkspaceDetection"]["oneOf"]
        .as_array()
        .expect("detection sources are a oneOf");
    for (source, field) in [(0, "policyIds"), (1, "labels")] {
        let list = &sources[source]["properties"][field];
        assert_eq!(list["minItems"], 1, "{field} minItems");
        assert_eq!(list["maxItems"], 128, "{field} maxItems");
    }

    assert_eq!(
        schemas["RedactionKey"]["pattern"],
        "^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$"
    );

    // A blank title or comment is rejected, so the schema requires a character
    // outside the whitespace set the server trims.
    for (schema, field) in [
        ("CreateWorkspaceReview", "displayName"),
        ("RenameWorkspaceReview", "displayName"),
        ("CreateWorkspaceComment", "body"),
    ] {
        assert_eq!(
            schemas[schema]["properties"][field]["pattern"], NON_BLANK_PATTERN,
            "{schema}.{field} pattern"
        );
    }

    let rename = &schemas["RenameWorkspaceReview"]["properties"]["displayName"];
    assert_eq!(rename["minLength"], 1);
    assert_eq!(rename["maxLength"], 255);
}

/// Every operation declares a success response, so a generated client has a
/// type for what a call returns.
#[tokio::test]
async fn every_operation_declares_a_success_response() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    let paths = spec["paths"].as_object().expect("the spec has paths");
    for (path, item) in paths {
        for (method, operation) in item.as_object().expect("a path item is an object") {
            let responses = operation["responses"]
                .as_object()
                .expect("an operation has responses");
            assert!(
                responses.keys().any(|status| status.starts_with('2')),
                "{method} {path} declares no success response",
            );
        }
    }
}

/// The invite-code preview needs a signed-in caller, so it declares the bearer
/// scheme.
#[tokio::test]
async fn invite_preview_declares_bearer_auth() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    let security = &spec["paths"]["/invites/code/{inviteCode}"]["get"]["security"];
    assert!(
        security
            .as_array()
            .is_some_and(|requirements| requirements.iter().any(|r| r.get("BearerAuth").is_some())),
        "the preview declares BearerAuth, got {security}",
    );
}

/// An approval names the redaction it endorses, and a review no longer carries a
/// re-pointable detection.
#[tokio::test]
async fn review_approvals_are_bound_to_a_redaction() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;
    let schemas = &spec["components"]["schemas"];

    let required = schemas["ApproveWorkspaceReview"]["required"]
        .as_array()
        .expect("the approve body declares required fields");
    assert!(required.iter().any(|field| field == "redactionId"));

    let review = &schemas["WorkspaceReview"]["properties"];
    assert!(
        review.get("approvals").is_some(),
        "reviews expose approvals"
    );
    assert!(
        review.get("detectionId").is_none(),
        "reviews no longer carry a detection pointer"
    );

    assert!(
        spec["paths"]
            .get("/workspaces/{workspaceId}/reviews/{reviewId}/detections/{detectionId}")
            .is_none(),
        "the re-pointing route is gone"
    );
}

/// No description carries rustdoc link syntax: the server strips it from every
/// description it publishes, its own and elide's alike.
#[tokio::test]
async fn descriptions_carry_no_rustdoc_links() {
    let app = TestApp::spawn().await;
    let spec = app.openapi().await;

    let links: Vec<String> = rust_in_descriptions(&spec)
        .into_iter()
        .filter(|finding| finding.kind == RustSyntax::Link)
        .map(|finding| finding.to_string())
        .collect();
    assert!(
        links.is_empty(),
        "rustdoc links left:\n{}",
        links.join("\n")
    );
}
