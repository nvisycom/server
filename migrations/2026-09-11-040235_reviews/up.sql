-- Document reviews: a discussion on a document, with an explicit approval workflow.
--
-- A review is the unit of collaboration on a document: a named discussion (an
-- author, a title, a stream of comments and timeline events) with a decision-driven
-- approval lifecycle layered on top. A document has 0..N reviews — none when someone
-- works alone, and possibly several at once, one per audience. A review is anchored
-- to its document. Each approval names the redaction it endorses, so sign-off is
-- always of one concrete, immutable output, and the redaction a quorum approved is
-- the review's output. Its activity (comments, status changes, assignment,
-- approvals) is one timeline in workspace_review_events.
--
-- This subsystem sits on top of documents, detections, and redactions (all
-- introduced by earlier migrations).

-- The state of a review. A decision-driven approval workflow: a review opens at
-- `draft`, moves to `in_review` on submit, and `approved` once enough reviewers
-- approve. A reviewer can request changes (`changes_requested`), the author
-- resubmits, and a partially-approved review (`partially_approved`, reachable only
-- when a workspace requires two or more approvals) awaits the remaining approvals.
-- The state is set by reviewer decisions, not by assignment.
CREATE TYPE REVIEW_STATUS AS ENUM (
    'draft',              -- Opened, edits being assembled; submit sends it for review
    'in_review',          -- Submitted, awaiting a decision
    'changes_requested',  -- A reviewer pushed back; resubmit returns it to in_review
    'partially_approved', -- Some but not all required approvals in (min_approvals >= 2)
    'approved'            -- Signed off; the approved redaction is the output
);

COMMENT ON TYPE REVIEW_STATUS IS 'The state of a review: draft, in_review, changes_requested, partially_approved, or approved.';

-- Reviews: a named discussion on a document with an approval lifecycle. A document
-- has 0..N reviews, which may run concurrently (one per audience). A review is
-- anchored to its document and carries its state and the redaction its quorum
-- approved; its assignees, their approvals, comments, and timeline events belong
-- to it.
CREATE TABLE workspace_reviews (
    -- Primary identifier
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- References. Denormalized workspace scope and the document under review. The
    -- document is referenced with its workspace against workspace_documents
    -- (workspace_id, id), so the denormalized workspace_id must match the
    -- document's own; removing the document cascades the review away.
    workspace_id        UUID        NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    document_id         UUID        NOT NULL,

    -- The redaction the review's quorum approved: its output. Set exactly when the
    -- review reaches `approved`, and cleared when it leaves that state. ON DELETE SET
    -- NULL keeps the review when the redaction is hard-deleted.
    redaction_id        UUID        DEFAULT NULL REFERENCES workspace_redactions (id) ON DELETE SET NULL,

    -- The account that opened the review. If it is removed, the review goes too.
    author_account_id   UUID        NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,

    -- Human-readable title (like a GitHub issue title). Required. Renaming it
    -- records a review.renamed timeline event.
    display_name        TEXT        NOT NULL,
    CONSTRAINT workspace_reviews_display_name_length CHECK (length(trim(display_name)) BETWEEN 1 AND 255),

    -- The review state, and the whole lifecycle: a review opens at `draft`, moves to
    -- `in_review` on submit, through `changes_requested` / `partially_approved`, and
    -- `approved` once enough reviewers approve. State is set by explicit reviewer
    -- decisions; approvals are rows in workspace_review_approvals.
    review_status       REVIEW_STATUS NOT NULL DEFAULT 'draft',

    -- Lifecycle timestamps
    created_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    deleted_at          TIMESTAMPTZ DEFAULT NULL,
    CONSTRAINT workspace_reviews_updated_after_created CHECK (updated_at >= created_at),
    CONSTRAINT workspace_reviews_deleted_after_created CHECK (deleted_at IS NULL OR deleted_at >= created_at),

    -- A document may have many concurrent reviews, one per audience.
    CONSTRAINT workspace_reviews_document_fkey FOREIGN KEY (workspace_id, document_id)
        REFERENCES workspace_documents (workspace_id, id) ON DELETE CASCADE
);

-- A document's reviews, newest first (backs the per-document review listing).
CREATE INDEX workspace_reviews_document_idx
    ON workspace_reviews (document_id, created_at DESC)
    WHERE deleted_at IS NULL;

-- The review queue: a workspace's reviews by status, newest first (backs the
-- status-filtered listing and the review queue).
CREATE INDEX workspace_reviews_workspace_idx
    ON workspace_reviews (workspace_id, review_status, created_at DESC)
    WHERE deleted_at IS NULL;

-- Keep updated_at current on every row modification.
SELECT setup_updated_at('workspace_reviews');

COMMENT ON TABLE workspace_reviews IS 'A named discussion on a document with an approval lifecycle (0..N per document, concurrent per audience). Anchored to its document; its output is the redaction its quorum approved; owns its assignees, approvals, comments, and timeline.';
COMMENT ON COLUMN workspace_reviews.id IS 'Unique review identifier';
COMMENT ON COLUMN workspace_reviews.workspace_id IS 'Denormalized workspace scope';
COMMENT ON COLUMN workspace_reviews.document_id IS 'Document under review (a document may have many concurrent reviews, one per audience)';
COMMENT ON COLUMN workspace_reviews.redaction_id IS 'The redaction the quorum approved (the output); set exactly while the review is approved';
COMMENT ON COLUMN workspace_reviews.author_account_id IS 'Account that opened the review';
COMMENT ON COLUMN workspace_reviews.display_name IS 'Human-readable title (1-255 chars)';
COMMENT ON COLUMN workspace_reviews.review_status IS 'Review state and lifecycle (draft/in_review/changes_requested/partially_approved/approved)';
COMMENT ON COLUMN workspace_reviews.created_at IS 'Timestamp when the review was opened';
COMMENT ON COLUMN workspace_reviews.updated_at IS 'Timestamp of the last update';
COMMENT ON COLUMN workspace_reviews.deleted_at IS 'Soft-deletion timestamp; NULL means live';

-- Review comments: one message within a review's discussion.
CREATE TABLE workspace_review_comments (
    -- Primary identifier
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- The comment this one answers, when it is a reply: for an assistant reply,
    -- the message that addressed the assistant; NULL for an ordinary message. A
    -- unique index below allows at most one live reply per parent, so a
    -- redelivered assistant job cannot post a second reply. A reply is deleted
    -- with the parent it answers (CASCADE), so a hard-deleted parent never leaves
    -- an orphan reply promoted to a root message.
    parent_id           UUID        DEFAULT NULL REFERENCES workspace_review_comments (id) ON DELETE CASCADE,

    -- The review this message belongs to; deleting the review removes its comments
    -- (CASCADE), so deleting a review takes its messages. Workspace scope is the
    -- review's (comment -> review -> workspace), not duplicated here.
    review_id           UUID        NOT NULL REFERENCES workspace_reviews (id) ON DELETE CASCADE,

    -- The message author. If their account is removed, their comments go with it.
    author_account_id   UUID        NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,

    -- The message text.
    body                TEXT        NOT NULL,
    CONSTRAINT workspace_review_comments_body_length CHECK (length(trim(body)) BETWEEN 1 AND 10000),

    -- Lifecycle timestamps
    created_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    deleted_at          TIMESTAMPTZ DEFAULT NULL,
    CONSTRAINT workspace_review_comments_updated_after_created CHECK (updated_at >= created_at),
    CONSTRAINT workspace_review_comments_deleted_after_created CHECK (deleted_at IS NULL OR deleted_at >= created_at)
);

-- A review's messages, oldest first (a discussion reads top to bottom).
CREATE INDEX workspace_review_comments_review_idx
    ON workspace_review_comments (review_id, created_at)
    WHERE deleted_at IS NULL;

-- At most one live reply per parent comment: a redelivered assistant job
-- re-inserting its reply hits this and is treated as already answered, so the
-- assistant never double-replies to one mention.
CREATE UNIQUE INDEX workspace_review_comments_parent_unique_idx
    ON workspace_review_comments (parent_id)
    WHERE parent_id IS NOT NULL AND deleted_at IS NULL;

-- Keep updated_at current on every row modification.
SELECT setup_updated_at('workspace_review_comments');

COMMENT ON TABLE workspace_review_comments IS 'One message within a review''s discussion.';
COMMENT ON COLUMN workspace_review_comments.id IS 'Unique comment identifier';
COMMENT ON COLUMN workspace_review_comments.parent_id IS 'For a reply, the comment it answers; NULL otherwise (one live reply per parent)';
COMMENT ON COLUMN workspace_review_comments.review_id IS 'Review this message belongs to';
COMMENT ON COLUMN workspace_review_comments.author_account_id IS 'Account that wrote the message';
COMMENT ON COLUMN workspace_review_comments.body IS 'Message text (1-10000 chars)';
COMMENT ON COLUMN workspace_review_comments.created_at IS 'Timestamp when the comment was posted';
COMMENT ON COLUMN workspace_review_comments.updated_at IS 'Timestamp of the last edit';
COMMENT ON COLUMN workspace_review_comments.deleted_at IS 'Soft-deletion timestamp; NULL means live';

-- Review assignees: the reviewers responsible for a review (0..N). Assignment is
-- metadata (who is responsible) and does not change the review's status; an
-- assignee's approval is a row in workspace_review_approvals.
CREATE TABLE workspace_review_assignees (
    review_id   UUID NOT NULL REFERENCES workspace_reviews (id) ON DELETE CASCADE,
    account_id  UUID NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (review_id, account_id)
);

-- A reviewer's assigned reviews (backs the "my reviews" queue).
CREATE INDEX workspace_review_assignees_account_idx
    ON workspace_review_assignees (account_id);

COMMENT ON TABLE workspace_review_assignees IS 'The reviewers assigned to a review (many-to-many, 0..N). Their approvals are in workspace_review_approvals.';
COMMENT ON COLUMN workspace_review_assignees.review_id IS 'The review';
COMMENT ON COLUMN workspace_review_assignees.account_id IS 'The assigned reviewer';
COMMENT ON COLUMN workspace_review_assignees.created_at IS 'When the reviewer was assigned';

-- Review approvals: an assignee's approval of one specific redaction of the
-- review's document. A redaction is immutable (one detection and its edits at the
-- time it was made), so an approval always endorses exactly the output the reviewer
-- saw. The review reaches `approved` once as many assignees as the workspace's
-- min_approvals approve the same redaction. At most one approval per assignee:
-- approving another redaction moves it. Requesting changes or reopening deletes the
-- review's approvals; unassigning a reviewer, or hard-deleting the redaction,
-- deletes theirs.
CREATE TABLE workspace_review_approvals (
    -- The approving assignee, referenced as their assignee row: unassigning the
    -- reviewer deletes their approval with it.
    review_id           UUID        NOT NULL,
    account_id          UUID        NOT NULL,

    -- The redaction this approval endorses. Hard-deleting it deletes the approval.
    redaction_id        UUID        NOT NULL REFERENCES workspace_redactions (id) ON DELETE CASCADE,

    -- When the assignee approved it.
    approved_at         TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,

    PRIMARY KEY (review_id, account_id),
    CONSTRAINT workspace_review_approvals_assignee_fkey FOREIGN KEY (review_id, account_id)
        REFERENCES workspace_review_assignees (review_id, account_id) ON DELETE CASCADE
);

-- A review's approvals per redaction (backs the quorum count).
CREATE INDEX workspace_review_approvals_redaction_idx
    ON workspace_review_approvals (review_id, redaction_id);

COMMENT ON TABLE workspace_review_approvals IS 'An assignee approval of one specific redaction; the review is approved once min_approvals assignees approve the same redaction.';
COMMENT ON COLUMN workspace_review_approvals.review_id IS 'The review';
COMMENT ON COLUMN workspace_review_approvals.account_id IS 'The approving assignee';
COMMENT ON COLUMN workspace_review_approvals.redaction_id IS 'The redaction this approval endorses';
COMMENT ON COLUMN workspace_review_approvals.approved_at IS 'When the assignee approved it';

-- Kind of a review timeline event (a non-message entry in a review's stream): the
-- lifecycle (opened, renamed, submitted, changes requested, approved, reopened) and
-- the surrounding workflow (assignment changes). The approved event's target
-- carries the approved redaction id.
-- Comments are the message entries; these are everything else in the one timeline.
CREATE TYPE REVIEW_EVENT_KIND AS ENUM (
    'review.opened',            -- The review was opened
    'review.renamed',           -- The review's display name was changed
    'review.assigned',          -- The review was assigned to a reviewer
    'review.unassigned',        -- A reviewer was unassigned
    'review.submitted',         -- The review was submitted (or resubmitted) for review
    'review.changes_requested', -- A reviewer requested changes
    'review.approved',          -- A reviewer approved (its target holds the approved redaction id)
    'review.reopened'           -- An approved review was reopened (back to in_review)
);

COMMENT ON TYPE REVIEW_EVENT_KIND IS 'The kind of a non-message entry in a review timeline: the lifecycle (opened, renamed, submitted, changes_requested, approved, reopened) and the workflow (assigned/unassigned).';

-- Review timeline events: the non-message entries in a review's stream. Immutable —
-- an event is a fact that happened, so there is no update or soft-delete; deleting
-- the review removes them. The reader merges these with the review's comments into
-- one timeline.
CREATE TABLE workspace_review_events (
    -- Primary identifier
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- The review this event belongs to; deleting the review removes its events.
    -- Workspace scope is the review's (event -> review -> workspace), not
    -- duplicated here.
    review_id           UUID        NOT NULL REFERENCES workspace_reviews (id) ON DELETE CASCADE,

    -- What happened.
    kind                REVIEW_EVENT_KIND NOT NULL,

    -- Who did it. If their account is removed, keep the event but forget the actor
    -- (the transition still happened).
    actor_account_id    UUID        DEFAULT NULL REFERENCES accounts (id) ON DELETE SET NULL,

    -- Event-specific detail, when any: the new name for a rename, the approved
    -- redaction id, or the assignee for an assign. NULL otherwise.
    target              JSONB       DEFAULT NULL,
    CONSTRAINT workspace_review_events_target_size CHECK (target IS NULL OR length(target::TEXT) <= 8192),

    -- When it happened (events are immutable, so only a creation timestamp).
    created_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp
);

-- A review's timeline events, oldest first (merged with comments by the reader).
CREATE INDEX workspace_review_events_review_idx
    ON workspace_review_events (review_id, created_at);

COMMENT ON TABLE workspace_review_events IS 'An immutable non-message entry in a review timeline: the lifecycle (opened, renamed, submitted, changes_requested, approved, reopened) and the workflow (assigned/unassigned).';
COMMENT ON COLUMN workspace_review_events.id IS 'Unique event identifier';
COMMENT ON COLUMN workspace_review_events.review_id IS 'Review this event belongs to';
COMMENT ON COLUMN workspace_review_events.kind IS 'What happened (review.opened/renamed, review.assigned/unassigned, review.submitted/changes_requested/approved/reopened)';
COMMENT ON COLUMN workspace_review_events.actor_account_id IS 'Account that performed the action; null if that account was removed';
COMMENT ON COLUMN workspace_review_events.target IS 'Event-specific detail (the new name, the approved redaction id, an assignee); NULL when none';
COMMENT ON COLUMN workspace_review_events.created_at IS 'Timestamp when the event happened';

-- Where an original document stands in its workflow.
CREATE TYPE DOCUMENT_STAGE AS ENUM (
    'uploaded',     -- It has no live detection
    'detecting',    -- Its latest detection has not finished
    'failed',       -- Its latest detection failed
    'detected',     -- Its latest detection finished, and nothing below holds
    'redacted',     -- Its latest detection has a live redaction
    'in_review',    -- A review of it awaits a decision
    'approved'      -- Its latest approved review approved a redaction of its latest detection
);

COMMENT ON TYPE DOCUMENT_STAGE IS 'Where an original document stands in its workflow.';

-- What each live original document's detections, redactions, and reviews add
-- up to, kept current by the triggers below: the document list reads, filters,
-- and pages by it in one join, and a redaction's certificate and download gate
-- read its approval from it. Kept apart from workspace_documents so a change
-- here is not an edit of the document (its updated_at stays put). A redacted or
-- deleted document has no row.
CREATE TABLE workspace_document_states (
    document_id           UUID              PRIMARY KEY REFERENCES workspace_documents (id) ON DELETE CASCADE,

    -- Where it stands in its workflow, the first that holds:
    --   failed / detecting  the latest detection failed, or has not finished
    --   in_review           a review of it awaits a decision
    --   approved            the approved redaction is of the latest detection
    --   redacted            the latest detection has a live redaction
    --   detected            the latest detection finished
    --   uploaded            it has no live detection
    stage                 DOCUMENT_STAGE    NOT NULL,

    -- Its latest live detection, by when it started; NULL with none.
    latest_detection_id   UUID              DEFAULT NULL REFERENCES workspace_detections (id) ON DELETE SET NULL,

    -- Whether any live detection of it has a live redaction.
    has_redaction         BOOLEAN           NOT NULL,

    -- Whether a review of it awaits a decision: in review, changes
    -- requested, or partially approved.
    has_open_review       BOOLEAN           NOT NULL,

    -- The live output of its latest approved review, by when that review
    -- reached its quorum, and that time. Every other redaction made before it
    -- is superseded. NULL with no such review. The refresh writes the two
    -- together; the reference only keeps a deleted redaction's id from
    -- dangling until it runs.
    approved_redaction_id UUID              DEFAULT NULL REFERENCES workspace_redactions (id) ON DELETE SET NULL,
    approved_at           TIMESTAMPTZ       DEFAULT NULL
);

-- The documents at a stage (backs the document list's stage filter).
CREATE INDEX workspace_document_states_stage_idx
    ON workspace_document_states (stage, document_id);

-- Works out a document's state from its detections, redactions, and reviews,
-- and stores it, or removes it when the document is not a live original.
CREATE FUNCTION refresh_workspace_document_state(p_document_id UUID)
RETURNS VOID
LANGUAGE plpgsql
AS $$
DECLARE
    latest_id          UUID;
    latest_status      DETECTION_STATUS;
    approved_id        UUID;
    approved_detection UUID;
    approved_time      TIMESTAMPTZ;
    open_review        BOOLEAN;
    redacted           BOOLEAN;
    current_stage      DOCUMENT_STAGE;
BEGIN
    -- Refreshes of one document run one at a time, each after the last has
    -- committed: every statement below takes a fresh snapshot, so it sees the
    -- reviews, detections, and redactions another transaction just wrote
    -- instead of overwriting its result with an older one. NO KEY UPDATE, not
    -- UPDATE: it does not conflict with the KEY SHARE lock a new detection or
    -- review takes on the document through its foreign key, so two of those
    -- inserted at once do not deadlock here.
    PERFORM 1
    FROM workspace_documents d
    WHERE d.id = p_document_id
    FOR NO KEY UPDATE;

    IF NOT EXISTS (
        SELECT 1
        FROM workspace_documents d
        WHERE d.id = p_document_id
          AND d.kind = 'original'
          AND d.deleted_at IS NULL
    ) THEN
        DELETE FROM workspace_document_states WHERE document_id = p_document_id;
        RETURN;
    END IF;

    SELECT t.id, t.status
    INTO latest_id, latest_status
    FROM workspace_detections t
    WHERE t.input_document_id = p_document_id
      AND t.deleted_at IS NULL
    ORDER BY t.started_at DESC, t.id DESC
    LIMIT 1;

    -- A review reaches its quorum at the last approval of its output.
    SELECT r.id, r.detection_id, quorum.at
    INTO approved_id, approved_detection, approved_time
    FROM workspace_reviews v
    JOIN workspace_redactions r ON r.id = v.redaction_id AND r.deleted_at IS NULL
    CROSS JOIN LATERAL (
        SELECT max(a.approved_at) AS at
        FROM workspace_review_approvals a
        WHERE a.review_id = v.id
          AND a.redaction_id = v.redaction_id
    ) quorum
    WHERE v.document_id = p_document_id
      AND v.deleted_at IS NULL
      AND v.review_status = 'approved'
    ORDER BY quorum.at DESC NULLS LAST, v.id DESC
    LIMIT 1;

    open_review := EXISTS (
        SELECT 1
        FROM workspace_reviews v
        WHERE v.document_id = p_document_id
          AND v.deleted_at IS NULL
          AND v.review_status IN ('in_review', 'changes_requested', 'partially_approved')
    );

    redacted := EXISTS (
        SELECT 1
        FROM workspace_redactions r
        JOIN workspace_detections t ON t.id = r.detection_id
        WHERE t.input_document_id = p_document_id
          AND t.deleted_at IS NULL
          AND r.deleted_at IS NULL
    );

    current_stage := CASE
        WHEN latest_id IS NULL THEN 'uploaded'
        WHEN latest_status = 'failed' THEN 'failed'
        WHEN latest_status <> 'complete' THEN 'detecting'
        WHEN open_review THEN 'in_review'
        WHEN approved_detection = latest_id THEN 'approved'
        WHEN EXISTS (
            SELECT 1
            FROM workspace_redactions r
            WHERE r.detection_id = latest_id
              AND r.deleted_at IS NULL
        ) THEN 'redacted'
        ELSE 'detected'
    END;

    INSERT INTO workspace_document_states AS s (
        document_id, stage, latest_detection_id, has_redaction, has_open_review,
        approved_redaction_id, approved_at
    )
    VALUES (
        p_document_id, current_stage, latest_id, redacted, open_review,
        approved_id, approved_time
    )
    ON CONFLICT (document_id) DO UPDATE SET
        stage = EXCLUDED.stage,
        latest_detection_id = EXCLUDED.latest_detection_id,
        has_redaction = EXCLUDED.has_redaction,
        has_open_review = EXCLUDED.has_open_review,
        approved_redaction_id = EXCLUDED.approved_redaction_id,
        approved_at = EXCLUDED.approved_at
    WHERE (s.stage, s.latest_detection_id, s.has_redaction, s.has_open_review,
           s.approved_redaction_id, s.approved_at)
        IS DISTINCT FROM
          (EXCLUDED.stage, EXCLUDED.latest_detection_id, EXCLUDED.has_redaction,
           EXCLUDED.has_open_review, EXCLUDED.approved_redaction_id, EXCLUDED.approved_at);
END;
$$;

COMMENT ON FUNCTION refresh_workspace_document_state(UUID) IS 'Stores what a document''s detections, redactions, and reviews add up to, or removes it when the document is not a live original.';

-- Each trigger refreshes the state of the document a write touches. Deletes
-- are included: an account's deletion cascades to its detections, redactions,
-- reviews, and approvals on other accounts' documents.
CREATE FUNCTION trigger_workspace_document_state()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM refresh_workspace_document_state(NEW.id);
    RETURN NULL;
END;
$$;

CREATE FUNCTION trigger_workspace_detection_document_state()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM refresh_workspace_document_state(OLD.input_document_id);
    ELSE
        PERFORM refresh_workspace_document_state(NEW.input_document_id);
    END IF;
    RETURN NULL;
END;
$$;

-- A redaction deleted along with its detection finds no detection here; the
-- detection's own trigger refreshes its document.
CREATE FUNCTION trigger_workspace_redaction_document_state()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_detection_id UUID;
BEGIN
    IF TG_OP = 'DELETE' THEN
        v_detection_id := OLD.detection_id;
    ELSE
        v_detection_id := NEW.detection_id;
    END IF;
    PERFORM refresh_workspace_document_state(t.input_document_id)
    FROM workspace_detections t
    WHERE t.id = v_detection_id;
    RETURN NULL;
END;
$$;

CREATE FUNCTION trigger_workspace_review_document_state()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM refresh_workspace_document_state(OLD.document_id);
    ELSE
        PERFORM refresh_workspace_document_state(NEW.document_id);
    END IF;
    RETURN NULL;
END;
$$;

-- An approval deleted along with its review finds no review here; the
-- review's own trigger refreshes its document.
CREATE FUNCTION trigger_workspace_review_approval_document_state()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_review_id UUID;
BEGIN
    IF TG_OP = 'DELETE' THEN
        v_review_id := OLD.review_id;
    ELSE
        v_review_id := NEW.review_id;
    END IF;
    PERFORM refresh_workspace_document_state(v.document_id)
    FROM workspace_reviews v
    WHERE v.id = v_review_id;
    RETURN NULL;
END;
$$;

CREATE TRIGGER workspace_documents_state
    AFTER INSERT OR UPDATE OF kind, deleted_at ON workspace_documents
    FOR EACH ROW EXECUTE FUNCTION trigger_workspace_document_state();
CREATE TRIGGER workspace_detections_document_state
    AFTER INSERT OR UPDATE OF status, deleted_at OR DELETE ON workspace_detections
    FOR EACH ROW EXECUTE FUNCTION trigger_workspace_detection_document_state();
CREATE TRIGGER workspace_redactions_document_state
    AFTER INSERT OR UPDATE OF deleted_at OR DELETE ON workspace_redactions
    FOR EACH ROW EXECUTE FUNCTION trigger_workspace_redaction_document_state();
CREATE TRIGGER workspace_reviews_document_state
    AFTER INSERT OR UPDATE OF review_status, redaction_id, deleted_at OR DELETE ON workspace_reviews
    FOR EACH ROW EXECUTE FUNCTION trigger_workspace_review_document_state();
CREATE TRIGGER workspace_review_approvals_document_state
    AFTER INSERT OR UPDATE OR DELETE ON workspace_review_approvals
    FOR EACH ROW EXECUTE FUNCTION trigger_workspace_review_approval_document_state();

-- Documents that existed before these triggers get their state now.
SELECT refresh_workspace_document_state(id) FROM workspace_documents;

-- Review lifecycle events feed the event sinks; each value is added by this
-- migration (the one that introduces reviews). ALTER TYPE only adds labels here
-- (no rows use them yet), so it stays transactional.
--
-- Activity log records the review lifecycle plus each message posted.
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.opened';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.renamed';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.deleted';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.comment.created';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.submitted';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.changes_requested';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.approved';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.reopened';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.assigned';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'review.unassigned';

-- Webhooks carry the review lifecycle (message-level noise is left off).
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.opened';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.renamed';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.submitted';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.changes_requested';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.approved';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.reopened';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.assigned';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'review.unassigned';

-- In-app notifications go to each mentioned account and to a newly-assigned reviewer.
ALTER TYPE NOTIFICATION_EVENT ADD VALUE IF NOT EXISTS 'comment.mentioned';
ALTER TYPE NOTIFICATION_EVENT ADD VALUE IF NOT EXISTS 'review.assigned';
