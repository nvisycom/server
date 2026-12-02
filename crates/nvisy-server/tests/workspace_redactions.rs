//! A redaction's review audit, end to end: detect, decide, redact, review.
#![cfg(feature = "test_util")]

use std::collections::HashSet;
use std::time::Duration;

use axum_test::multipart::{MultipartForm, Part};
use elide_runtime::elide::entity::LabelRef;
use elide_runtime::elide::modality::text::Text;
use elide_runtime::review::{Edit, EditSet, Retag, Suppress};
use nvisy_postgres::types::WorkspaceRole;
use nvisy_server::test_util::{Actor, TestApp};
use serde_json::{Value, json};
use uuid::Uuid;

/// Uploads a text document holding one email address and returns its id.
async fn upload(app: &TestApp, workspace: Uuid, actor: &Actor) -> String {
    let form = MultipartForm::new().add_part(
        "file",
        Part::bytes(b"Contact jane@example.com today.".to_vec())
            .file_name("contact.txt")
            .mime_type("text/plain"),
    );
    let response = app
        .server()
        .post(&format!("/workspaces/{workspace}/documents"))
        .authorization_bearer(&actor.jwt)
        .multipart(form)
        .await;
    response.assert_status_success();
    let uploaded: Value = response.json();
    uploaded[0]["id"]
        .as_str()
        .expect("the document id")
        .to_owned()
}

/// Detects email addresses in `document` and waits for the analysis, returning
/// the detection's path.
async fn detect(app: &TestApp, workspace: Uuid, actor: &Actor, document: &str) -> String {
    let response = app
        .server()
        .post(&format!("/workspaces/{workspace}/detections"))
        .authorization_bearer(&actor.jwt)
        .json(&json!({
            "documentId": document,
            "source": "labels",
            "labels": ["email_address"],
        }))
        .await;
    response.assert_status_success();
    let detection: Value = response.json();
    let id = detection["id"].as_str().expect("the detection id");
    let path = format!("/workspaces/{workspace}/detections/{id}");
    for _ in 0..120 {
        let detection: Value = app
            .server()
            .get(&path)
            .authorization_bearer(&actor.jwt)
            .await
            .json();
        match detection["status"].as_str() {
            Some("complete") => return path,
            Some("failed") => panic!("the detection failed: {}", detection["error"]),
            _ => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
    panic!("the detection did not complete");
}

/// Replaces the detection's edits with `edits`, as `actor`.
async fn set_edits(app: &TestApp, path: &str, actor: &Actor, rev: i32, edits: &[Edit<Text>]) {
    let mut set = EditSet::default();
    for edit in edits {
        set.edit(edit.clone());
    }
    app.server()
        .patch(path)
        .authorization_bearer(&actor.jwt)
        .json(&json!({ "editSetRev": rev, "edits": set }))
        .await
        .assert_status_ok();
}

#[tokio::test]
async fn the_review_audit_credits_every_reviewer_decision() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let editor = app.member_of(workspace, WorkspaceRole::Editor).await;

    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let analysis: Value = app
        .server()
        .get(&format!("{path}/analysis"))
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let report_id = &analysis["report"]["id"];
    let entity: Uuid = analysis["report"]["parts"][0]["entities"][0]["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the detected email address");

    // The owner relabels the entity; the editor keeps that and suppresses it, so
    // each decision has its own author.
    let relabel = Edit::Retag(Retag {
        id: entity,
        label: Some(LabelRef::new("person_name")),
        location: None,
        reason: None,
    });
    let suppress = Edit::Suppress(Suppress {
        id: entity,
        reason: None,
    });
    set_edits(&app, &path, &owner, 0, std::slice::from_ref(&relabel)).await;
    set_edits(&app, &path, &editor, 1, &[relabel, suppress]).await;

    let response = app
        .server()
        .post(&format!("{path}/redactions"))
        .authorization_bearer(&owner.jwt)
        .await;
    response.assert_status(axum::http::StatusCode::CREATED);
    let redaction: Value = response.json();
    let redaction = redaction["id"].as_str().expect("the redaction id");

    let review_path = format!("/workspaces/{workspace}/redactions/{redaction}/review");
    let review: Value = app
        .server()
        .get(&review_path)
        .authorization_bearer(&editor.jwt)
        .await
        .json();

    // The review is the report the detection's analysis was applied from.
    assert_eq!(&review["report"]["id"], report_id);

    // Each reviewer's decision is on the entity's trail under their account id,
    // and every account the trail names is resolved.
    let both: HashSet<String> = [owner.account_id, editor.account_id]
        .iter()
        .map(Uuid::to_string)
        .collect();
    let trail = review["report"]["parts"][0]["entities"][0]["audit"]
        .as_array()
        .expect("the entity's trail");
    let named: HashSet<String> = trail
        .iter()
        .filter(|event| event["kind"]["kind"] == "manual")
        .filter_map(|event| event["kind"]["detail"]["by"].as_str())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(named, both, "{trail:#?}");
    let accounts: HashSet<String> = review["accounts"]
        .as_array()
        .expect("the resolved accounts")
        .iter()
        .filter_map(|account| account["id"].as_str())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(accounts, both);

    let outsider = app.actor().await;
    app.server()
        .get(&review_path)
        .authorization_bearer(&outsider.jwt)
        .await
        .assert_status_forbidden();
}
