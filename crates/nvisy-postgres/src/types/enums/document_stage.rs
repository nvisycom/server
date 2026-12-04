//! Document stage enumeration: where an original document stands in its
//! workflow.

use super::db_enum;

db_enum! {
    /// Where an original document stands in its workflow.
    ///
    /// Corresponds to the `DOCUMENT_STAGE` `PostgreSQL` enum. Database
    /// triggers keep each live original's stage current from its latest live
    /// detection, its reviews, and its redactions. A redacted document has
    /// none.
    pub enum DocumentStage {
        /// It has no live detection.
        Uploaded = "uploaded",
        /// Its latest detection has not finished.
        Detecting = "detecting",
        /// Its latest detection failed.
        Failed = "failed",
        /// Its latest detection finished, and nothing below holds.
        Detected = "detected",
        /// Its latest detection has a live redaction.
        Redacted = "redacted",
        /// A review of it awaits a decision: in review, changes requested, or
        /// partially approved.
        InReview = "in_review",
        /// Its latest approved review approved a live redaction of its latest
        /// detection.
        Approved = "approved",
    }
}
