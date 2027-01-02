//! A detection's hidden-content policy, end to end: what a Word document's
//! comment and tracked changes become with no policy, under its workspace's,
//! and under one the request gives.
#![cfg(feature = "test_util")]

use axum_test::multipart::Part;
use elide_runtime::elide::test_util::office::docx_with_comment;
use nvisy_server::test_util::{Actor, TestApp};
use serde_json::{Value, json};
use uuid::Uuid;

/// Uploads elide's Word document with a comment and tracked changes, and
/// returns its id.
async fn upload(app: &TestApp, workspace: Uuid, actor: &Actor) -> String {
    let file = Part::bytes(docx_with_comment())
        .file_name("contract.docx")
        .mime_type("application/vnd.openxmlformats-officedocument.wordprocessingml.document");
    app.upload_document(workspace, actor, file).await
}

/// The create-detection body detecting email addresses in `document`.
fn detection(document: &str) -> Value {
    json!({
        "documentId": document,
        "source": "labels",
        "labels": ["email_address"],
    })
}

/// Runs the detection `request` asks for and returns the entities it listed.
async fn entities(app: &TestApp, workspace: Uuid, actor: &Actor, request: &Value) -> Value {
    let path = app.detect(workspace, actor, request).await;
    app.server()
        .get(&format!("{path}/entities"))
        .authorization_bearer(&actor.jwt)
        .await
        .json()
}

/// The policy flagging every kind of collaboration content for review.
fn flag_collaboration() -> Value {
    json!({ "kinds": { "comment": "flag", "revision": "flag", "annotation": "flag" } })
}

/// Sets `workspace`'s hidden-content setting to `policy`, as `actor`, returning
/// the response.
async fn set_workspace_policy(
    app: &TestApp,
    workspace: Uuid,
    actor: &Actor,
    policy: Value,
) -> axum_test::TestResponse {
    app.server()
        .patch(&format!("/workspaces/{workspace}"))
        .authorization_bearer(&actor.jwt)
        .json(&json!({ "settings": { "hiddenContent": policy } }))
        .await
}

/// What the Word document's revisions and comment become when flagged.
const FLAGGED: [(&str, &str); 6] = [
    ("revision", "person_name"),
    ("revision", "communications_content"),
    ("revision", "person_name"),
    ("comment", "person_name"),
    ("comment", "person_name"),
    ("comment", "communications_content"),
];

/// The kind and label of each entity its format flagged, in report order.
fn flagged(entities: &Value) -> Vec<(&str, &str)> {
    entities["parts"]
        .as_array()
        .expect("the parts")
        .iter()
        .flat_map(|part| part["entities"].as_array().expect("its entities"))
        .filter_map(|entity| Some((entity["kind"].as_str()?, entity["label"].as_str()?)))
        .collect()
}

#[tokio::test]
async fn hidden_content_is_stripped_by_default() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;

    let listed = entities(&app, workspace, &owner, &detection(&document)).await;

    assert!(flagged(&listed).is_empty(), "{listed:#}");
}

#[tokio::test]
async fn a_detection_can_flag_collaboration_for_review() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;

    let mut request = detection(&document);
    request["hiddenContent"] = flag_collaboration();
    let listed = entities(&app, workspace, &owner, &request).await;

    // The tracked deletion's author and what it deleted, the insertion's
    // author, then the comment's author, their initials, and what they wrote.
    assert_eq!(flagged(&listed), FLAGGED, "{listed:#}");
}

#[tokio::test]
async fn a_policy_cannot_ask_about_visible_content() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;

    let mut request = detection(&document);
    request["hiddenContent"] = json!({ "kinds": { "body": "strip" } });
    let response = app
        .server()
        .post(&format!("/workspaces/{workspace}/detections"))
        .authorization_bearer(&owner.jwt)
        .json(&request)
        .await;

    response.assert_status_bad_request();
}

#[tokio::test]
async fn a_detection_runs_under_its_workspace_policy() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;

    let response = set_workspace_policy(&app, workspace, &owner, flag_collaboration()).await;
    response.assert_status_ok();
    let updated: Value = response.json();
    let stored = &updated["settings"]["hiddenContent"];
    assert_eq!(stored["kinds"], flag_collaboration()["kinds"], "{stored:#}");
    assert_eq!(stored["default"], "strip", "{stored:#}");

    let listed = entities(&app, workspace, &owner, &detection(&document)).await;

    assert_eq!(flagged(&listed), FLAGGED, "{listed:#}");
}

#[tokio::test]
async fn a_detection_policy_replaces_the_workspace_s() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    set_workspace_policy(&app, workspace, &owner, flag_collaboration())
        .await
        .assert_status_ok();

    // An empty policy is a whole one: it strips every kind.
    let mut request = detection(&document);
    request["hiddenContent"] = json!({});
    let listed = entities(&app, workspace, &owner, &request).await;

    assert!(flagged(&listed).is_empty(), "{listed:#}");
}

#[tokio::test]
async fn a_workspace_policy_cannot_ask_about_visible_content() {
    let app = TestApp::spawn().await;
    let (owner, workspace) = app.workspace_owner().await;

    let policy = json!({ "kinds": { "body": "strip" } });
    let response = set_workspace_policy(&app, workspace, &owner, policy).await;

    response.assert_status_bad_request();
}
