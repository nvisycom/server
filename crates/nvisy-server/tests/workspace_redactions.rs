//! A redaction's applied report and certificate, end to end: detect, decide,
//! redact, then read them back.
#![cfg(feature = "test_util")]

use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;

use axum::http::{HeaderValue, StatusCode, header};
use axum_test::multipart::Part;
use elide_runtime::elide::entity::{Label, LabelCatalog, LabelRef};
use elide_runtime::elide::modality::text::{Text, TextLocation};
use elide_runtime::review::{Add, Edit, EditSet, Retag, Suppress};
use nvisy_postgres::types::WorkspaceRole;
use nvisy_server::test_util::{Actor, TestApp};
use serde_json::{Value, json};
use uuid::Uuid;

/// The document every test uploads.
const CONTENT: &[u8] = b"Contact jane@example.com today.";

/// Uploads a text document holding one email address and returns its id.
async fn upload(app: &TestApp, workspace: Uuid, actor: &Actor) -> String {
    let file = Part::bytes(CONTENT.to_vec())
        .file_name("contact.txt")
        .mime_type("text/plain");
    app.upload_document(workspace, actor, file).await
}

/// Detects email addresses in `document` and waits for the analysis, returning
/// the detection's path.
async fn detect(app: &TestApp, workspace: Uuid, actor: &Actor, document: &str) -> String {
    let request = json!({
        "documentId": document,
        "source": "labels",
        "labels": ["email_address"],
    });
    app.detect(workspace, actor, &request).await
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

/// The id of the first entity the detection at `path` kept.
async fn first_entity(app: &TestApp, path: &str, actor: &Actor) -> Uuid {
    let entities: Value = app
        .server()
        .get(&format!("{path}/entities"))
        .authorization_bearer(&actor.jwt)
        .await
        .json();
    entities["parts"][0]["entities"][0]["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the detected email address")
}

/// Redacts `document` after the owner relabels its email address and the editor
/// suppresses it, returning the id of the report the detection found and the
/// redaction's id.
async fn redact_with_two_reviewers(
    app: &TestApp,
    workspace: Uuid,
    owner: &Actor,
    editor: &Actor,
) -> (Value, String) {
    let document = upload(app, workspace, owner).await;
    let path = detect(app, workspace, owner, &document).await;
    let entity = first_entity(app, &path, owner).await;
    let pending: Value = app
        .server()
        .get(&format!("{path}/report"))
        .add_query_param("format", "json")
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let report = pending["report"]["id"].clone();

    // The owner relabels the entity; the editor keeps that and suppresses it, so
    // each decision has its own author.
    let relabel = Edit::Retag(Retag {
        id: entity,
        label: Some(LabelRef::new("unresolved")),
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
    response.assert_status(StatusCode::CREATED);
    let redaction: Value = response.json();
    let redaction = redaction["id"]
        .as_str()
        .expect("the redaction id")
        .to_owned();
    (report, redaction)
}

/// Each entry of a certificate's activity, as its kind and who did it.
fn kinds(certificate: &Value) -> Vec<(String, String)> {
    certificate["activity"]
        .as_array()
        .expect("the activity")
        .iter()
        .map(|entry| {
            (
                entry["kind"].as_str().expect("the kind").to_owned(),
                entry["by"].as_str().expect("the account").to_owned(),
            )
        })
        .collect()
}

/// Redacts the detection at `path` with no edits, returning the redaction's
/// id and its redacted document's.
async fn redact(app: &TestApp, path: &str, actor: &Actor) -> (String, String) {
    let response = app
        .server()
        .post(&format!("{path}/redactions"))
        .authorization_bearer(&actor.jwt)
        .await;
    response.assert_status(StatusCode::CREATED);
    let redaction: Value = response.json();
    let field = |name: &str| {
        redaction[name]
            .as_str()
            .unwrap_or_else(|| panic!("the redaction's {name}"))
            .to_owned()
    };
    (field("id"), field("outputDocumentId"))
}

/// Opens a review of `document`, submits it, assigns `actor`, and returns its
/// path.
async fn open_review(app: &TestApp, workspace: Uuid, document: &str, actor: &Actor) -> String {
    let response = app
        .server()
        .post(&format!(
            "/workspaces/{workspace}/documents/{document}/reviews"
        ))
        .authorization_bearer(&actor.jwt)
        .json(&json!({ "displayName": "Release" }))
        .await;
    response.assert_status_success();
    let review: Value = response.json();
    let path = format!(
        "/workspaces/{workspace}/reviews/{}",
        review["id"].as_str().expect("the review id")
    );
    for step in [
        format!("{path}/submit"),
        format!("{path}/assignees/{}", actor.account_id),
    ] {
        app.server()
            .post(&step)
            .authorization_bearer(&actor.jwt)
            .await
            .assert_status_success();
    }
    path
}

/// Approves `redaction` in the review at `path`, as `actor`.
async fn approve(app: &TestApp, path: &str, actor: &Actor, redaction: &str) {
    app.server()
        .post(&format!("{path}/approve"))
        .authorization_bearer(&actor.jwt)
        .json(&json!({ "redactionId": redaction }))
        .await
        .assert_status_success();
}

/// The certificate of `redaction`, as `actor` reads it.
async fn certificate(app: &TestApp, workspace: Uuid, redaction: &str, actor: &Actor) -> Value {
    app.server()
        .get(&format!(
            "/workspaces/{workspace}/redactions/{redaction}/certificate"
        ))
        .authorization_bearer(&actor.jwt)
        .await
        .json()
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
async fn the_applied_report_credits_every_reviewer_decision() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let editor = app.member_of(workspace, WorkspaceRole::Editor).await;

    let (report, redaction) = redact_with_two_reviewers(&app, workspace, &owner, &editor).await;

    let applied_report_path = format!("/workspaces/{workspace}/redactions/{redaction}/report");
    let applied: Value = app
        .server()
        .get(&applied_report_path)
        .authorization_bearer(&editor.jwt)
        .await
        .json();

    // The applied report is the report the detection found, with the edits applied.
    assert_eq!(applied["report"]["id"], report);

    // Each reviewer's decision is on the entity's trail under their account id,
    // and every account the trail names is resolved.
    let both: HashSet<String> = [owner.account_id, editor.account_id]
        .iter()
        .map(Uuid::to_string)
        .collect();
    let trail = applied["report"]["parts"][0]["entities"][0]["audit"]
        .as_array()
        .expect("the entity's trail");
    let named: HashSet<String> = trail
        .iter()
        .filter(|event| event["kind"]["kind"] == "manual")
        .filter_map(|event| event["kind"]["detail"]["by"].as_str())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(named, both, "{trail:#?}");
    assert_eq!(account_ids(&applied), both);

    let outsider = app.actor().await;
    app.server()
        .get(&applied_report_path)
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
    let (report, redaction) = redact_with_two_reviewers(&app, workspace, &owner, &editor).await;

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
    assert_eq!(certificate["report"]["id"], report);
    assert_eq!(certificate["redacted_by"], owner.account_id.to_string());
    let deciders: HashSet<String> = certificate["decisions"]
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

    // Its activity runs from the upload and the detection, which the
    // certificate does not record, through each reviewer's decisions to the
    // redaction, each by the account that did it.
    let owner_id = owner.account_id.to_string();
    let activity = kinds(&response);
    assert_eq!(activity.len(), 5, "{activity:?}");
    assert_eq!(
        activity[..2],
        [
            ("uploaded".to_owned(), owner_id.clone()),
            ("detected".to_owned(), owner_id.clone())
        ]
    );
    let reviewed: HashSet<String> = activity[2..4]
        .iter()
        .map(|(kind, by)| {
            assert_eq!(kind, "reviewed");
            by.clone()
        })
        .collect();
    assert_eq!(reviewed, both);
    assert_eq!(activity[4], ("redacted".to_owned(), owner_id));
    assert!(response["issuer"].is_string());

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
    assert_eq!(verification["status"], response["status"]);
    assert_eq!(
        verification["outputSha256"],
        certificate["document"]["output"]
    );
    assert!(verification.get("sourceSha256").is_none());
    assert_eq!(verification["withheld"], json!({}));
    assert_eq!(verification["disclosed"], json!({ "unresolved": 1 }));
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

#[tokio::test]
async fn a_certificate_follows_its_document_s_reviews() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let (first, _) = redact(&app, &path, &owner).await;
    let status = async |redaction: &str| {
        certificate(&app, workspace, redaction, &owner).await["status"]
            .as_str()
            .expect("the status")
            .to_owned()
    };

    // With no review, nothing withheld by a rule is left for a person to check.
    assert_eq!(status(&first).await, "complete");
    assert_eq!(
        certificate(&app, workspace, &first, &owner).await["approval"],
        "untracked"
    );

    // An open review holds it until someone approves it.
    let review = open_review(&app, workspace, &document, &owner).await;
    assert_eq!(status(&first).await, "needs_review");
    approve(&app, &review, &owner, &first).await;
    let approved = certificate(&app, workspace, &first, &owner).await;
    assert_eq!(approved["status"], "complete");
    assert_eq!(approved["approval"], "approved");
    assert_eq!(
        kinds(&approved).last(),
        Some(&("approved".to_owned(), owner.account_id.to_string()))
    );

    // A later redaction approved in its place supersedes it, which a reader
    // holding only its reference sees too.
    let (second, _) = redact(&app, &path, &owner).await;
    assert_eq!(status(&second).await, "complete");
    let review = open_review(&app, workspace, &document, &owner).await;
    approve(&app, &review, &owner, &second).await;
    assert_eq!(status(&first).await, "superseded");
    assert_eq!(status(&second).await, "complete");
    let reference = certificate(&app, workspace, &first, &owner).await["reference"].clone();
    let verification: Value = app
        .server()
        .get(&format!(
            "/certificates/{}",
            reference.as_str().expect("the reference")
        ))
        .await
        .json();
    assert_eq!(verification["status"], "superseded");
    assert_eq!(verification["approval"], "superseded");
}

#[tokio::test]
async fn a_gated_workspace_releases_only_the_approved_redaction() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    app.server()
        .patch(&format!("/workspaces/{workspace}"))
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "settings": { "review": { "gateDownloads": true } } }))
        .await
        .assert_status_ok();
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let (first, first_output) = redact(&app, &path, &owner).await;
    let download = async |output: &str| {
        app.server()
            .get(&format!(
                "/workspaces/{workspace}/documents/{output}/content"
            ))
            .authorization_bearer(&owner.jwt)
            .await
            .status_code()
    };

    assert_eq!(download(&first_output).await, StatusCode::FORBIDDEN);
    let review = open_review(&app, workspace, &document, &owner).await;
    approve(&app, &review, &owner, &first).await;
    assert_eq!(download(&first_output).await, StatusCode::OK);

    // Another redaction approved in its place takes over the release.
    let (second, second_output) = redact(&app, &path, &owner).await;
    assert_eq!(download(&second_output).await, StatusCode::FORBIDDEN);
    let review = open_review(&app, workspace, &document, &owner).await;
    approve(&app, &review, &owner, &second).await;
    assert_eq!(download(&first_output).await, StatusCode::FORBIDDEN);
    assert_eq!(download(&second_output).await, StatusCode::OK);

    // The original is not gated.
    assert_eq!(download(&document).await, StatusCode::OK);
}

#[tokio::test]
async fn the_document_list_shows_where_each_original_stands() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let list = async |query: &str| -> Vec<Value> {
        let page: Value = app
            .server()
            .get(&format!("/workspaces/{workspace}/documents{query}"))
            .authorization_bearer(&owner.jwt)
            .await
            .json();
        page["items"].as_array().expect("the documents").clone()
    };

    let listed = list("").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["stage"], "detected");
    assert_eq!(listed[0]["hasRedaction"], false);
    let latest = &listed[0]["latestDetection"];
    assert_eq!(latest["id"], path.rsplit('/').next().expect("the id"));
    assert_eq!(latest["findingCount"], 1);
    assert_eq!(latest["policies"].as_array().map(Vec::len), Some(1));
    assert!(latest["completedAt"].is_string());

    // The finding count follows the reviewer edits, and returns once they are
    // cleared.
    let entity = first_entity(&app, &path, &owner).await;
    let suppress = Edit::Suppress(Suppress {
        id: entity,
        reason: None,
    });
    set_edits(&app, &path, &owner, 0, &[suppress]).await;
    assert_eq!(list("").await[0]["latestDetection"]["findingCount"], 0);
    app.server()
        .patch(&path)
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "editSetRev": 1 }))
        .await
        .assert_status_ok();
    assert_eq!(list("").await[0]["latestDetection"]["findingCount"], 1);

    // Redacting moves it on, and its redacted file is listed only when asked
    // for.
    redact(&app, &path, &owner).await;
    let listed = list("").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["stage"], "redacted");
    assert_eq!(listed[0]["hasRedaction"], true);
    let both = list("?kind=original&kind=redacted").await;
    assert_eq!(both.len(), 2);
    assert!(both.iter().any(|document| document["stage"].is_null()));
    assert_eq!(list("?stage=redacted&stage=approved").await.len(), 1);
    assert_eq!(list("?stage=detected").await.len(), 0);

    // The stage counts cover every original, each stage present.
    let counts = async |query: &str| -> Value {
        app.server()
            .get(&format!("/workspaces/{workspace}/documents/stages{query}"))
            .authorization_bearer(&owner.jwt)
            .await
            .json()
    };
    assert_eq!(
        counts("").await,
        json!({
            "uploaded": 0,
            "detecting": 0,
            "failed": 0,
            "detected": 0,
            "redacted": 1,
            "inReview": 0,
            "approved": 0,
        })
    );
    assert_eq!(counts("?search=no-such-file").await["redacted"], 0);
}

#[tokio::test]
async fn the_entity_list_says_what_found_each_entity_without_its_trail() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;

    let listed: Value = app
        .server()
        .get(&format!("{path}/entities"))
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let part = &listed["parts"][0];
    assert_eq!(part["modality"], "text", "{listed:#?}");
    let entity = &part["entities"][0];
    assert_eq!(entity["label"], "email_address", "{entity:#?}");
    assert_eq!(entity["suppressed"], false);
    assert!(entity.get("audit").is_none(), "{entity:#?}");
    let origins = entity["origins"].as_array().expect("the origins");
    assert!(!origins.is_empty(), "{entity:#?}");
}

#[tokio::test]
async fn unchanged_entities_are_not_sent_again() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let entities = format!(
        "{}/entities",
        detect(&app, workspace, &owner, &document).await
    );

    let first = app
        .server()
        .get(&entities)
        .authorization_bearer(&owner.jwt)
        .await;
    first.assert_status_ok();
    assert_eq!(first.header(header::CACHE_CONTROL), "private, no-cache");
    let etag = first.header(header::ETAG);

    // The client's copy is current: no body.
    let again = app
        .server()
        .get(&entities)
        .authorization_bearer(&owner.jwt)
        .add_header(header::IF_NONE_MATCH, etag.clone())
        .await;
    again.assert_status(StatusCode::NOT_MODIFIED);
    assert_eq!(again.header(header::ETAG), etag);
    assert!(again.as_bytes().is_empty());

    // Another tag gets the entities.
    app.server()
        .get(&entities)
        .authorization_bearer(&owner.jwt)
        .add_header(header::IF_NONE_MATCH, HeaderValue::from_static("\"other\""))
        .await
        .assert_status_ok();

    // A malformed tag names no cached copy, so it gets the entities too.
    app.server()
        .get(&entities)
        .authorization_bearer(&owner.jwt)
        .add_header(header::IF_NONE_MATCH, HeaderValue::from_static("not a tag"))
        .await
        .assert_status_ok();
}

#[tokio::test]
async fn one_entity_comes_with_its_trail() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let entity = first_entity(&app, &path, &owner).await;

    let found = app
        .server()
        .get(&format!("{path}/entities/{entity}"))
        .authorization_bearer(&owner.jwt)
        .await;
    found.assert_status_ok();
    let etag = found.header(header::ETAG);
    let found: Value = found.json();
    assert_eq!(found["modality"], "text", "{found:#?}");
    assert_eq!(found["entity"]["id"], entity.to_string(), "{found:#?}");
    assert!(found["entity"].get("audit").is_some(), "{found:#?}");

    // The entity's cached copy stays current.
    app.server()
        .get(&format!("{path}/entities/{entity}"))
        .authorization_bearer(&owner.jwt)
        .add_header(header::IF_NONE_MATCH, etag.clone())
        .await
        .assert_status(StatusCode::NOT_MODIFIED);

    // The list's tag cannot stand in for an entity: an unknown one is a 404
    // even when the request sends it.
    let report_tag = app
        .server()
        .get(&format!("{path}/entities"))
        .authorization_bearer(&owner.jwt)
        .await
        .header(header::ETAG);
    assert_ne!(report_tag, etag);
    app.server()
        .get(&format!("{path}/entities/{}", Uuid::new_v4()))
        .authorization_bearer(&owner.jwt)
        .add_header(header::IF_NONE_MATCH, report_tag)
        .await
        .assert_status(StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_detection_names_the_policies_it_ran_under() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;

    // A label list runs as its derived policy, at its first version, both on
    // the detection and on its row in the workspace's list.
    let detection: Value = app
        .server()
        .get(&path)
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let policies = detection["policies"].as_array().expect("the policies");
    assert_eq!(policies.len(), 1, "{detection:#?}");
    assert_eq!(policies[0]["kind"], "derived");
    assert_eq!(policies[0]["versionNumber"], 1);

    let page: Value = app
        .server()
        .get(&format!("/workspaces/{workspace}/detections"))
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let listed = page["items"]
        .as_array()
        .expect("the detections")
        .iter()
        .find(|item| item["id"] == detection["id"])
        .expect("the detection in the list");
    assert_eq!(listed["policies"], detection["policies"]);
}

#[tokio::test]
async fn a_notification_names_its_workspace() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    detect(&app, workspace, &owner, &document).await;
    let get = async |path: &str| -> Value {
        app.server()
            .get(path)
            .authorization_bearer(&owner.jwt)
            .await
            .json()
    };

    // The detection's completion is told to whoever ran it, once its event is
    // delivered.
    let mut items = Vec::new();
    for _ in 0..40 {
        items = get("/notifications").await["items"]
            .as_array()
            .expect("the notifications")
            .clone();
        if !items.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let notification = items.first().expect("the detection's notification");
    assert_eq!(notification["workspaceId"], workspace.to_string());
    assert!(notification["workspaceHandle"].is_string());

    // A workspace scopes the list and the unread count.
    let here = get(&format!("/notifications?workspace={workspace}")).await;
    assert_eq!(here["items"].as_array().map(Vec::len), Some(items.len()));
    let elsewhere = Uuid::now_v7();
    let there = get(&format!("/notifications?workspace={elsewhere}")).await;
    assert_eq!(there["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(
        get(&format!("/notifications/unread?workspace={elsewhere}")).await["unreadCount"],
        0
    );
}

#[tokio::test]
async fn the_certificate_names_each_policy_as_its_workspace_does() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;
    let detection: Value = app
        .server()
        .get(&path)
        .authorization_bearer(&owner.jwt)
        .await
        .json();
    let (redaction, _) = redact(&app, &path, &owner).await;
    let response = certificate(&app, workspace, &redaction, &owner).await;

    // Each policy is the workspace's: its id is one the workspace can look up,
    // and its name is the policy's display name.
    let named = |policies: &Value, id: &str, name: &str| -> Vec<(String, String)> {
        policies
            .as_array()
            .expect("the policies")
            .iter()
            .map(|policy| (policy[id].to_string(), policy[name].to_string()))
            .collect()
    };
    let expected = named(&detection["policies"], "id", "displayName");
    assert!(!expected.is_empty(), "{detection:#?}");
    assert_eq!(
        named(&response["certificate"]["policies"], "id", "name"),
        expected,
        "{response:#?}"
    );
}

#[tokio::test]
async fn a_labels_detection_redacts_a_spreadsheet() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let original = b"name,email\nJane,jane@example.com\n".to_vec();
    let file = Part::bytes(original.clone())
        .file_name("contacts.csv")
        .mime_type("text/csv");
    let document = app.upload_document(workspace, &owner, file).await;
    let path = detect(&app, workspace, &owner, &document).await;

    let (redaction, output) = redact(&app, &path, &owner).await;

    // The email address in the cell is withheld, not left unchosen.
    let response = certificate(&app, workspace, &redaction, &owner).await;
    let certificate = &response["certificate"];
    let withheld = certificate["withheld"].as_array().expect("the withheld");
    assert!(!withheld.is_empty(), "{certificate:#}");
    let download = app
        .server()
        .get(&format!(
            "/workspaces/{workspace}/documents/{output}/content"
        ))
        .authorization_bearer(&owner.jwt)
        .await;
    download.assert_status_ok();
    let redacted = download.into_bytes();
    assert_ne!(redacted.as_ref(), original.as_slice());
    assert!(
        !String::from_utf8_lossy(&redacted).contains("jane@example.com"),
        "{}",
        String::from_utf8_lossy(&redacted)
    );
}

/// An addition of the span `at` of the uploaded text, under `label`.
fn addition(label: &str, at: Range<usize>) -> Edit<Text> {
    Edit::Add(Add {
        label: LabelRef::new(label),
        location: TextLocation::inline(at),
        part: Vec::new(),
        reason: None,
    })
}

#[tokio::test]
async fn a_reviewer_addition_is_redacted() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;

    // "today", which no recognizer finds, added without a label of its own.
    set_edits(&app, &path, &owner, 0, &[addition("unresolved", 25..30)]).await;
    let (redaction, output) = redact(&app, &path, &owner).await;

    let response = certificate(&app, workspace, &redaction, &owner).await;
    let certificate = &response["certificate"];
    let withheld = certificate["withheld"].as_array().expect("the withheld");
    assert_eq!(withheld.len(), 2, "{certificate:#}");
    let download = app
        .server()
        .get(&format!(
            "/workspaces/{workspace}/documents/{output}/content"
        ))
        .authorization_bearer(&owner.jwt)
        .await;
    download.assert_status_ok();
    let redacted = download.text();
    assert!(!redacted.contains("today"), "{redacted}");
}

#[tokio::test]
async fn an_addition_no_policy_scopes_is_refused() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;

    // The detection scopes email addresses only.
    let mut set = EditSet::default();
    set.edit(addition("phone_number", 25..30));
    app.server()
        .patch(&path)
        .authorization_bearer(&owner.jwt)
        .json(&json!({ "editSetRev": 0, "edits": set }))
        .await
        .assert_status_bad_request();
}

#[tokio::test]
async fn a_detection_lists_the_labels_its_policies_scope() {
    let app = TestApp::spawn().await;
    let _workers = app.spawn_workers();
    let (owner, workspace) = app.workspace_owner().await;
    let reviewer = app.member_of(workspace, WorkspaceRole::Reviewer).await;
    let outsider = app.actor().await;
    let document = upload(&app, workspace, &owner).await;
    let path = detect(&app, workspace, &owner, &document).await;

    let response = app
        .server()
        .get(&format!("{path}/labels"))
        .authorization_bearer(&reviewer.jwt)
        .await;
    response.assert_status_ok();
    let catalog: LabelCatalog = response.json();
    let mut ids: Vec<&str> = catalog.iter().map(Label::id).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["email_address", "unresolved"]);

    app.server()
        .get(&format!("{path}/labels"))
        .authorization_bearer(&outsider.jwt)
        .await
        .assert_status_forbidden();
}
