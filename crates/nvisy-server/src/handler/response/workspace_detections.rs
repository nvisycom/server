//! `WorkspaceDetection` response types.

use elide_runtime::review::EditSet;
use jiff::Timestamp;
use nvisy_postgres::model::{
    WorkspaceDetection as DetectionModel, WorkspaceDetectionEdit as EditModel,
};
use nvisy_postgres::query::{DetectionDocuments, DetectionListRow, DetectionPolicy};
use nvisy_postgres::types::{
    DetectionId, DetectionMetadata, DetectionStatus, PolicyKind, WithAccountRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AccountRef, Page, WorkspaceRef};
use crate::domain::output::WithPolicies;

/// Response type for a detection.
///
/// A detection is addressed by its own opaque id; the workspace handle is carried
/// for context. Redacted outputs are not here — a detection produces many
/// redactions, each fetched from its `redactions` endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetection {
    /// Opaque identifier of the detection.
    pub id: DetectionId,
    /// The workspace it belongs to.
    #[serde(flatten)]
    pub workspace: WorkspaceRef,
    /// Source document this detection analyzes.
    pub input_document_id: Uuid,
    /// Display name of the source document, for showing the detection without a
    /// separate file lookup. `None` if the file was removed (e.g. by retention).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_document_name: Option<String>,
    /// Account that triggered the detection.
    pub triggered_by: AccountRef,
    /// Current detection status.
    ///
    /// The detections are available to fetch from the detection's `analysis`
    /// endpoint once this reaches `complete`.
    pub status: DetectionStatus,
    /// Human-readable failure reason, present only when the detection `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Non-encrypted metadata for filtering/display.
    pub metadata: DetectionMetadata,
    /// The policies the analysis ran under, at the versions it ran, by display
    /// name. Empty until the analysis completes.
    pub policies: Vec<WorkspaceDetectionPolicy>,
    /// The reviewer decisions applied over the base analysis at redact time, one
    /// per entry, each with the reviewer who last set it, oldest first. Together
    /// they are the detection's edits: join every entry's `edit` into one set to
    /// revise and send them back. A retag setting both a label and a location is
    /// two entries, one per field, so each field is credited to whoever set it.
    pub edits: Vec<WorkspaceDetectionEdit>,
    /// Optimistic-concurrency version of `edits`; echo it back on an edit PATCH so a
    /// stale write is rejected rather than overwriting a concurrent edit.
    pub edit_set_rev: i32,
    /// When the detection started.
    pub started_at: Timestamp,
    /// When the detection completed analysis.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
}

/// A policy a detection ran under, at the version it ran.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetectionPolicy {
    /// The policy's id.
    pub id: Uuid,
    /// The policy's display name now. A derived policy's is a content hash,
    /// not a name to show.
    pub display_name: String,
    /// How the policy came to exist: `derived` when minted from the label list
    /// the detection was started with, `authored` otherwise.
    pub kind: PolicyKind,
    /// The version the analysis ran.
    pub version_number: i32,
}

impl From<DetectionPolicy> for WorkspaceDetectionPolicy {
    fn from(policy: DetectionPolicy) -> Self {
        Self {
            id: policy.policy_id,
            display_name: policy.display_name,
            kind: policy.kind,
            version_number: policy.version_number,
        }
    }
}

/// One reviewer decision on a detection, with the reviewer who last set it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetectionEdit {
    /// The decision, as an edit set holding exactly one edit.
    pub edit: EditSet,
    /// The reviewer who last set it; the redaction audit names them as its actor.
    pub author: AccountRef,
    /// When it was last set.
    pub updated_at: Timestamp,
}

/// Compact detection list item. Full metadata and reviewer edits are available
/// from the individual detection endpoint.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDetectionSummary {
    /// Detection identifier.
    pub id: DetectionId,
    /// The workspace it belongs to.
    #[serde(flatten)]
    pub workspace: WorkspaceRef,
    /// Input document identifier.
    pub input_document_id: Uuid,
    /// Input display name, omitted if the document was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_document_name: Option<String>,
    /// Account that started the detection.
    pub triggered_by: AccountRef,
    /// Current execution status.
    pub status: DetectionStatus,
    /// Failure reason when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Free-form tags attached to the detection (empty when none).
    pub tags: Vec<String>,
    /// The policies the analysis ran under, at the versions it ran, by display
    /// name. Empty until the analysis completes.
    pub policies: Vec<WorkspaceDetectionPolicy>,
    /// When the detection started.
    pub started_at: Timestamp,
    /// When analysis finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
    /// Whether intermediate bytes are retained.
    pub has_intermediate: bool,
    /// Number of live redacted output files in the artifacts view.
    pub redacted_output_count: i64,
}

impl WorkspaceDetectionSummary {
    /// Builds a compact response from a listed detection and its policies.
    pub fn from_listed(listed: WithPolicies<DetectionListRow>, workspace: WorkspaceRef) -> Self {
        let WithPolicies {
            item: row,
            policies,
        } = listed;
        Self {
            id: DetectionId::from_uuid(row.detection.id),
            workspace,
            input_document_id: row.detection.input_document_id,
            input_document_name: row.input_document_name,
            triggered_by: row.account.into(),
            status: row.detection.status,
            error: row.detection.error,
            tags: row
                .detection
                .tags
                .map(|tags| tags.or_default())
                .unwrap_or_default(),
            policies: policies.into_iter().map(Into::into).collect(),
            started_at: row.detection.started_at.into(),
            completed_at: row.detection.completed_at.map(Into::into),
            has_intermediate: row.detection.has_intermediate,
            redacted_output_count: row.detection.redacted_output_count,
        }
    }
}

/// Paginated response containing compact detection summaries.
pub type WorkspaceDetectionsPage = Page<WorkspaceDetectionSummary>;

impl WorkspaceDetection {
    /// Creates a detection response from the database model, the owning workspace
    /// id and handle, the triggering account, the resolved input file display
    /// name, the reviewer decisions, and the policies the analysis ran under.
    pub fn from_model(
        detection: &DetectionModel,
        workspace: WorkspaceRef,
        triggered_by: AccountRef,
        files: DetectionDocuments,
        edits: Vec<WithAccountRef<EditModel>>,
        policies: Vec<DetectionPolicy>,
    ) -> Self {
        // Surface the failure reason (written to metadata.error by the worker /
        // enqueue-failure path) as a dedicated field for a failed detection.
        let metadata = detection.metadata.or_default();
        let error = metadata.error.clone();
        // Each decision is stored opaquely as JSON; present it typed when it decodes,
        // and omit it (rather than surface a raw blob) if a stored shape no longer
        // does. Redacting with one that does not decode fails instead.
        let edits = edits
            .into_iter()
            .filter_map(|row| {
                let edit = serde_json::from_value(row.item.edit.as_value().clone()).ok()?;
                Some(WorkspaceDetectionEdit {
                    edit,
                    author: row.account.into(),
                    updated_at: row.item.updated_at.into(),
                })
            })
            .collect();

        Self {
            id: DetectionId::from_uuid(detection.id),
            workspace,
            input_document_id: detection.input_document_id,
            input_document_name: files.input,
            triggered_by,
            status: detection.status,
            error,
            metadata,
            policies: policies.into_iter().map(Into::into).collect(),
            edits,
            edit_set_rev: detection.edit_set_rev,
            started_at: detection.started_at.into(),
            completed_at: detection.completed_at.map(Into::into),
        }
    }
}

/// A detection run with its artifacts: the input, the intermediate, and the
/// redacted outputs produced from it.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DetectionTree {
    /// Detection run represented by this tree.
    pub detection_id: DetectionId,
    /// Input document metadata, omitted if the document was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<DetectionArtifactInput>,
    /// Intermediate artifact availability; no artifact content is embedded.
    pub intermediate: DetectionArtifactIntermediate,
    /// Live redacted output documents, newest first.
    pub redacted_outputs: Vec<DetectionArtifactOutput>,
}

/// The detection's input file.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DetectionArtifactInput {
    /// Document identifier used by the document endpoints.
    pub id: Uuid,
    /// Display name.
    pub display_name: String,
}

/// Availability of the detection's intermediate artifact.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DetectionArtifactIntermediate {
    /// True while the intermediate's bytes are retained.
    pub available: bool,
}

/// A redacted file produced from the detection.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DetectionArtifactOutput {
    /// The redaction pass that produced this file.
    pub redaction_id: nvisy_postgres::types::RedactionId,
    /// Document identifier used by the document endpoints.
    pub document_id: Uuid,
    /// Display name.
    pub display_name: String,
    /// File extension without a dot.
    pub extension: String,
    /// Plaintext size in bytes.
    pub size: i64,
}

impl From<nvisy_postgres::query::DetectionTreeRow> for DetectionTree {
    fn from(artifacts: nvisy_postgres::query::DetectionTreeRow) -> Self {
        Self {
            detection_id: DetectionId::from_uuid(artifacts.detection_id),
            input: artifacts
                .input_document_name
                .map(|name| DetectionArtifactInput {
                    id: artifacts.input_document_id,
                    display_name: name,
                }),
            intermediate: DetectionArtifactIntermediate {
                available: artifacts.intermediate_available,
            },
            redacted_outputs: artifacts
                .redacted_outputs
                .into_iter()
                .map(|output| DetectionArtifactOutput {
                    redaction_id: nvisy_postgres::types::RedactionId::from_uuid(
                        output.redaction_id,
                    ),
                    document_id: output.document_id,
                    display_name: output.display_name,
                    extension: output.extension,
                    size: output.size,
                })
                .collect(),
        }
    }
}

/// Detection trees paginated by detection, with complete children for each root.
pub type DetectionTreesPage = Page<DetectionTree>;
