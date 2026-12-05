//! Document response types.

use jiff::Timestamp;
use nvisy_postgres::model::{Blob, WorkspaceDocument as DocumentModel};
use nvisy_postgres::query::ListedDocument;
use nvisy_postgres::types::{DetectionId, DocumentKind, DocumentStage, WithAccountRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AccountRef, Page, WorkspaceDetectionPolicy, WorkspaceRef};
use crate::domain::output::WithPolicies;

/// How many of a workspace's originals stand at each stage.
#[must_use]
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema
)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDocumentStageCounts {
    /// Originals with no live detection.
    pub uploaded: i64,
    /// Originals whose latest detection has not finished.
    pub detecting: i64,
    /// Originals whose latest detection failed.
    pub failed: i64,
    /// Originals detected, with nothing further.
    pub detected: i64,
    /// Originals whose latest detection has a live redaction.
    pub redacted: i64,
    /// Originals with a review awaiting a decision.
    pub in_review: i64,
    /// Originals whose latest approved review approved a live redaction.
    pub approved: i64,
}

impl WorkspaceDocumentStageCounts {
    /// Builds the counts from each stage's count; a stage left out counts
    /// none.
    pub fn from_counts(counts: impl IntoIterator<Item = (DocumentStage, i64)>) -> Self {
        let mut stages = Self::default();
        for (stage, count) in counts {
            let slot = match stage {
                DocumentStage::Uploaded => &mut stages.uploaded,
                DocumentStage::Detecting => &mut stages.detecting,
                DocumentStage::Failed => &mut stages.failed,
                DocumentStage::Detected => &mut stages.detected,
                DocumentStage::Redacted => &mut stages.redacted,
                DocumentStage::InReview => &mut stages.in_review,
                DocumentStage::Approved => &mut stages.approved,
            };
            *slot = count;
        }
        stages
    }
}

/// Represents a document in responses.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDocument {
    /// Unique document identifier.
    pub id: Uuid,
    /// The workspace it belongs to.
    #[serde(flatten)]
    pub workspace: WorkspaceRef,
    /// Display name.
    pub display_name: String,
    /// Original filename when uploaded.
    pub original_filename: String,
    /// File extension (without dot). Owned by the document.
    pub extension: String,
    /// Size in bytes. Resolved from the backing blob.
    pub size: i64,
    /// Lowercase hex-encoded SHA-256 of the document's plaintext content. Resolved
    /// from the backing blob.
    pub hash: String,
    /// The document's role (original or redacted).
    pub kind: DocumentKind,
    /// Account that uploaded/created the document.
    pub uploaded_by: AccountRef,
    /// Creation timestamp.
    pub created_at: Timestamp,
    /// Last update timestamp.
    pub updated_at: Timestamp,
}

impl WorkspaceDocument {
    /// Builds the response from a document and its backing blob (which carries the
    /// content-addressed fields: size, hash).
    pub fn from_model(
        document: DocumentModel,
        blob: &Blob,
        workspace: WorkspaceRef,
        uploaded_by: AccountRef,
    ) -> Self {
        Self {
            id: document.id,
            workspace,
            display_name: document.display_name,
            original_filename: document.original_filename,
            extension: document.file_extension.clone(),
            size: blob.file_size_bytes,
            hash: hex::encode(&blob.content_hash),
            kind: document.kind,
            uploaded_by,
            created_at: document.created_at.into(),
            updated_at: document.updated_at.into(),
        }
    }
}

/// Full document metadata, returned by the read and update endpoints.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDocumentDetails {
    /// Standard file fields, flattened to preserve the existing response shape.
    #[serde(flatten)]
    pub document: WorkspaceDocument,
    /// Custom metadata stored on the document.
    pub metadata: serde_json::Value,
}

impl WorkspaceDocumentDetails {
    /// Builds a detail response including the stored custom metadata.
    pub fn from_model(
        mut document: DocumentModel,
        blob: &Blob,
        workspace: WorkspaceRef,
        uploaded_by: AccountRef,
    ) -> Self {
        let metadata = std::mem::take(&mut document.metadata);
        Self {
            document: WorkspaceDocument::from_model(document, blob, workspace, uploaded_by),
            metadata,
        }
    }
}

/// Result of a bulk document deletion.
///
/// The deletion is idempotent: `deleted` holds the ids that resolved to live
/// documents in the workspace and were removed, and `skipped` holds the requested
/// ids that did not — unknown, already deleted, in another workspace, or held by
/// an in-progress detection that still needs the document.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDeletedDocuments {
    /// Ids that were deleted.
    pub deleted: Vec<Uuid>,
    /// Requested ids that were skipped: unknown, already deleted, in another
    /// workspace, or held by an in-progress detection.
    pub skipped: Vec<Uuid>,
}

/// Response for document uploads (simple list without pagination).
pub type WorkspaceDocuments = Vec<WorkspaceDocument>;

/// A document in a list, with where it stands in its workflow.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDocumentSummary {
    /// The document.
    #[serde(flatten)]
    pub document: WorkspaceDocument,
    /// Where an original stands in its workflow, the first that holds:
    /// `failed` or `detecting` while its latest detection failed or has not
    /// finished, `in_review` while a review of it awaits a decision,
    /// `approved` once its latest approved review approved a redaction of its
    /// latest detection, `redacted` once its latest detection has a redaction,
    /// `detected` once that detection finished, and `uploaded` with no
    /// detection. A redacted document has none, and omits it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<DocumentStage>,
    /// Whether any of its detections has a redaction.
    pub has_redaction: bool,
    /// Its latest detection, which its stage follows; omitted with none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_detection: Option<WorkspaceDocumentDetection>,
}

/// A document's latest detection, as its list entry shows it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDocumentDetection {
    /// The detection's id.
    pub id: DetectionId,
    /// When its analysis finished; absent until it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
    /// How many findings stand with its reviewer edits applied: entities the
    /// analysis found that neither it nor a reviewer dropped. Absent until the
    /// analysis finishes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finding_count: Option<i32>,
    /// The policies its analysis ran under, at the versions it ran: none until
    /// it finishes.
    pub policies: Vec<WorkspaceDetectionPolicy>,
}

impl WorkspaceDocumentSummary {
    /// Builds the list entry from the document's list row, in `workspace`.
    pub fn from_listed(
        listed: WithPolicies<WithAccountRef<ListedDocument>>,
        workspace: WorkspaceRef,
    ) -> Self {
        let WithPolicies {
            item: row,
            policies,
        } = listed;
        let ListedDocument {
            document,
            blob,
            state,
            latest_detection,
        } = row.item;
        Self {
            document: WorkspaceDocument::from_model(document, &blob, workspace, row.account.into()),
            stage: state.as_ref().map(|state| state.stage),
            has_redaction: state.is_some_and(|state| state.has_redaction),
            latest_detection: latest_detection.map(|detection| WorkspaceDocumentDetection {
                id: detection.id.into(),
                completed_at: detection.completed_at.map(Into::into),
                finding_count: detection.finding_count,
                policies: policies.into_iter().map(Into::into).collect(),
            }),
        }
    }
}

/// Paginated response for document listing.
pub type WorkspaceDocumentsPage = Page<WorkspaceDocumentSummary>;

#[cfg(test)]
mod tests {
    use nvisy_postgres::model::UpdateWorkspaceDocument;
    use nvisy_postgres::query::WorkspaceDocumentRepository;
    use nvisy_postgres::test_util::TestDatabase;

    use super::*;

    #[tokio::test]
    async fn document_details_return_stored_custom_metadata_at_the_top_level() {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await.unwrap();
        let metadata = serde_json::json!({"tags": ["confidential"], "source": "client"});
        conn.update_workspace_document(
            seeded.document_id,
            UpdateWorkspaceDocument {
                metadata: Some(metadata.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let found = conn
            .find_document_in_workspace_with_creator(seeded.workspace_id, seeded.document_id)
            .await
            .unwrap()
            .unwrap();
        let details = WorkspaceDocumentDetails::from_model(
            found.item.document,
            &found.item.blob,
            WorkspaceRef {
                workspace_id: seeded.workspace_id,
                workspace_handle: "test-workspace".parse().unwrap(),
            },
            found.account.into(),
        );
        let json = serde_json::to_value(details).unwrap();
        assert_eq!(json["id"], seeded.document_id.to_string());
        assert_eq!(json["metadata"], metadata);
        assert!(
            json.get("document").is_none(),
            "file fields must remain at the top level"
        );
    }
}
