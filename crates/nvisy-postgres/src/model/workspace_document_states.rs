//! Document state model: what an original document's detections, redactions,
//! and reviews add up to.

use diesel::prelude::*;
use jiff_diesel::Timestamp;
use uuid::Uuid;

use crate::schema::workspace_document_states;
use crate::types::DocumentStage;

/// What a live original document's detections, redactions, and reviews add up
/// to. Database triggers keep it current; nothing writes it from Rust. A
/// redacted or deleted document has none.
#[derive(Debug, Clone, PartialEq, Queryable, Selectable)]
#[diesel(table_name = workspace_document_states)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct WorkspaceDocumentState {
    /// The document.
    pub document_id: Uuid,
    /// Where it stands in its workflow.
    pub stage: DocumentStage,
    /// Its latest live detection, by when it started.
    pub latest_detection_id: Option<Uuid>,
    /// Whether any live detection of it has a live redaction.
    pub has_redaction: bool,
    /// Whether a review of it awaits a decision: in review, changes requested,
    /// or partially approved.
    pub has_open_review: bool,
    /// The live output of its latest approved review, by when that review
    /// reached its quorum.
    pub approved_redaction_id: Option<Uuid>,
    /// When that review reached its quorum. Every other redaction made before
    /// it is superseded.
    pub approved_at: Option<Timestamp>,
}
