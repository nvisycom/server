//! End-to-end tests for the sign-up policy, run against a real containerized
//! server via [`TestApp`].
//!
//! Requires the `test_util` feature (which brings up the container helpers) and
//! Docker; run with `cargo test -p nvisy-server --features test_util`.

#![cfg(feature = "test_util")]

use axum::http::StatusCode;
use nvisy_server::test_util::TestApp;
use serde_json::json;

fn signup_body() -> serde_json::Value {
    json!({
        "username": "new-user",
        "emailAddress": "new-user@example.com",
        "password": "a sturdy passphrase 4821",
    })
}

/// With sign-up enabled (the default), a password sign-up creates the account.
#[tokio::test]
async fn signup_succeeds_when_enabled() {
    let app = TestApp::spawn().await;

    let response = app.server().post("/auth/signup").json(&signup_body()).await;

    assert_eq!(response.status_code(), StatusCode::NO_CONTENT);
}

/// With sign-up disabled, a password sign-up is refused before any account is
/// created.
#[tokio::test]
async fn signup_is_forbidden_when_disabled() {
    let app = TestApp::spawn_with(|args| args.signup.enabled = false).await;

    let response = app.server().post("/auth/signup").json(&signup_body()).await;

    assert_eq!(response.status_code(), StatusCode::FORBIDDEN);
}

/// The auth capabilities report the sign-up policy, so a client can hide its
/// sign-up form.
#[tokio::test]
async fn auth_capabilities_report_the_signup_policy() {
    let enabled = TestApp::spawn().await;
    let body: serde_json::Value = enabled.server().get("/capabilities/auth").await.json();
    assert_eq!(body["signupEnabled"], true);

    let disabled = TestApp::spawn_with(|args| args.signup.enabled = false).await;
    let body: serde_json::Value = disabled.server().get("/capabilities/auth").await.json();
    assert_eq!(body["signupEnabled"], false);
}
