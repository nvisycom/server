-- Redactions: one redact pass over a detection's analysis. A detection can be
-- redacted many times, so each redaction is its own row owning the applied report
-- it applied and the redacted document it produced.

-- A random certificate number no redaction holds yet: eight digits, so a
-- certificate's public reference (`CERT-48210375`) reveals neither how many
-- redactions there are nor which came before it. The digits come from
-- `gen_random_uuid`, which draws on a cryptographic source, unlike `random()`;
-- the unique constraint still guards two inserts that draw the same number at
-- once.
CREATE FUNCTION generate_certificate_number() RETURNS INTEGER AS $$
DECLARE
    candidate INTEGER;
BEGIN
    LOOP
        candidate := 10000000
            + (('x' || substr(replace(gen_random_uuid()::TEXT, '-', ''), 1, 8))::BIT(32)::BIGINT
               % 90000000)::INTEGER;
        EXIT WHEN NOT EXISTS (
            SELECT 1 FROM workspace_redactions WHERE certificate_number = candidate
        );
    END LOOP;
    RETURN candidate;
END;
$$ LANGUAGE plpgsql VOLATILE;

CREATE TABLE workspace_redactions (
    -- Primary identifier
    id                  UUID PRIMARY KEY DEFAULT gen_random_uuid(),

    -- The detection this redaction was produced from; redactions are deleted
    -- with their detection.
    detection_id        UUID                NOT NULL REFERENCES workspace_detections (id) ON DELETE CASCADE,

    -- Account that requested the redaction.
    account_id          UUID                NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,

    -- The redacted document this redaction produced. A redaction always yields
    -- one; it is nullable only because `ON DELETE SET NULL` clears the reference
    -- if the document is ever hard-deleted (a soft-deleted document resolves to
    -- "gone" at read time).
    output_document_id  UUID                DEFAULT NULL REFERENCES workspace_documents (id) ON DELETE SET NULL,

    -- The applied report: the engine's findings set after the reviewer's edits were
    -- applied and the per-entity redaction outcome recorded, stored as bytes in a
    -- blob. NULL once the bytes are reclaimed on retention (the redaction row — a
    -- ledger record — is kept). Served as the redaction's report.
    applied_report_blob_id UUID             DEFAULT NULL REFERENCES workspace_blobs (id) ON DELETE SET NULL,
    -- When the applied report's bytes are released, from the reports retention.
    -- Kept on the referrer, not the blob: identical bytes share a blob across
    -- referrers with different retention.
    applied_report_expires_at TIMESTAMPTZ   DEFAULT NULL,

    -- The certificate: what the redaction withheld and why, the files it read and
    -- wrote, and the policies it ran under, stored as bytes in a blob. NULL once
    -- the bytes are reclaimed on retention, like the applied report it vouches for.
    certificate_blob_id UUID                DEFAULT NULL REFERENCES workspace_blobs (id) ON DELETE SET NULL,
    -- When the certificate's bytes are released, from the reports retention.
    certificate_expires_at TIMESTAMPTZ      DEFAULT NULL,
    -- The certificate's public number, its reference read as `CERT-<number>`:
    -- what a reader who holds only the PDF looks the certificate up by.
    certificate_number  INTEGER             NOT NULL DEFAULT generate_certificate_number(),
    CONSTRAINT workspace_redactions_certificate_number_unique UNIQUE (certificate_number),
    CONSTRAINT workspace_redactions_certificate_number_digits
        CHECK (certificate_number BETWEEN 10000000 AND 99999999),

    -- Timing
    created_at      TIMESTAMPTZ             NOT NULL DEFAULT current_timestamp,

    -- Soft-delete. A redaction is a ledger record (it ran, it cost credits), so
    -- deleting one keeps the row and only releases its blob bytes; the row is hard-
    -- removed only when its workspace is purged.
    deleted_at      TIMESTAMPTZ             DEFAULT NULL,
    CONSTRAINT workspace_redactions_deleted_after_created CHECK (deleted_at IS NULL OR deleted_at >= created_at)
);

-- A detection's redactions, newest first (the redaction list).
CREATE INDEX workspace_redactions_detection_idx
    ON workspace_redactions (detection_id, created_at DESC)
    WHERE deleted_at IS NULL;

-- Redactions requested by an account, newest first.
CREATE INDEX workspace_redactions_account_idx
    ON workspace_redactions (account_id, created_at DESC)
    WHERE deleted_at IS NULL;

-- Back the applied report blob reference, walked by the retention sweep that
-- reclaims the applied report bytes and nulls this pointer.
CREATE INDEX workspace_redactions_applied_report_blob_idx
    ON workspace_redactions (applied_report_blob_id)
    WHERE applied_report_blob_id IS NOT NULL;

-- The reaper's walk for redactions whose applied report retention has passed.
CREATE INDEX workspace_redactions_applied_report_expiry_idx
    ON workspace_redactions (applied_report_expires_at)
    WHERE applied_report_blob_id IS NOT NULL;

-- Back the certificate blob reference, walked by the retention sweep that
-- reclaims the certificate bytes and nulls this pointer.
CREATE INDEX workspace_redactions_certificate_blob_idx
    ON workspace_redactions (certificate_blob_id)
    WHERE certificate_blob_id IS NOT NULL;

-- The reaper's walk for redactions whose certificate retention has passed.
CREATE INDEX workspace_redactions_certificate_expiry_idx
    ON workspace_redactions (certificate_expires_at)
    WHERE certificate_blob_id IS NOT NULL;

COMMENT ON TABLE workspace_redactions IS 'Redactions: one redact pass over a detection, with its own reviewer edits, applied report, certificate, and output.';
COMMENT ON COLUMN workspace_redactions.id IS 'Unique redaction identifier';
COMMENT ON COLUMN workspace_redactions.detection_id IS 'Detection this redaction was produced from';
COMMENT ON COLUMN workspace_redactions.account_id IS 'Account that requested the redaction';
COMMENT ON COLUMN workspace_redactions.output_document_id IS 'Redacted document this redaction produced';
COMMENT ON COLUMN workspace_redactions.applied_report_blob_id IS 'Applied report (findings after reviewer edits, with each redaction outcome) blob; NULL once the bytes are reclaimed on retention (the row is kept)';
COMMENT ON COLUMN workspace_redactions.applied_report_expires_at IS 'When the applied report bytes are released (reports retention)';
COMMENT ON COLUMN workspace_redactions.certificate_blob_id IS 'Redaction certificate blob; NULL once the bytes are reclaimed on retention (the row is kept)';
COMMENT ON COLUMN workspace_redactions.certificate_expires_at IS 'When the certificate bytes are released (reports retention)';
COMMENT ON COLUMN workspace_redactions.certificate_number IS 'Public certificate number, referenced as CERT-<number>; random, eight digits, unique';
COMMENT ON COLUMN workspace_redactions.created_at IS 'When the redaction was created';
COMMENT ON COLUMN workspace_redactions.deleted_at IS 'Soft-deletion timestamp; NULL means live. The row is kept as a ledger record; only its blob bytes are reclaimed';

-- Redaction creation feeds the activity log, webhooks, and in-app notifications.
ALTER TYPE ACTIVITY_TYPE ADD VALUE IF NOT EXISTS 'redaction.created';
ALTER TYPE WEBHOOK_EVENT ADD VALUE IF NOT EXISTS 'redaction.created';
ALTER TYPE NOTIFICATION_EVENT ADD VALUE IF NOT EXISTS 'redaction.created';
