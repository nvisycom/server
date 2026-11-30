//! End-to-end tests for the workspace handlers, run against a real containerized
//! server via [`TestApp`].
//!
//! Requires the `test_util` feature (which brings up the container helpers) and
//! Docker; run with `cargo test -p nvisy-server --features test_util`.

#![cfg(feature = "test_util")]

use nvisy_postgres::types::WorkspaceRole;
use nvisy_server::test_util::TestApp;
use serde_json::{Value, json};

/// A state-changing request (DELETE) as an owner succeeds — and does so with a
/// bearer token and no CSRF header, proving bearer transport is CSRF-exempt.
#[tokio::test]
async fn delete_workspace_as_owner_succeeds() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;

    let response = app
        .server()
        .delete(&format!("/workspaces/{workspace}"))
        .authorization_bearer(&owner.jwt)
        .await;

    // Delete requires the Owner role; the owner is authorized.
    assert!(
        response.status_code().is_success(),
        "owner delete should succeed, got {}",
        response.status_code(),
    );
}

/// The same DELETE as a lower-role member (Reviewer) is forbidden (403): the
/// role gate on `DeleteWorkspace` (Owner-only) is enforced.
#[tokio::test]
async fn delete_workspace_as_reviewer_is_forbidden() {
    let app = TestApp::spawn().await;
    let (member, workspace) = app.workspace_member(WorkspaceRole::Reviewer).await;

    let response = app
        .server()
        .delete(&format!("/workspaces/{workspace}"))
        .authorization_bearer(&member.jwt)
        .await;

    response.assert_status_forbidden();
}

/// A renamed workspace's display name is stored trimmed, so its length rules
/// match the database's, and a whitespace-only name is rejected with a 400.
#[tokio::test]
async fn update_workspace_trims_the_display_name() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;
    let path = format!("/workspaces/{workspace}");

    let response = app
        .server()
        .patch(&path)
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "displayName": "  Renamed \t" }))
        .await;
    response.assert_status_ok();
    assert_eq!(response.json::<Value>()["displayName"], "Renamed");

    // Padded to three characters, but one once trimmed: below the minimum of two.
    let response = app
        .server()
        .patch(&path)
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "displayName": " a " }))
        .await;
    response.assert_status_bad_request();

    let response = app
        .server()
        .patch(&path)
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "displayName": "    " }))
        .await;
    response.assert_status_bad_request();
}
