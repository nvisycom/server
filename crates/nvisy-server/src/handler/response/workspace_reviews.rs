//! Review response types: the review itself, its comments, its timeline events,
//! and its interleaved timeline.

use jiff::Timestamp;
use nvisy_postgres::model::{
    WorkspaceReview as ReviewModel, WorkspaceReviewApproval as ApprovalModel,
    WorkspaceReviewComment as CommentModel, WorkspaceReviewEvent as ReviewEventModel,
};
use nvisy_postgres::query::TimelineEntry;
use nvisy_postgres::types::{RedactionId, ReviewEventKind, ReviewStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AccountRef, Page};

/// Response type for a review: a named discussion on a document with an explicit
/// approval lifecycle (0..N per document, concurrent per audience), opened explicitly. It
/// carries a `reviewStatus`, a `displayName`, its `assignees` (0..N reviewers), their
/// `approvals` (each of one redaction), and the `redactionId` its quorum approved, if
/// any; its stream is a [`WorkspaceReviewEntry`] timeline.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReview {
    /// Unique identifier of the review.
    pub id: Uuid,
    /// Document under review.
    pub document_id: Uuid,
    /// The redaction the review's quorum approved: its output. Present exactly
    /// when the review is `approved`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redaction_id: Option<RedactionId>,
    /// The review's title.
    pub display_name: String,
    /// Account that opened the review.
    pub author: AccountRef,
    /// The review's current status.
    pub review_status: ReviewStatus,
    /// The reviewers assigned to this review (empty when unassigned).
    pub assignees: Vec<AccountRef>,
    /// The assignees' current approvals, oldest first. Each names the redaction
    /// it endorses; the review is approved once enough name the same one.
    pub approvals: Vec<WorkspaceReviewApproval>,
    /// When the review was created.
    pub created_at: Timestamp,
    /// When the review was last updated.
    pub updated_at: Timestamp,
}

/// One assignee's approval of a redaction of the review's document.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewApproval {
    /// The approving assignee.
    pub account_id: Uuid,
    /// The redaction this approval endorses.
    pub redaction_id: RedactionId,
    /// When the assignee approved it.
    pub approved_at: Timestamp,
}

impl WorkspaceReviewApproval {
    /// Creates an approval response from the database model.
    #[must_use]
    pub fn from_model(approval: &ApprovalModel) -> Self {
        Self {
            account_id: approval.account_id,
            redaction_id: RedactionId::from_uuid(approval.redaction_id),
            approved_at: approval.approved_at.into(),
        }
    }
}

/// Paginated response for reviews (the review queue, or a document's reviews).
pub type WorkspaceReviewsPage = Page<WorkspaceReview>;

impl WorkspaceReview {
    /// Creates a review response from the database model, its author, its resolved
    /// assignee references (empty when unassigned), and their approvals.
    #[must_use]
    pub fn from_model(
        review: &ReviewModel,
        author: AccountRef,
        assignees: Vec<AccountRef>,
        approvals: &[ApprovalModel],
    ) -> Self {
        Self {
            id: review.id,
            document_id: review.document_id,
            redaction_id: review.redaction_id.map(RedactionId::from_uuid),
            display_name: review.display_name.clone(),
            author,
            review_status: review.review_status,
            assignees,
            approvals: approvals
                .iter()
                .map(WorkspaceReviewApproval::from_model)
                .collect(),
            created_at: review.created_at.into(),
            updated_at: review.updated_at.into(),
        }
    }
}

/// Response type for a comment: one message within a review's discussion.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceComment {
    /// Unique identifier of the comment.
    pub id: Uuid,
    /// Review this message belongs to.
    pub review_id: Uuid,
    /// Account that wrote the message.
    pub author: AccountRef,
    /// The message text.
    pub body: String,
    /// When the comment was created.
    pub created_at: Timestamp,
    /// When the comment was last updated.
    pub updated_at: Timestamp,
}

impl WorkspaceComment {
    /// Creates a comment response from the database model and the resolved author
    /// reference.
    #[must_use]
    pub fn from_model(comment: CommentModel, author: AccountRef) -> Self {
        Self {
            id: comment.id,
            review_id: comment.review_id,
            author,
            body: comment.body,
            created_at: comment.created_at.into(),
            updated_at: comment.updated_at.into(),
        }
    }
}

/// One non-message entry in a review timeline (opened, renamed, an assignment
/// change, submitted, changes requested, approved, or reopened).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceReviewEvent {
    /// Unique identifier of the event.
    pub id: Uuid,
    /// What happened.
    pub kind: ReviewEventKind,
    /// Account that performed the action; `None` if that account was removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<AccountRef>,
    /// Event-specific detail (the new name, a linked id, an assignee); `None` when
    /// none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<serde_json::Value>,
    /// When the event happened.
    pub created_at: Timestamp,
}

/// Paginated response for a review's activity timeline (its events only).
pub type WorkspaceReviewTimelinePage = Page<WorkspaceReviewEvent>;

impl WorkspaceReviewEvent {
    /// Creates a review-event response from the database model and the resolved
    /// actor reference (absent if the actor's account was removed).
    #[must_use]
    pub fn from_model(event: ReviewEventModel, actor: Option<AccountRef>) -> Self {
        Self {
            id: event.id,
            kind: event.kind,
            actor,
            target: event.target,
            created_at: event.created_at.into(),
        }
    }
}

/// One entry in a review's timeline: either a message or a lifecycle event, tagged
/// so a client renders them interleaved in order.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkspaceReviewEntry {
    /// A message posted in the review.
    Comment(WorkspaceComment),
    /// A lifecycle event.
    Event(WorkspaceReviewEvent),
}

impl From<TimelineEntry> for WorkspaceReviewEntry {
    fn from(entry: TimelineEntry) -> Self {
        match entry {
            TimelineEntry::Comment(row) => {
                Self::Comment(WorkspaceComment::from_model(row.item, row.account.into()))
            }
            TimelineEntry::Event(row) => Self::Event(WorkspaceReviewEvent::from_model(
                row.item,
                row.account.map(Into::into),
            )),
        }
    }
}

/// Paginated response for a review's interleaved timeline (comments + events).
pub type WorkspaceTimelinePage = Page<WorkspaceReviewEntry>;
