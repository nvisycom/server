//! Review status enumeration: the lifecycle state of a document review.

use super::db_enum;

db_enum! {
    /// The lifecycle state of a review (a reviewer-opened discussion thread on a
    /// document).
    ///
    /// Corresponds to the `REVIEW_STATUS` `PostgreSQL` enum. The state is driven by
    /// explicit reviewer decisions, not by assignment: a review opens at `Draft`;
    /// `submit` moves it to `InReview`; a reviewer can `request-changes`
    /// (`ChangesRequested`, from which `submit` returns it to `InReview`) or
    /// `approve`. Each approval names one redaction of the document, and only
    /// approvals of the same redaction count toward the workspace's required
    /// number. Requesting changes and reopening clear every approval. Unassigning
    /// an approver deletes their approval, which can only demote the review.
    pub enum ReviewStatus: Default = Draft, "crate::schema::sql_types::ReviewStatus" {
        /// Opened, edits being assembled; `submit` sends it for review.
        Draft = "draft",
        /// Submitted and awaiting a reviewer decision.
        InReview = "in_review",
        /// A reviewer requested changes; `submit` returns it to `InReview`.
        ChangesRequested = "changes_requested",
        /// At least one approval is in, but no redaction has the required number
        /// of approvals yet. Only reachable when the workspace requires two or
        /// more. Approvals of different redactions do not combine.
        PartiallyApproved = "partially_approved",
        /// Signed off: one redaction has the required number of approvals, and
        /// it is the review's output (`redactionId`). Reopening returns the review
        /// to `InReview`.
        Approved = "approved",
    }
}

#[cfg(test)]
mod tests {
    use super::ReviewStatus::{self, Draft};

    #[test]
    fn default_is_draft() {
        assert_eq!(ReviewStatus::default(), Draft);
    }
}
