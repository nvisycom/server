//! A redaction's review audit and certificate, end to end: detect, decide,
//! redact, then read them back.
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

/// The document every test uploads.
const CONTENT: &[u8] = b"Contact jane@example.com today.";

/// Uploads a text document holding one email address and returns its id.
async fn upload(app: &TestApp, workspace: Uuid, actor: &Actor) -> String {
    let form = MultipartForm::new().add_part(
        "file",
        Part::bytes(CONTENT.to_vec())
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

/// Redacts `document` after the owner relabels its email address and the editor
/// suppresses it, returning the detection's analysis and the redaction's id.
async fn redact_with_two_reviewers(
    app: &TestApp,
    workspace: Uuid,
    owner: &Actor,
    editor: &Actor,
) -> (Value, String) {
    let document = upload(app, workspace, owner).await;
    let path = detect(app, workspace, owner, &document).await;
    let analysis: Value = app
        .server()
        .get(&format!("{path}/analysis"))
        .authorization_bearer(&owner.jwt)
        .await
        .json();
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
    set_edits(app, &path, owner, 0, std::slice::from_ref(&relabel)).await;
    set_edits(app, &path, editor, 1, &[relabel, suppress]).await;

    let response = app
        .server()
        .post(&format!("{path}/redactions"))
        .authorization_bearer(&owner.jwt)
        .await;
    response.assert_status(axum::http::StatusCode::CREATED);
    let redaction: Value = response.json();
    let redaction = redaction["id"]
        .as_str()
        .expect("the redaction id")
        .to_owned();
    (analysis, redaction)
}

/// The ids of the accounts in a response's `accounts`.
fn account_ids(response: &Value) -> HashSet<String> {
    response["accounts"]
        .as_array()
        .expect("the resolved accounts")
        .iter()
        .filter_map(|account| account["id"].as_str())
        .map(ToOwned::to_owned)
        .collect()
}

#[tokio::test]
async fn the_review_audit_credits_every_reviewer_decision() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let editor = app.member_of(workspace, WorkspaceRole::Editor).await;

    let (analysis, redaction) = redact_with_two_reviewers(&app, workspace, &owner, &editor).await;

    let review_path = format!("/workspaces/{workspace}/redactions/{redaction}/review");
    let review: Value = app
        .server()
        .get(&review_path)
        .authorization_bearer(&editor.jwt)
        .await
        .json();

    // The review is the report the detection's analysis was applied from.
    assert_eq!(review["report"]["id"], analysis["report"]["id"]);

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
    assert_eq!(account_ids(&review), both);

    let outsider = app.actor().await;
    app.server()
        .get(&review_path)
        .authorization_bearer(&outsider.jwt)
        .await
        .assert_status_forbidden();
}

#[tokio::test]
async fn the_certificate_names_its_accounts_and_verifies_by_reference() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let editor = app.member_of(workspace, WorkspaceRole::Editor).await;
    let (analysis, redaction) = redact_with_two_reviewers(&app, workspace, &owner, &editor).await;

    let path = format!("/workspaces/{workspace}/redactions/{redaction}/certificate");
    let response: Value = app
        .server()
        .get(&path)
        .authorization_bearer(&editor.jwt)
        .await
        .json();
    let certificate = &response["certificate"];

    // It vouches for the report the redaction applied, under the account that
    // redacted, and resolves that account and each reviewer.
    assert_eq!(certificate["redaction"]["report"], analysis["report"]["id"]);
    assert_eq!(certificate["redacted_by"], owner.account_id.to_string());
    let deciders: HashSet<String> = certificate["redaction"]["decisions"]
        .as_array()
        .expect("the reviewer decisions")
        .iter()
        .filter_map(|decision| decision["by"].as_str())
        .map(ToOwned::to_owned)
        .collect();
    let both: HashSet<String> = [owner.account_id, editor.account_id]
        .iter()
        .map(Uuid::to_string)
        .collect();
    assert_eq!(deciders, both, "{certificate:#?}");
    assert_eq!(account_ids(&response), both);

    let pdf = app
        .server()
        .get(&format!("{path}/pdf"))
        .authorization_bearer(&editor.jwt)
        .await;
    pdf.assert_status_ok();
    assert_eq!(pdf.header("content-type"), "application/pdf");
    assert!(pdf.as_bytes().starts_with(b"%PDF-"));

    // Anyone holding the reference verifies it without an account, and learns
    // only the redacted file's digest and the findings counted by label: the suppressed
    // email address, relabeled, was left visible.
    let reference = response["reference"].as_str().expect("the reference");
    assert!(
        reference.starts_with("CERT-") && reference.len() == 13,
        "{reference}"
    );
    let verification: Value = app
        .server()
        .get(&format!("/certificates/{reference}"))
        .await
        .json();
    assert_eq!(verification["reference"], reference);
    assert_eq!(
        verification["outputSha256"],
        certificate["document"]["output"]
    );
    assert!(verification.get("sourceSha256").is_none());
    assert_eq!(verification["withheld"], json!({}));
    assert_eq!(verification["disclosed"], json!({ "person_name": 1 }));
    app.server()
        .get("/certificates/CERT-00000001")
        .await
        .assert_status_not_found();
    let bare: Value = app
        .server()
        .get(&format!("/certificates/{}", &reference[5..]))
        .await
        .json();
    assert_eq!(bare["reference"], reference);
    app.server()
        .get("/certificates/cert-48210375")
        .await
        .assert_status_bad_request();

    let outsider = app.actor().await;
    for path in [path.clone(), format!("{path}/pdf")] {
        app.server()
            .get(&path)
            .authorization_bearer(&outsider.jwt)
            .await
            .assert_status_forbidden();
    }
}
