//! Workspace detection edit model: one reviewer decision about a detection.
//!
//! A detection's edits are its rows here, each holding one decision and the
//! reviewer who last set it. Redaction applies each reviewer's decisions under
//! their own account, so every audit event names the person who decided it.

use diesel::prelude::*;
use jiff_diesel::Timestamp;
use uuid::Uuid;

use crate::schema::workspace_detection_edits;
use crate::types::Json;

/// One reviewer decision about a detection.
#[derive(Debug, Clone, PartialEq, Queryable, Selectable)]
#[diesel(table_name = workspace_detection_edits)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct WorkspaceDetectionEdit {
    /// Detection the decision is about.
    pub detection_id: Uuid,
    /// What the decision is about, derived by the server from the edit.
    pub decision_key: String,
    /// Reviewer who last set the decision.
    pub account_id: Uuid,
    /// The decision, as an engine `EditSet` holding exactly one edit. Stored
    /// opaquely here; the engine type lives in the server layer.
    pub edit: Json<serde_json::Value>,
    /// When the decision was first set.
    pub created_at: Timestamp,
    /// When the decision was last set.
    pub updated_at: Timestamp,
}

/// A decision to store for a detection, keyed by what it is about.
#[derive(Debug, Clone, PartialEq)]
pub struct NewDetectionDecision {
    /// What the decision is about.
    pub decision_key: String,
    /// The decision, as an engine `EditSet` holding exactly one edit.
    pub edit: Json<serde_json::Value>,
}
