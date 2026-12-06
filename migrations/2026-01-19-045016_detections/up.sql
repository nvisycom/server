-- Detections: one analysis pass of a document against a set of policies, and
-- the transactional outbox that queues each analysis. A detection can produce
-- many redactions (see the redactions migration).

CREATE TYPE DETECTION_STATUS AS ENUM (
    'pending',      -- Enqueued for detection; no worker has picked it up yet
    'executing',    -- A worker is actively analyzing the document
    'complete',     -- Detection done; ready to redact
    'failed'        -- Detection failed with error
);

COMMENT ON TYPE DETECTION_STATUS IS 'Execution status of a detection: pending, executing, complete, or failed.';

-- Detections table: one analysis pass of a document against a set of policies.
CREATE TABLE workspace_detections (
    -- Primary identifier
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- References. A detection is workspace-scoped directly and names the policies it
    -- runs against through the workspace_detection_policy_versions join (below).
    workspace_id    UUID                    NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    account_id      UUID                    NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,

    -- What a detection relates to. The input is the source document (required);
    -- the produced analysis (the "audit" findings set) is a blob pointed at by
    -- `audit_blob_id` below. The enrichment intermediate (OCR layout, transcript)
    -- is a blob the analysis may produce, served to the client; null until (and
    -- unless) an enricher runs. A detection is append-only history:
    -- the input cascades with a whole-workspace teardown; the intermediate blob
    -- reference clears (SET NULL) as the correct action for a produced artifact.
    input_document_id     UUID              NOT NULL REFERENCES workspace_documents (id) ON DELETE CASCADE,
    intermediate_blob_id  UUID              DEFAULT NULL REFERENCES workspace_blobs (id) ON DELETE SET NULL,
    -- When the intermediate's bytes are released, from the intermediates
    -- retention. Kept on the referrer, not the blob: identical bytes share a blob
    -- across referrers with different retention.
    intermediate_expires_at TIMESTAMPTZ     DEFAULT NULL,

    -- The detection's base analysis: the engine's findings set (the "audit"),
    -- stored as bytes in a blob. NULL before the analysis commits and again once
    -- the bytes are reclaimed on retention (the detection row — a ledger record —
    -- is kept either way). Served as the detection's findings and reloaded to
    -- re-redact.
    audit_blob_id         UUID              DEFAULT NULL REFERENCES workspace_blobs (id) ON DELETE SET NULL,
    -- When the base analysis's bytes are released, from the audit-logs retention.
    audit_expires_at      TIMESTAMPTZ       DEFAULT NULL,

    -- Detection attributes
    status          DETECTION_STATUS        NOT NULL DEFAULT 'pending',

    -- Idempotency key from the initiating detect request; a repeat replays the
    -- existing detection instead of analyzing twice.
    idempotency_key TEXT                    DEFAULT NULL,
    CONSTRAINT workspace_detections_idempotency_key_length CHECK (idempotency_key IS NULL OR length(idempotency_key) BETWEEN 1 AND 255),

    -- The effective retention override this detection ran under, snapshotted at
    -- create time from the detect request. Redaction reads it from here, so
    -- re-redacting stamps output retention from what the detection ran with. Null
    -- falls back to the workspace retention baseline.
    retention_override JSONB                DEFAULT NULL,

    -- Non-encrypted metadata for filtering and display.
    metadata        JSONB                   NOT NULL DEFAULT '{}',
    CONSTRAINT workspace_detections_metadata_size CHECK (length(metadata::TEXT) BETWEEN 2 AND 65536),

    -- Optimistic-concurrency version of the detection's reviewer edits (held in
    -- workspace_detection_edits, below), bumped on every edit write. An edit PATCH
    -- names the revision it read, and the write proceeds only if it still matches,
    -- so two reviewers editing the same detection cannot silently overwrite each
    -- other (a stale PATCH is rejected as a conflict).
    edit_set_rev    INTEGER                 NOT NULL DEFAULT 0,

    -- How many findings stand: entities the analysis found that neither it nor
    -- a reviewer dropped. The base count is the analysis's own, set when it
    -- commits; the count is with the reviewer edits applied, rewritten with
    -- them, and the base count again once they are cleared. Null until the
    -- analysis commits.
    base_finding_count INTEGER              DEFAULT NULL,
    finding_count   INTEGER                 DEFAULT NULL,
    CONSTRAINT workspace_detections_base_finding_count_min CHECK (base_finding_count >= 0),
    CONSTRAINT workspace_detections_finding_count_min CHECK (finding_count >= 0),
    CONSTRAINT workspace_detections_finding_counts_pair CHECK ((base_finding_count IS NULL) = (finding_count IS NULL)),

    -- Detection lease: when a worker last claimed this detection. A redelivered
    -- job whose claim is still fresh is skipped (no double-analyze); a stale claim
    -- (a worker that died mid-analysis) can be re-claimed. Null until claimed.
    claimed_at      TIMESTAMPTZ             DEFAULT NULL,

    -- Timing
    started_at      TIMESTAMPTZ             NOT NULL DEFAULT current_timestamp,
    completed_at    TIMESTAMPTZ             DEFAULT NULL,
    CONSTRAINT workspace_detections_completed_after_started CHECK (completed_at IS NULL OR completed_at >= started_at),

    -- Soft-delete. A detection is a ledger record (it ran, it cost credits), so
    -- deleting one keeps the row and only releases its blob bytes; the row is hard-
    -- removed only when its workspace is purged.
    deleted_at      TIMESTAMPTZ             DEFAULT NULL,
    CONSTRAINT workspace_detections_deleted_after_started CHECK (deleted_at IS NULL OR deleted_at >= started_at)
);

-- A workspace's detections, newest first (the workspace detection list).
CREATE INDEX workspace_detections_workspace_idx
    ON workspace_detections (workspace_id, started_at DESC)
    WHERE deleted_at IS NULL;

-- Detections triggered by an account, newest first.
CREATE INDEX workspace_detections_account_idx
    ON workspace_detections (account_id, started_at DESC)
    WHERE deleted_at IS NULL;

-- In-flight detections by status (queue and ready backlog).
CREATE INDEX workspace_detections_status_idx
    ON workspace_detections (status, started_at DESC)
    WHERE status IN ('pending', 'executing', 'complete');

-- Detections analyzing a given input document, newest first.
CREATE INDEX workspace_detections_input_document_idx
    ON workspace_detections (input_document_id, started_at DESC);

-- Back the enrichment intermediate blob reference, NULL until (and unless) a
-- detection's analysis runs an enricher (an analysis with none produces none).
CREATE INDEX workspace_detections_intermediate_blob_idx
    ON workspace_detections (intermediate_blob_id)
    WHERE intermediate_blob_id IS NOT NULL;

-- Back the base-audit blob reference, walked by the retention sweep that reclaims
-- the analysis bytes and nulls this pointer.
CREATE INDEX workspace_detections_audit_blob_idx
    ON workspace_detections (audit_blob_id)
    WHERE audit_blob_id IS NOT NULL;

-- The reaper's walks for detections whose intermediate or base-analysis
-- retention window has passed.
CREATE INDEX workspace_detections_intermediate_expiry_idx
    ON workspace_detections (intermediate_expires_at)
    WHERE intermediate_blob_id IS NOT NULL;
CREATE INDEX workspace_detections_audit_expiry_idx
    ON workspace_detections (audit_expires_at)
    WHERE audit_blob_id IS NOT NULL;

-- Idempotent detect: at most one live detection per (workspace, idempotency key),
-- so a retry replays the existing detection. Partial on live rows: a soft-deleted
-- detection does not block a fresh run under the same key.
CREATE UNIQUE INDEX workspace_detections_idempotency_idx
    ON workspace_detections (workspace_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL AND deleted_at IS NULL;

-- A detection is append-only history: its document reference is kept even after
-- the document is soft-deleted, so the record of what it analyzed survives; a
-- reference to a soft-deleted document resolves to "gone" at read time.

COMMENT ON TABLE workspace_detections IS 'Detections: one analysis pass of a document against a set of policies.';
COMMENT ON COLUMN workspace_detections.id IS 'Unique detection identifier';
COMMENT ON COLUMN workspace_detections.workspace_id IS 'Owning workspace';
COMMENT ON COLUMN workspace_detections.account_id IS 'Account that triggered the detection';
COMMENT ON COLUMN workspace_detections.input_document_id IS 'Source document the detection analyzes';
COMMENT ON COLUMN workspace_detections.intermediate_blob_id IS 'Enrichment intermediate blob (OCR layout, transcript) served to the client; NULL if no enricher ran';
COMMENT ON COLUMN workspace_detections.intermediate_expires_at IS 'When the intermediate bytes are released (intermediates retention)';
COMMENT ON COLUMN workspace_detections.audit_blob_id IS 'Base analysis (findings set) blob; NULL before analysis commits and once the bytes are reclaimed on retention (the row is kept)';
COMMENT ON COLUMN workspace_detections.audit_expires_at IS 'When the base analysis bytes are released (audit-logs retention)';
COMMENT ON COLUMN workspace_detections.status IS 'Current detection status';
COMMENT ON COLUMN workspace_detections.idempotency_key IS 'Detect idempotency key (dedupes retries)';
COMMENT ON COLUMN workspace_detections.retention_override IS 'Retention override the detection ran under, snapshotted at create; read on redact so output retention reflects the run, not a since-edited pipeline. NULL falls back to the workspace baseline';
COMMENT ON COLUMN workspace_detections.metadata IS 'Non-encrypted metadata for filtering/display';
COMMENT ON COLUMN workspace_detections.edit_set_rev IS 'Optimistic-concurrency version of the detection''s reviewer edits, bumped on each edit write; an edit PATCH must name the revision it read';
COMMENT ON COLUMN workspace_detections.claimed_at IS 'Detection lease: when a worker last claimed this detection';
COMMENT ON COLUMN workspace_detections.started_at IS 'When the detection started';
COMMENT ON COLUMN workspace_detections.completed_at IS 'When the detection completed; NULL while in flight';
COMMENT ON COLUMN workspace_detections.deleted_at IS 'Soft-deletion timestamp; NULL means live. The row is kept as a ledger record; only its blob bytes are reclaimed';

-- Detection edits: a detection's reviewer decisions, one row per decision, each
-- attributed to the reviewer who last set it. Together they form the edits layered
-- over the detection's immutable base analysis at redact time. They live here, not
-- per redact request, so corrections survive between redactions and a solo user
-- keeps their work without opening a review.
CREATE TABLE workspace_detection_edits (
    -- The detection the decision is about; deleted with it.
    detection_id        UUID        NOT NULL REFERENCES workspace_detections (id) ON DELETE CASCADE,

    -- What the decision is about, derived by the server from the edit: a relabel,
    -- relocation, or suppression names its entity, a hidden-content choice its
    -- item, and an added entity its own content. Setting the same decision again
    -- replaces this row.
    decision_key        TEXT        NOT NULL,
    CONSTRAINT workspace_detection_edits_decision_key_length CHECK (length(decision_key) BETWEEN 1 AND 255),

    -- The reviewer who last set the decision, and so the one its audit event names.
    account_id          UUID        NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,

    -- The decision, as an engine EditSet holding exactly this one edit.
    edit                JSONB       NOT NULL,
    CONSTRAINT workspace_detection_edits_edit_size CHECK (length(edit::TEXT) BETWEEN 2 AND 65536),

    -- Lifecycle timestamps
    created_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    CONSTRAINT workspace_detection_edits_updated_after_created CHECK (updated_at >= created_at),

    PRIMARY KEY (detection_id, decision_key)
);

-- Back the account foreign key, so an account delete cascades without a scan.
CREATE INDEX workspace_detection_edits_account_idx
    ON workspace_detection_edits (account_id);

COMMENT ON TABLE workspace_detection_edits IS 'A detection''s reviewer decisions, one per row, each attributed to the reviewer who last set it; layered over the base analysis at redact time.';
COMMENT ON COLUMN workspace_detection_edits.detection_id IS 'Detection the decision is about';
COMMENT ON COLUMN workspace_detection_edits.decision_key IS 'What the decision is about (an entity and channel, a hidden item, or an added entity''s content), derived by the server';
COMMENT ON COLUMN workspace_detection_edits.account_id IS 'Reviewer who last set the decision; named as its actor in the redaction audit';
COMMENT ON COLUMN workspace_detection_edits.edit IS 'The decision, as an engine EditSet holding exactly one edit (JSON, 2B-64KB)';
COMMENT ON COLUMN workspace_detection_edits.created_at IS 'When the decision was first set';
COMMENT ON COLUMN workspace_detection_edits.updated_at IS 'When the decision was last set';

-- Detection-job outbox: the transactional-outbox queue for detection analysis.
-- Creating a detection inserts one row here in the same transaction as the
-- detection, so the two commit or roll back together; a background drainer then
-- publishes each pending row onto the detection NATS work-queue. This removes the
-- dual-write between the detection row and the queue: an analysis is never lost
-- to an enqueue that failed after the row committed, nor is a detection ever
-- marked failed for an enqueue that in fact went through.
CREATE TABLE workspace_detection_jobs (
    -- Primary identifier
    id              UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- The detection this job analyzes; the row is deleted with its detection.
    detection_id    UUID          NOT NULL REFERENCES workspace_detections (id) ON DELETE CASCADE,

    -- The job. A serialized `DetectionJob`: the workspace, detection, and the
    -- optional per-request scope the drainer publishes to the worker.
    job             JSONB         NOT NULL,
    CONSTRAINT workspace_detection_jobs_job_size CHECK (length(job::TEXT) BETWEEN 2 AND 16384),

    -- Drainer bookkeeping: the row's processing state, how many publish attempts
    -- it has taken, and the earliest time it may next be claimed (advanced by a
    -- backoff on each failed attempt so a failing row does not spin at the head of
    -- the queue).
    status          OUTBOX_STATUS NOT NULL DEFAULT 'pending',
    attempts        INTEGER       NOT NULL DEFAULT 0,
    CONSTRAINT workspace_detection_jobs_attempts_non_negative CHECK (attempts >= 0),
    next_attempt_at TIMESTAMPTZ   NOT NULL DEFAULT current_timestamp,

    -- Lifecycle timestamps
    created_at      TIMESTAMPTZ   NOT NULL DEFAULT current_timestamp,

    -- When a terminal row (processed or failed) was resolved by an operator; NULL
    -- until then. A manual affordance for inspecting the outbox after the fact.
    resolved_at     TIMESTAMPTZ   DEFAULT NULL,
    CONSTRAINT workspace_detection_jobs_resolved_only_when_terminal
        CHECK (resolved_at IS NULL OR status IN ('processed', 'failed')),
    CONSTRAINT workspace_detection_jobs_resolved_after_created
        CHECK (resolved_at IS NULL OR resolved_at >= created_at)
);

-- The drainer's claim queue: pending rows ordered by due time then age, so a
-- batch claims the oldest due rows. Partial so it stays small as processed and
-- failed rows accumulate.
CREATE INDEX workspace_detection_jobs_pending_idx
    ON workspace_detection_jobs (next_attempt_at, created_at)
    WHERE status = 'pending';

-- Back the detection foreign key so a detection delete cascades without scanning
-- the whole outbox (Postgres does not index a referencing column automatically,
-- and the partial claim index above does not cover it).
CREATE INDEX workspace_detection_jobs_detection_idx
    ON workspace_detection_jobs (detection_id);

COMMENT ON TABLE workspace_detection_jobs IS 'Transactional outbox of detection jobs, drained to the detection NATS work-queue.';
COMMENT ON COLUMN workspace_detection_jobs.id IS 'Unique outbox row identifier';
COMMENT ON COLUMN workspace_detection_jobs.detection_id IS 'Detection this job analyzes';
COMMENT ON COLUMN workspace_detection_jobs.job IS 'Serialized DetectionJob published to the worker (JSON, 2B-16KB)';
COMMENT ON COLUMN workspace_detection_jobs.status IS 'Processing state: pending, processed, or failed (dead-lettered)';
COMMENT ON COLUMN workspace_detection_jobs.attempts IS 'Number of publish attempts the drainer has made';
COMMENT ON COLUMN workspace_detection_jobs.next_attempt_at IS 'Earliest time the row may next be claimed; advanced by a backoff after each failed attempt';
COMMENT ON COLUMN workspace_detection_jobs.created_at IS 'Timestamp when the job was queued';
COMMENT ON COLUMN workspace_detection_jobs.resolved_at IS 'When a terminal (processed or failed) row was resolved by an operator; NULL until then. A manual affordance for inspecting the outbox after the fact';

-- Detection policy-version pin: the exact policy versions a detection's analysis
-- ran against, captured when the analysis is committed. A policy's definition is
-- versioned (see the policies migration) and consumed live at run time; recording
-- the resolved versions here makes a detection reproducible against the config
-- that produced it, independent of later policy edits or soft-deletes. A pinned
-- version can never be deleted (ON DELETE RESTRICT); versions are immutable anyway.
CREATE TABLE workspace_detection_policy_versions (
    -- The detection whose analysis pinned these versions; the pin is deleted with
    -- its detection.
    detection_id        UUID        NOT NULL REFERENCES workspace_detections (id) ON DELETE CASCADE,

    -- The policy version the analysis consumed. A pinned version can never be
    -- deleted (versions are immutable anyway). The worker only pins versions it
    -- resolved within the run's workspace, so a foreign version is never recorded.
    policy_version_id   UUID        NOT NULL REFERENCES workspace_policy_versions (id) ON DELETE RESTRICT,

    -- Where the policy came in the analysis's policy list, from 0. The engine
    -- applies rules in that order, first match winning, so a redaction applies
    -- the pinned policies in it too.
    position            INTEGER     NOT NULL CHECK (position >= 0),

    PRIMARY KEY (detection_id, policy_version_id),
    UNIQUE (detection_id, position)
);

-- Back the policy-version foreign key (so a version delete attempt is checked
-- without scanning, and per-version lookups are indexed).
CREATE INDEX workspace_detection_policy_versions_version_idx
    ON workspace_detection_policy_versions (policy_version_id);

COMMENT ON TABLE workspace_detection_policy_versions IS 'The exact policy versions a detection''s analysis ran against; pins a detection to reproducible config.';
COMMENT ON COLUMN workspace_detection_policy_versions.detection_id IS 'Detection whose analysis pinned these versions';
COMMENT ON COLUMN workspace_detection_policy_versions.policy_version_id IS 'Policy version the analysis consumed';
COMMENT ON COLUMN workspace_detection_policy_versions.position IS 'Where the policy came in the analysis''s policy list, from 0';

-- Detection run events feed the activity log, webhooks, and (for terminal
-- completion/failure) in-app notifications.
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'detection.started';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'detection.completed';
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'detection.failed';

ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'detection.started';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'detection.completed';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'detection.failed';

ALTER TYPE NOTIFICATION_EVENT ADD VALUE IF NOT EXISTS 'detection.completed';
ALTER TYPE NOTIFICATION_EVENT ADD VALUE IF NOT EXISTS 'detection.failed';
