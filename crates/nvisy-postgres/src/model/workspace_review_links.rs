//! Review link models: the many-to-many rows tying a review to its reviewers, and
//! each reviewer's approval of one specific redaction.

use diesel::prelude::*;
use jiff_diesel::Timestamp;
use uuid::Uuid;

use crate::schema::{workspace_review_approvals, workspace_review_assignees};

/// A link assigning an account as a reviewer of a review.
#[derive(Debug, Clone, Insertable)]
#[diesel(table_name = workspace_review_assignees)]
#[diesel(check_for_backend(diesel::pg::Pg))]
#[must_use]
pub struct NewReviewAssignee {
    /// The review.
    pub review_id: Uuid,
    /// The assigned reviewer.
    pub account_id: Uuid,
}

/// An assignee's approval of one redaction of the review's document. At most one
/// per assignee; approving another redaction replaces it.
#[derive(Debug, Clone, PartialEq, Queryable, Selectable, Insertable)]
#[diesel(table_name = workspace_review_approvals)]
#[diesel(check_for_backend(diesel::pg::Pg))]
pub struct WorkspaceReviewApproval {
    /// The review.
    pub review_id: Uuid,
    /// The approving assignee.
    pub account_id: Uuid,
    /// The redaction this approval endorses.
    pub redaction_id: Uuid,
    /// When the assignee approved it.
    pub approved_at: Timestamp,
}
