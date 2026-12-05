-- Revert the review tables and their enum types.
-- Objects are dropped in reverse order of creation (children reference reviews).

DROP TRIGGER IF EXISTS workspace_review_approvals_document_state ON workspace_review_approvals;
DROP TRIGGER IF EXISTS workspace_reviews_document_state ON workspace_reviews;
DROP TRIGGER IF EXISTS workspace_redactions_document_state ON workspace_redactions;
DROP TRIGGER IF EXISTS workspace_detections_document_state ON workspace_detections;
DROP TRIGGER IF EXISTS workspace_documents_state ON workspace_documents;
DROP FUNCTION IF EXISTS trigger_workspace_review_approval_document_state();
DROP FUNCTION IF EXISTS trigger_workspace_review_document_state();
DROP FUNCTION IF EXISTS trigger_workspace_redaction_document_state();
DROP FUNCTION IF EXISTS trigger_workspace_detection_document_state();
DROP FUNCTION IF EXISTS trigger_workspace_document_state();
DROP FUNCTION IF EXISTS refresh_workspace_document_state(UUID);
DROP TABLE IF EXISTS workspace_document_states;
DROP TYPE IF EXISTS DOCUMENT_STAGE;

DROP TABLE IF EXISTS workspace_review_events;
DROP TABLE IF EXISTS workspace_review_approvals;
DROP TABLE IF EXISTS workspace_review_assignees;
DROP TABLE IF EXISTS workspace_review_comments;
DROP TABLE IF EXISTS workspace_reviews;

DROP TYPE IF EXISTS REVIEW_EVENT_KIND;
DROP TYPE IF EXISTS REVIEW_STATUS;

-- The review.* / comment.* labels this migration adds to ACTIVITY_TYPE,
-- WEBHOOK_EVENT, and NOTIFICATION_EVENT stay: Postgres has no
-- ALTER TYPE ... DROP VALUE, and an unused label is inert.
