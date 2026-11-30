//! Review request types: open a review, rename it, address one by id, post and
//! edit comments, approve a redaction, assign/unassign, and filter the review
//! queue.

use garde::Validate;
use nvisy_postgres::types::{DocumentReviewFilter, RedactionId, ReviewStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::extract::normalize::{trimmed, trimmed_opt};
use crate::extract::validators::NonBlank;

/// Path parameters addressing one review by its id.
#[must_use]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewPathParams {
    /// Unique identifier of the review.
    pub review_id: Uuid,
}

/// Request payload to open a review on a document.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct CreateWorkspaceReview {
    /// The review's title (1-255 characters).
    #[serde(deserialize_with = "trimmed")]
    #[garde(length(chars, min = 1, max = 255), pattern(NonBlank))]
    pub display_name: String,
}

/// Request payload to approve a review: the redaction the reviewer endorses.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct ApproveWorkspaceReview {
    /// The redaction of the review's document being approved. Once enough
    /// reviewers approve the same redaction, it becomes the review's output.
    pub redaction_id: RedactionId,
}

/// Request payload to rename a review (set its title).
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct RenameWorkspaceReview {
    /// The new title (1-255 characters). Omitting the field leaves the current
    /// title unchanged.
    #[serde(
        default,
        deserialize_with = "trimmed_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[garde(length(chars, min = 1, max = 255), pattern(NonBlank))]
    pub display_name: Option<String>,
}

/// Path parameters addressing a reviewer assignment on a review.
#[must_use]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewAssigneePathParams {
    /// Unique identifier of the review.
    pub review_id: Uuid,
    /// Account id of the reviewer to assign or unassign.
    pub account_id: Uuid,
}

/// Path parameters addressing one comment by its id.
#[must_use]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceCommentPathParams {
    /// Unique identifier of the comment.
    pub comment_id: Uuid,
}

/// Request payload to post a comment (message) in a review.
///
/// `@username` mentions in the body notify those workspace members.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct CreateWorkspaceComment {
    /// The comment text (1-10000 characters).
    #[serde(deserialize_with = "trimmed")]
    #[garde(length(chars, min = 1, max = 10_000), pattern(NonBlank))]
    pub body: String,
}

/// Request payload to edit a comment's body.
#[must_use]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWorkspaceComment {
    /// The new comment text (1-10000 characters).
    #[serde(deserialize_with = "trimmed")]
    #[garde(length(chars, min = 1, max = 10_000), pattern(NonBlank))]
    pub body: String,
}

/// Query parameters for listing a workspace's reviews (the review queue).
///
/// Every field is an optional filter; unset fields impose no constraint. Accounts
/// are addressed by id.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewsQuery {
    /// Filter to the reviews of a specific document.
    pub document_id: Option<Uuid>,
    /// Filter by the review's opening author (account id).
    pub author: Option<Uuid>,
    /// Filter by the assigned reviewer (account id).
    pub assignee: Option<Uuid>,
    /// Filter by review status.
    pub review_status: Option<ReviewStatus>,
    /// Filter to the reviews awaiting this account's approval (account id): it
    /// is assigned, the review is `in_review` or `partially_approved`, and it has
    /// not approved yet.
    pub awaiting_approval_by: Option<Uuid>,
}

impl WorkspaceReviewsQuery {
    /// Builds the repository filter. All fields are ids passed straight through; a
    /// nonexistent id simply matches no rows.
    #[must_use]
    pub fn into_filter(self) -> DocumentReviewFilter {
        DocumentReviewFilter {
            document_id: self.document_id,
            author_account_id: self.author,
            assignee_account_id: self.assignee,
            review_status: self.review_status,
            awaiting_approval_by: self.awaiting_approval_by,
        }
    }
}
