//! Review timeline event-kind enumeration.

use super::db_enum;

db_enum! {
    /// The kind of a non-message entry in a review's timeline.
    ///
    /// Corresponds to the `REVIEW_EVENT_KIND` `PostgreSQL` enum. A review's stream
    /// interleaves comments (messages) with these events: the lifecycle (opened,
    /// renamed, submitted, changes requested, approved, reopened) and assignment
    /// changes.
    pub enum ReviewEventKind = "crate::schema::sql_types::ReviewEventKind" {
        /// The review was opened.
        Opened = "review.opened",
        /// The review's display name was changed.
        Renamed = "review.renamed",
        /// The review was assigned to a reviewer.
        Assigned = "review.assigned",
        /// A reviewer was unassigned.
        Unassigned = "review.unassigned",
        /// The review was submitted (or resubmitted) for review.
        Submitted = "review.submitted",
        /// A reviewer requested changes.
        ChangesRequested = "review.changes_requested",
        /// A reviewer approved one redaction of the review's document (quorum may
        /// require more approvals of it). Its target carries that redaction id.
        Approved = "review.approved",
        /// An approved review was reopened (back to `in_review`).
        Reopened = "review.reopened",
    }
}
