//! End-to-end tests for the public auth capabilities, run against a real
//! containerized server via [`TestApp`].
//!
//! Requires the `test_util` feature (which brings up the container helpers) and
//! Docker; run with `cargo test -p nvisy-server --features test_util`.

#![cfg(feature = "test_util")]

use nvisy_server::test_util::TestApp;
use serde_json::Value;

/// The auth capabilities report where the web console lives, so a client can
/// build links someone else opens, and leave the field out when it is unset.
#[tokio::test]
async fn auth_capabilities_report_the_console_url() {
    let unset = TestApp::spawn().await;
    let body: Value = unset.server().get("/capabilities/auth").await.json();
    assert!(body.get("consoleUrl").is_none(), "{body}");

    let set = TestApp::spawn_with(|args| {
        args.console.url = Some("https://app.example.com/".to_owned());
    })
    .await;
    let body: Value = set.server().get("/capabilities/auth").await.json();
    assert_eq!(body["consoleUrl"], "https://app.example.com");

    let spec = set.openapi().await;
    assert_eq!(
        spec.pointer("/components/schemas/AuthCapabilities/properties/consoleUrl/type"),
        Some(&Value::from("string")),
    );
}
