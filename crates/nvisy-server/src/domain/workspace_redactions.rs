//! Redaction domain service: redacting a detection, and reading redactions back.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::str::FromStr;

use elide_runtime::AnonymizeRequest;
use elide_runtime::certificate::{CertificateApproval, DocumentCertificate, HistoryEvent};
use elide_runtime::elide::entity::LabelRef;
use elide_runtime::governance::policy::Policy;
use elide_runtime::provider::KeyConfig;
use elide_runtime::review::EditSet;
use nvisy_postgres::model::{
    Account, Blob, NewWorkspaceDocument, NewWorkspaceRedaction, Workspace,
    WorkspaceDetection as WorkspaceDetectionModel, WorkspaceDocument, WorkspaceRedaction,
    WorkspaceReviewApproval,
};
use nvisy_postgres::query::{
    AccountRepository, DetectionEditRepository, RedactionReviewState, WorkspaceBlobRepository,
    WorkspaceDetectionRepository, WorkspaceDocumentRepository, WorkspaceRedactionRepository,
    WorkspaceRepository, WorkspaceReviewRepository,
};
use nvisy_postgres::types::{
    CursorPage, CursorPagination, DocumentKind, RedactionFilter, ReviewSettings, TimeCursor,
    WithAccountRef,
};
use nvisy_postgres::{AsyncConnection, PgClient, PgConn};
use uuid::Uuid;

use crate::domain::output::{
    CertificateAction, CertificatePdf, CertificateProof, RedactionCertificate, ReviewAudit,
};
use crate::domain::{WorkspaceDetectionService, detection_decisions};
use crate::response::{Error, ErrorKind, Resource, Result};
use crate::service::event::EventEmitter;
use crate::service::{
    ArtifactReader, ArtifactWriter, CertificateReference, EngineService, StagedBlob, event,
};

/// Tracing target for redaction domain operations.
const TRACING_TARGET: &str = "nvisy_server::domain::redaction";

/// Redacts detections and reads redactions back.
#[derive(Clone)]
pub struct WorkspaceRedactionService {
    postgres: PgClient,
    detections: WorkspaceDetectionService,
    reader: ArtifactReader,
    writer: ArtifactWriter,
    engine: EngineService,
}

/// The pre-flight inputs a redaction reads under a connection before releasing it
/// for the slow analysis and staging work.
struct RedactInputs {
    detection: WorkspaceDetectionModel,
    /// The detection's reviewer decisions, each with its author, in stored order.
    edits: Vec<(Uuid, EditSet)>,
    /// The detection's input document.
    document: WorkspaceDocument,
    /// The input document's backing blob (for its extension and byte access).
    source_blob: Blob,
    /// The base analysis's backing blob, loaded to seed the working audit.
    audit_blob: Blob,
    policies: Vec<Policy>,
}

/// The objects a redaction staged before its commit.
struct Staged {
    /// The redacted document.
    output: StagedBlob,
    /// The redacted document's display name.
    output_name: String,
    /// The review audit.
    review: StagedBlob,
    /// The certificate.
    certificate: StagedBlob,
}

impl WorkspaceRedactionService {
    /// Creates a new [`WorkspaceRedactionService`].
    #[must_use]
    pub fn new(
        postgres: PgClient,
        detections: WorkspaceDetectionService,
        reader: ArtifactReader,
        writer: ArtifactWriter,
        engine: EngineService,
    ) -> Self {
        Self {
            postgres,
            detections,
            reader,
            writer,
            engine,
        }
    }

    /// Redacts a detection: applies its pinned policies to its stored analysis,
    /// with the detection's reviewer decisions layered on first, each under the
    /// reviewer who set it, and commits the redacted document, the review audit,
    /// the certificate, and the redaction row together. A detection can be
    /// redacted more than once.
    ///
    /// Runs in three phases so a pooled connection is never held across the slow
    /// work: the pre-flight reads, then the analysis load, inference, and object
    /// staging with no connection held, then the commit. A failure after staging
    /// tries to delete the staged objects; if that deletion fails too, the object
    /// is logged and left in storage with no blob row, so it needs a manual sweep.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace, or its
    ///   analysis has been reclaimed.
    /// - `Conflict` if the detection is not complete, or its document's content
    ///   is gone.
    /// - `BadRequest` if the stored edits do not fit the analysis, or a keyed
    ///   operator runs without a key.
    /// - An engine, storage, crypto, or database error otherwise.
    pub async fn redact(
        &self,
        origin: event::EventOrigin<'_>,
        workspace: &Workspace,
        detection_id: Uuid,
        key: Option<KeyConfig>,
    ) -> Result<WorkspaceRedaction> {
        let inputs = self.preflight(workspace.id, detection_id).await?;
        let staged = self
            .produce(workspace, &inputs, origin.account_id, key)
            .await?;
        self.commit(origin, workspace, &inputs, staged).await
    }

    /// Redaction phase 1: resolves the detection, its pinned policies, its source
    /// document, and the blobs to read, releasing the connection before the slow
    /// work. Only the audit blob is resolved here; its bytes load in phase 2.
    async fn preflight(&self, workspace_id: Uuid, detection_id: Uuid) -> Result<RedactInputs> {
        let detection = self.detections.find(workspace_id, detection_id).await?;
        // A detection can only be redacted once its analysis is complete.
        if !detection.status.is_complete() {
            return Err(ErrorKind::Conflict.with_message("Detection is not ready to redact"));
        }

        // Redaction derives from this detection's base audit, so it re-redacts with
        // the exact policy versions the detection pinned when it ran, not the
        // policies' current versions. Resolved through the service (which manages its
        // own connection) before the pre-flight `conn` is acquired, so the two
        // connections never overlap and a burst of redacts cannot deadlock the pool.
        let policies = self
            .detections
            .resolve_pinned_policies(workspace_id, detection.id)
            .await?;

        let mut conn = self.postgres.get_connection().await?;

        // The source document is reachable only if it was not explicitly deleted;
        // surface a message that names the cause.
        let document = conn
            .find_document_in_workspace(workspace_id, detection.input_document_id)
            .await?
            .ok_or_else(Error::document_content_gone)?;
        let source_blob = conn
            .find_blob_by_id(document.blob_id.ok_or_else(Error::document_content_gone)?)
            .await?
            .ok_or_else(Error::document_content_gone)?;

        // The detection's base analysis blob, loaded to seed the working audit.
        // A completed detection with a NULL pointer had its bytes reclaimed (404);
        // an incomplete one has no analysis yet (409).
        let audit_blob_id = detection.audit_blob_id.ok_or_else(|| {
            if detection.status.is_complete() {
                ErrorKind::NotFound.with_message("The analysis for this detection has been deleted")
            } else {
                ErrorKind::Conflict.with_message("Detection has no analysis yet")
            }
        })?;
        let audit_blob = conn.find_blob_by_id(audit_blob_id).await?.ok_or_else(|| {
            ErrorKind::NotFound.with_message("The analysis for this detection has been deleted")
        })?;
        let edits = detection_decisions::decode(
            conn.list_detection_edits(detection.id)
                .await?
                .into_iter()
                .map(|row| row.item),
        )?;
        Ok(RedactInputs {
            detection,
            edits,
            document,
            source_blob,
            audit_blob,
            policies,
        })
    }

    /// Redaction phase 2: loads the analysis, applies the reviewer edits, runs the
    /// redaction inference, and stages the produced objects, with no connection
    /// held.
    async fn produce(
        &self,
        workspace: &Workspace,
        inputs: &RedactInputs,
        redacted_by: Uuid,
        key: Option<KeyConfig>,
    ) -> Result<Staged> {
        // The stored detection analysis is loaded into a working audit and never
        // mutated on disk: reviewer edits land on this copy, which the redaction
        // consumes, leaving the detection analysis immutable and re-redactable.
        let mut reviewed = self
            .reader
            .load_audit(workspace.id, &inputs.audit_blob)
            .await?;

        // Layer the detection's reviewer decisions onto the working audit's report
        // before redaction, each under the reviewer who set it, so every audit event
        // names the person who made that decision. The decisions persist on the
        // detection (not per request), so they survive between redactions. They are
        // checked together before any lands (an unknown target or a contradiction is
        // a 400), so a reviewer is never told a decision took effect when the document
        // says otherwise; a malformed stored decision is a 500, not a redaction
        // against a silently dropped edit.
        detection_decisions::apply(&mut reviewed.report, &inputs.edits)?;

        // The bytes can be purged between the blob lookup and this read (the
        // reaper released them as their window passed); that is the same "source
        // gone" outcome as a cleared pointer.
        let document = self
            .reader
            .build_document(&inputs.document, &inputs.source_blob, inputs.detection.id)
            .await
            .map_err(|err| match err.kind() {
                ErrorKind::NotFound => Error::document_content_gone(),
                _ => err,
            })?;

        // The keyed operators (HMAC, encrypt) run with the caller's key; a policy
        // using one without a key fails here as a 400. The codec params and document
        // context are read back from the audit, recorded at detect time, and the
        // redacting account is named as who ran it. The applied report it returns,
        // the record of what was redacted, is persisted as the redaction's review
        // audit, and the certificate it issues beside it.
        let redacted_by = redacted_by.to_string();
        let request = AnonymizeRequest {
            policies: &inputs.policies,
            key: key.as_ref(),
            by: &redacted_by,
        };
        let anonymized = self.engine.anonymize(document, reviewed, &request).await?;

        // Stage the produced objects (redacted document, review audit, certificate)
        // outside the transaction — object writes are not transactional — then
        // commit their blobs, document, and redaction rows together. On rollback the staged objects
        // are reclaimed so no orphaned bytes accrue. Retention comes from the
        // detection's snapshotted override (the run's own retention), so re-redacting
        // reflects what the detection ran under.
        let retention = workspace.settings.or_default().retention;
        // The detection's snapshotted override, decoded to an owned value borrowed by
        // both staging calls below.
        let retention_override = inputs
            .detection
            .retention_override
            .as_ref()
            .map(nvisy_postgres::types::Json::or_default);
        let (staged_output, output_name) = self
            .writer
            .stage_redacted_document(
                &inputs.document,
                retention_override.as_ref(),
                &retention,
                anonymized.document.bytes,
            )
            .await?;
        // Each object staged after the output would strand the ones before it on
        // failure (no blob to reclaim them), so a failure discards those first.
        let staged_review = self
            .writer
            .stage_after(
                &[&staged_output],
                self.writer.stage_review(
                    inputs.detection.workspace_id,
                    retention_override.as_ref(),
                    &retention,
                    &anonymized.report,
                ),
            )
            .await?;
        let staged_certificate = self
            .writer
            .stage_after(
                &[&staged_output, &staged_review],
                self.writer.stage_certificate(
                    inputs.detection.workspace_id,
                    retention_override.as_ref(),
                    &retention,
                    &anonymized.certificate,
                ),
            )
            .await?;
        Ok(Staged {
            output: staged_output,
            output_name,
            review: staged_review,
            certificate: staged_certificate,
        })
    }

    /// Redaction phase 3: commits the output document, the review audit and
    /// certificate blobs, and the redaction row together, reclaiming the staged
    /// objects on failure and any staged object whose content deduplicated onto
    /// an existing blob.
    async fn commit(
        &self,
        origin: event::EventOrigin<'_>,
        workspace: &Workspace,
        inputs: &RedactInputs,
        staged: Staged,
    ) -> Result<WorkspaceRedaction> {
        // A failure to connect leaves the staged objects with no blob row for the
        // reaper to find, so discard them before returning, as every later
        // failure path does.
        let mut conn = match self.postgres.get_connection().await {
            Ok(conn) => conn,
            Err(err) => {
                self.writer
                    .discard_staged(&[&staged.output, &staged.review, &staged.certificate])
                    .await;
                return Err(err.into());
            }
        };
        let redaction = conn
            .transaction(async |conn| {
                // The redacted output is a first-class document (kind=redacted); its
                // blob is resolved (shared or created) as the document is created.
                let output_document = conn
                    .create_workspace_document(
                        NewWorkspaceDocument {
                            workspace_id: workspace.id,
                            account_id: origin.account_id,
                            blob_id: Uuid::nil(),
                            kind: Some(DocumentKind::Redacted),
                            display_name: Some(staged.output_name.clone()),
                            original_filename: Some(inputs.document.original_filename.clone()),
                            file_extension: Some(inputs.document.file_extension.clone()),
                            metadata: None,
                            expires_at: Some(staged.output.expires_at.into()),
                        },
                        staged.output.blob.clone(),
                    )
                    .await?;
                // The review analysis is a blob-ref on the redaction: resolve (share or
                // insert) its blob to record the reference, then point the redaction at
                // it via `review_audit_blob_id`.
                let review_resolved = conn.find_or_create_blob(staged.review.blob.clone()).await?;
                let certificate_resolved = conn
                    .find_or_create_blob(staged.certificate.blob.clone())
                    .await?;
                let redaction = conn
                    .create_redaction(NewWorkspaceRedaction {
                        detection_id: inputs.detection.id,
                        account_id: origin.account_id,
                        output_document_id: Some(output_document.id),
                        review_audit_blob_id: Some(review_resolved.id),
                        review_audit_expires_at: Some(staged.review.expires_at.into()),
                        certificate_blob_id: Some(certificate_resolved.id),
                        certificate_expires_at: Some(staged.certificate.expires_at.into()),
                    })
                    .await?;
                conn.emit_event(
                    origin,
                    event::RedactionCreated {
                        detection_id: inputs.detection.id,
                        redaction_id: redaction.id,
                        input_document_name: Some(inputs.document.display_name.clone()),
                        notify: inputs.detection.account_id,
                    },
                )
                .await?;

                // A redaction is just a produced output; it creates and touches no
                // review. A reviewer links this redaction to a review explicitly.
                // The resolved storage paths, so an object staged for content that
                // deduplicated onto an existing blob can be reclaimed after commit.
                // These rows were just inserted with a blob, so the pointers are set;
                // resolve a storage path only when present (a defensive `None` skips it).
                let output_path = match output_document.blob_id {
                    Some(blob_id) => conn
                        .find_blob_by_id(blob_id)
                        .await?
                        .map(|blob| blob.storage_path),
                    None => None,
                };
                let review_path = review_resolved.storage_path;
                let certificate_path = certificate_resolved.storage_path;
                Ok::<_, Error>((redaction, output_path, review_path, certificate_path))
            })
            .await;

        let (redaction, output_path, review_path, certificate_path) = match redaction {
            Ok(committed) => committed,
            Err(err) => {
                // The rows rolled back, so their staged objects are orphans: reclaim
                // them all (best effort — a failure only leaves them for a later
                // sweep).
                self.writer
                    .discard_staged(&[&staged.output, &staged.review, &staged.certificate])
                    .await;
                return Err(err);
            }
        };

        // A committed blob whose content deduplicated onto an existing object leaves
        // the object staged for it orphaned (no row references it). Reclaim each
        // redundant staged object; best effort, a failure only defers it to a sweep.
        let redundant: Vec<&StagedBlob> = [
            (output_path.as_deref(), &staged.output),
            (Some(review_path.as_str()), &staged.review),
            (Some(certificate_path.as_str()), &staged.certificate),
        ]
        .into_iter()
        .filter(|(committed, staged)| *committed != Some(staged.blob.storage_path.as_str()))
        .map(|(_, staged)| staged)
        .collect();
        self.writer.discard_staged(&redundant).await;

        tracing::info!(
            target: TRACING_TARGET,
            detection_id = %inputs.detection.id,
            redaction_id = %redaction.id,
            "Detection redacted"
        );

        Ok(redaction)
    }

    /// Lists a detection's redactions, newest first.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace.
    /// - A database error if the query fails.
    pub async fn list_for_detection(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
    ) -> Result<CursorPage<WithAccountRef<WorkspaceRedaction>>> {
        let detection = self.detections.find(workspace_id, detection_id).await?;
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .cursor_list_detection_redactions(detection.id, pagination)
            .await?)
    }

    /// Lists a workspace's redactions, newest first.
    ///
    /// # Errors
    ///
    /// - A database error if the query fails.
    pub async fn list(
        &self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &RedactionFilter,
    ) -> Result<CursorPage<WithAccountRef<WorkspaceRedaction>>> {
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .cursor_list_workspace_redactions(workspace_id, pagination, filter)
            .await?)
    }

    /// Loads a redaction's review audit: the applied report of what it redacted,
    /// each entity's trail running from detection through the reviewer decisions
    /// to its redaction, with the accounts its reviewer events name. The connection is released
    /// before the object-store load.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the redaction does not exist in the workspace, or its
    ///   review audit has been reclaimed.
    /// - A storage, crypto, or engine error if loading the audit fails.
    /// - A database error if a connection or a query fails.
    pub async fn review_audit(
        &self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> Result<ReviewAudit> {
        let review_blob = {
            let mut conn = self.postgres.get_connection().await?;
            let redaction = find_redaction(&mut conn, workspace_id, redaction_id).await?;
            self.reader
                .resolve_review_blob(&mut conn, &redaction)
                .await?
        };
        let report = self.reader.load_review(workspace_id, &review_blob).await?;
        let reviewers = detection_decisions::reviewers(report.parts());
        let accounts = {
            let mut conn = self.postgres.get_connection().await?;
            conn.find_account_refs(&reviewers).await?
        };
        Ok(ReviewAudit { report, accounts })
    }

    /// Loads a redaction's certificate, with its status, its activity, and the
    /// accounts the activity names. The connection is released before the
    /// object-store load.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the redaction does not exist in the workspace, or its
    ///   certificate has been reclaimed.
    /// - A storage or crypto error if loading the certificate fails.
    /// - A database error if a connection or a query fails.
    pub async fn certificate(
        &self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> Result<RedactionCertificate> {
        let (redaction, certificate) = self.load_certificate(workspace_id, redaction_id).await?;
        let mut conn = self.postgres.get_connection().await?;
        let (approval, approvals) = review_of(&mut conn, workspace_id, &redaction).await?;
        let history = history(&mut conn, workspace_id, &redaction, &approvals).await?;
        let activity = certificate.activity(&history);
        let accounts = conn
            .find_account_refs(&named_accounts(
                activity.iter().map(|entry| entry.by.as_str()),
            ))
            .await?;
        Ok(RedactionCertificate {
            reference: CertificateReference::new(redaction.certificate_number),
            issuer: self.engine.certificate_issuer().to_owned(),
            status: certificate.status(approval),
            approval,
            certificate,
            activity,
            accounts,
        })
    }

    /// Renders a redaction's certificate as a PDF, with its status and its
    /// activity, naming each account by name and email.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the redaction does not exist in the workspace, or its
    ///   certificate has been reclaimed.
    /// - A storage or crypto error if loading the certificate fails.
    /// - An engine error if the page cannot be typeset.
    /// - A database error if a connection or a query fails.
    pub async fn certificate_pdf(
        &self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> Result<CertificatePdf> {
        let (redaction, certificate) = self.load_certificate(workspace_id, redaction_id).await?;
        let (approval, history, names) = {
            let mut conn = self.postgres.get_connection().await?;
            let (approval, approvals) = review_of(&mut conn, workspace_id, &redaction).await?;
            let history = history(&mut conn, workspace_id, &redaction, &approvals).await?;
            let activity = certificate.activity(&history);
            let names = conn
                .find_accounts(&named_accounts(
                    activity.iter().map(|entry| entry.by.as_str()),
                ))
                .await?
                .iter()
                .map(|account| (account.id, contact(account)))
                .collect();
            (approval, history, names)
        };
        let file_name = format!("{}.certificate.pdf", certificate.document.name);
        let bytes = self
            .engine
            .render_certificate(
                certificate,
                CertificateReference::new(redaction.certificate_number),
                approval,
                history,
                names,
            )
            .await?;
        Ok(CertificatePdf { bytes, file_name })
    }

    /// Verifies the certificate `reference` for a reader who holds only that:
    /// what it proves, without naming any account, reason, policy, or
    /// document. Resolves across every workspace, so it needs no caller.
    ///
    /// # Errors
    ///
    /// - `NotFound` if no live redaction has that reference, or its
    ///   certificate has been reclaimed.
    /// - A storage or crypto error if loading the certificate fails.
    /// - A database error if a connection or a query fails.
    pub async fn verify_certificate(
        &self,
        reference: CertificateReference,
    ) -> Result<CertificateProof> {
        let not_found = || ErrorKind::NotFound.with_message("No certificate has this reference");
        // A reclaimed certificate, whether its pointer was cleared or its bytes
        // purged mid-read, is the same answer as none: a reader learns nothing
        // about a redaction it cannot verify.
        let reclaimed = |err: Error| match err.kind() {
            ErrorKind::NotFound => not_found(),
            _ => err,
        };
        let (workspace_id, blob, approval) = {
            let mut conn = self.postgres.get_connection().await?;
            let (redaction, workspace_id) = conn
                .find_redaction_by_certificate_number(reference.number())
                .await?
                .ok_or_else(not_found)?;
            let blob = self
                .reader
                .resolve_certificate_blob(&mut conn, &redaction)
                .await
                .map_err(reclaimed)?;
            let (approval, _) = review_of(&mut conn, workspace_id, &redaction).await?;
            (workspace_id, blob, approval)
        };
        let certificate = self
            .reader
            .load_certificate(workspace_id, &blob)
            .await
            .map_err(reclaimed)?;

        Ok(CertificateProof {
            reference,
            issuer: self.engine.certificate_issuer().to_owned(),
            issued_at: convert_timestamp(certificate.issued_at)?,
            status: certificate.status(approval),
            approval,
            output_sha256: certificate.document.output.to_string(),
            withheld: label_counts(certificate.withheld_by_label()),
            disclosed: label_counts(certificate.disclosed_by_label()),
        })
    }

    /// Checks that the redacted document `document_id` may be downloaded: where
    /// the workspace gates downloads, only once a review has approved the
    /// redaction that wrote it, and not once another redaction replaced it.
    ///
    /// # Errors
    ///
    /// - `Forbidden` if the workspace gates downloads and no review has
    ///   approved the redaction, another redaction replaced it, or the
    ///   redaction was deleted.
    /// - A database error if a connection or a query fails.
    pub async fn check_download(&self, workspace_id: Uuid, document_id: Uuid) -> Result<()> {
        let mut conn = self.postgres.get_connection().await?;
        let settings = review_settings(&mut conn, workspace_id).await?;
        match release_hold(&mut conn, workspace_id, settings, document_id).await? {
            None => Ok(()),
            Some(hold) => Err(ErrorKind::Forbidden.with_message(hold)),
        }
    }

    /// Loads a redaction scoped to the workspace and its certificate, releasing
    /// the connection before the object-store load.
    async fn load_certificate(
        &self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> Result<(WorkspaceRedaction, DocumentCertificate)> {
        let (redaction, blob) = {
            let mut conn = self.postgres.get_connection().await?;
            let redaction = find_redaction(&mut conn, workspace_id, redaction_id).await?;
            let blob = self
                .reader
                .resolve_certificate_blob(&mut conn, &redaction)
                .await?;
            (redaction, blob)
        };
        let certificate = self.reader.load_certificate(workspace_id, &blob).await?;
        Ok((redaction, certificate))
    }
}

/// Where `redaction` stands in its document's reviews under the workspace's
/// review settings, with the approvals that put it there.
async fn review_of(
    conn: &mut PgConn,
    workspace_id: Uuid,
    redaction: &WorkspaceRedaction,
) -> Result<(CertificateApproval, Vec<WorkspaceReviewApproval>)> {
    let settings = review_settings(conn, workspace_id).await?;
    let state = conn.redaction_review_state(redaction).await?;
    Ok((approval(&state, settings), state.approvals))
}

/// What the server saw happen to `redaction`'s file that the certificate does
/// not record, oldest first: the document's upload, the detection's run, and
/// each of `approvals`. A document or detection since deleted leaves its event
/// out.
async fn history(
    conn: &mut PgConn,
    workspace_id: Uuid,
    redaction: &WorkspaceRedaction,
    approvals: &[WorkspaceReviewApproval],
) -> Result<Vec<HistoryEvent<CertificateAction>>> {
    let event = |at: jiff::Timestamp, by: Uuid, action| -> Result<_> {
        Ok(HistoryEvent::new(
            convert_timestamp(at)?,
            by.to_string(),
            action,
        ))
    };
    let mut history = Vec::new();
    if let Some(detection) = conn
        .find_workspace_detection_by_id(workspace_id, redaction.detection_id)
        .await?
    {
        if let Some(document) = conn
            .find_document_in_workspace(workspace_id, detection.input_document_id)
            .await?
        {
            history.push(event(
                document.created_at.into(),
                document.account_id,
                CertificateAction::Uploaded,
            )?);
        }
        history.push(event(
            detection.started_at.into(),
            detection.account_id,
            CertificateAction::Detected,
        )?);
    }
    for approved in approvals {
        history.push(event(
            approved.approved_at.into(),
            approved.account_id,
            CertificateAction::Approved,
        )?);
    }
    Ok(history)
}

/// Why the redacted document `document_id` may not be downloaded yet, or
/// `None` when it may: under `settings` that gate downloads, only once a
/// review has approved the redaction that wrote it, and not once another
/// redaction replaced it.
async fn release_hold(
    conn: &mut PgConn,
    workspace_id: Uuid,
    settings: ReviewSettings,
    document_id: Uuid,
) -> Result<Option<&'static str>> {
    if !settings.gate_downloads {
        return Ok(None);
    }
    let Some(redaction) = conn
        .find_redaction_by_output(workspace_id, document_id)
        .await?
    else {
        return Ok(Some(
            "This redacted file's redaction was deleted, so no review can release it",
        ));
    };
    let state = conn.redaction_review_state(&redaction).await?;
    Ok(match approval(&state, settings) {
        CertificateApproval::Approved => None,
        CertificateApproval::Superseded => {
            Some("A review approved another redaction of this document in this file's place")
        }
        CertificateApproval::Pending | CertificateApproval::Untracked => {
            Some("This workspace releases a redacted file only once a review approves it")
        }
    })
}

/// A workspace's review settings.
pub(crate) async fn review_settings(
    conn: &mut PgConn,
    workspace_id: Uuid,
) -> Result<ReviewSettings> {
    Ok(conn
        .find_workspace_by_id(workspace_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::Workspace))?
        .settings
        .or_default()
        .review)
}

/// Where a redaction stands in the review its workspace's `settings` ask
/// for, from what its document's reviews say about it: replaced by a later
/// approval of another redaction, approved, awaiting a decision (or one the
/// workspace requires), or untracked.
fn approval(state: &RedactionReviewState, settings: ReviewSettings) -> CertificateApproval {
    if state.superseded {
        CertificateApproval::Superseded
    } else if state.approved {
        CertificateApproval::Approved
    } else if state.open || settings.required {
        CertificateApproval::Pending
    } else {
        CertificateApproval::Untracked
    }
}

/// The accounts named in `by`, each once, in the order first named. A name
/// that is not an account id is skipped.
fn named_accounts<'a>(by: impl Iterator<Item = &'a str>) -> Vec<Uuid> {
    let mut accounts = Vec::new();
    for account in by.filter_map(|name| name.parse::<Uuid>().ok()) {
        if !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    accounts
}

/// A certificate's counts by label, keyed by each label's id.
fn label_counts(counts: BTreeMap<&LabelRef, usize>) -> BTreeMap<String, usize> {
    counts
        .into_iter()
        .map(|(label, count)| (label.to_string(), count))
        .collect()
}

/// Carries a timestamp across jiff's major versions: the engine's are jiff 1's,
/// the server's jiff 0.2's. RFC 3339 carries one into the other losslessly.
fn convert_timestamp<T: FromStr>(at: impl Display) -> Result<T>
where
    T::Err: Display,
{
    at.to_string().parse().map_err(|err: T::Err| {
        ErrorKind::InternalServerError
            .with_message("Failed to convert a timestamp")
            .with_context(err.to_string())
    })
}

/// An account as a certificate's reader sees it: its display name and email
/// (`Jane Doe <jane@example.com>`), or its email alone when it has no display
/// name.
fn contact(account: &Account) -> String {
    match &account.display_name {
        Some(display_name) => format!("{display_name} <{}>", account.email_address),
        None => account.email_address.clone(),
    }
}

/// Loads a redaction scoped to the workspace, or a `NotFound`. A redaction id is
/// globally unique, so it is resolved within the workspace through its detection.
async fn find_redaction(
    conn: &mut PgConn,
    workspace_id: Uuid,
    redaction_id: Uuid,
) -> Result<WorkspaceRedaction> {
    conn.find_redaction_in_workspace(workspace_id, redaction_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::Redaction))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(approved: bool, superseded: bool, open: bool) -> RedactionReviewState {
        RedactionReviewState {
            approved,
            superseded,
            open,
            approvals: Vec::new(),
        }
    }

    #[test]
    fn a_later_approval_outranks_this_one_and_this_one_an_open_review() {
        let optional = ReviewSettings::default();
        assert_eq!(
            approval(&state(true, true, true), optional),
            CertificateApproval::Superseded
        );
        assert_eq!(
            approval(&state(true, false, true), optional),
            CertificateApproval::Approved
        );
        assert_eq!(
            approval(&state(false, false, true), optional),
            CertificateApproval::Pending
        );
        assert_eq!(
            approval(&state(false, false, false), optional),
            CertificateApproval::Untracked
        );
    }

    #[test]
    fn a_required_review_holds_a_redaction_none_has_approved() {
        let required = ReviewSettings {
            required: true,
            ..ReviewSettings::default()
        };
        assert_eq!(
            approval(&state(false, false, false), required),
            CertificateApproval::Pending
        );
        assert_eq!(
            approval(&state(true, false, false), required),
            CertificateApproval::Approved
        );
    }
}
