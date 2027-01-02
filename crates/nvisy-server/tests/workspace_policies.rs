//! Workspace policies, end to end: a policy the engine could not run is refused
//! when it is saved.
#![cfg(feature = "test_util")]

use nvisy_server::test_util::TestApp;
use serde_json::{Value, json};

/// An inline policy body scoping `labels`, removing everything it scopes.
fn inline(labels: &[&str]) -> Value {
    json!({
        "source": "inline",
        "definition": {
            "name": "Contacts",
            "scopes": [{ "name": "contacts", "labels": labels }],
            "fallback": {
                "text": { "kind": "remove" },
                "tabular": { "kind": "cell", "spec": { "kind": "remove" } },
                "image": { "kind": "cover" },
                "audio": { "kind": "cover" },
            },
        },
    })
}

#[tokio::test]
async fn a_policy_the_engine_can_run_is_saved() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;

    app.server()
        .post(&format!("/workspaces/{workspace}/policies"))
        .authorization_bearer(&owner.jwt)
        .json(&inline(&["email_address"]))
        .await
        .assert_status_success();
}

#[tokio::test]
async fn a_policy_scoping_no_labels_is_refused() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;

    app.server()
        .post(&format!("/workspaces/{workspace}/policies"))
        .authorization_bearer(&owner.jwt)
        .json(&inline(&[]))
        .await
        .assert_status_bad_request();
}

#[tokio::test]
async fn a_policy_naming_an_unknown_label_is_refused() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;

    app.server()
        .post(&format!("/workspaces/{workspace}/policies"))
        .authorization_bearer(&owner.jwt)
        .json(&inline(&["email_adress"]))
        .await
        .assert_status_bad_request();
}
