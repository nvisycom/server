//! Read side of the pipeline-run blob store: loading a run's staged outputs.

use elide_runtime::PendingReport;
use elide_runtime::certificate::DocumentCertificate;
use elide_runtime::elide::audit::AuditDigest;
use elide_runtime::elide::report::{AppliedReport, Artifacts};
use elide_runtime::elide::schema::{Schema, Stored};
use elide_runtime::file::Document;
use jiff::Timestamp;
use nvisy_postgres::model::{Blob, WorkspaceDetection, WorkspaceDocument, WorkspaceRedaction};
use nvisy_postgres::query::WorkspaceBlobRepository;
use nvisy_postgres::{JiffTimestamp, PgConn};
use nvisy_s3::{DocumentKey, IntermediateKey, ObjectKey, ReportKey};
use uuid::Uuid;

use crate::response::{ErrorKind, Result};
use crate::service::{CryptoService, Infra};

/// Loads a pipeline run's staged outputs from the first-party blob store: reads
/// and decrypts analyses, applied reports, certificates and enrichment
/// intermediates, decodes them, and checks each that records a digest against
/// it. Its write counterpart is [`ArtifactWriter`].
///
/// Cloneable and cheap to pass around: it holds the shared [`Infra`] clients
/// (all `Arc`-backed) and takes the per-request database connection as a method
/// argument.
///
/// [`ArtifactWriter`]: crate::service::ArtifactWriter
#[derive(Clone)]
#[must_use = "service does nothing unless you use it"]
pub struct ArtifactReader {
    infra: Infra,
    crypto: CryptoService,
}

impl ArtifactReader {
    /// Creates a new [`ArtifactReader`] over the internal object store and crypto.
    pub fn new(infra: Infra, crypto: CryptoService) -> Self {
        Self { infra, crypto }
    }

    /// Resolves the blob holding a detection's analysis (its report).
    ///
    /// The connection-bound step of loading an analysis; pair with [`load_report`]
    /// to release the connection before the object-store round-trip. A detection
    /// with no report yet (409) and one whose report blob has been reclaimed
    /// (404) map to distinct responses.
    ///
    /// [`load_report`]: Self::load_report
    ///
    /// # Errors
    ///
    /// - `Conflict` if the detection has no report yet.
    /// - `NotFound` if the report's blob has been reclaimed.
    /// - A database error if either lookup fails.
    pub async fn resolve_report_blob(
        &self,
        conn: &mut PgConn,
        detection: &WorkspaceDetection,
    ) -> Result<Blob> {
        // The report is the detection's `report_blob_id`. A NULL pointer is
        // two distinct cases the status disambiguates: on a completed detection the
        // bytes were reclaimed on retention (404), otherwise the analysis has not
        // been produced yet (409).
        if detection.report_blob_id.is_none() && !detection.status.is_complete() {
            return Err(ErrorKind::Conflict.with_message("Detection has no analysis yet"));
        }
        blob_or_gone(
            conn,
            detection.report_blob_id,
            detection.report_expires_at,
            "The analysis for this detection has been deleted",
        )
        .await
    }

    /// Loads and decodes an analysis from its already-resolved report blob. Holds
    /// no database connection: only object-store I/O and decryption, so a caller
    /// can run it after releasing its connection.
    ///
    /// The report is read through the built-in [`Schema`], which maps each entity
    /// group's modality name back to its built-in type and checks the decoded
    /// report against the digest recorded on the blob when it was written.
    ///
    /// # Errors
    ///
    /// - `InternalServerError` if the blob's storage path is not a valid report
    ///   key, if the blob has no valid recorded digest, if the object is missing
    ///   from storage, if reading its bytes fails, if decrypting them fails, or if
    ///   the report cannot be decoded or does not match its digest.
    /// - A storage error if the object store rejects the read.
    pub async fn load_report(
        &self,
        workspace_id: Uuid,
        report_blob: &Blob,
    ) -> Result<PendingReport> {
        self.load_stored::<ReportKey, _>(workspace_id, report_blob, "report")
            .await
    }

    /// Resolves the blob holding a detection's enrichment intermediates.
    ///
    /// The connection-bound step; pair with [`load_intermediates`] to release the
    /// connection before the object-store round-trip. A detection whose modality
    /// produced no enrichment (text, tabular) has none — a `None` reference maps
    /// to a 404, distinct from a reference to a reclaimed blob.
    ///
    /// [`load_intermediates`]: Self::load_intermediates
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection has no intermediates reference, or its blob
    ///   has been reclaimed.
    /// - A database error if the blob lookup fails.
    pub async fn resolve_intermediates_blob(
        &self,
        conn: &mut PgConn,
        detection: &WorkspaceDetection,
    ) -> Result<Blob> {
        blob_or_gone(
            conn,
            detection.intermediate_blob_id,
            detection.intermediate_expires_at,
            "The intermediates for this detection are not available",
        )
        .await
    }

    /// Loads and decodes a detection's enrichment intermediates from its
    /// already-resolved blob. Holds no database connection: only object-store I/O
    /// and decryption.
    ///
    /// The [`Artifacts`] are read through the built-in [`Schema`], which maps
    /// each group's modality name back to its concrete artifact type and checks
    /// the decoded set against the digest recorded on the blob.
    ///
    /// # Errors
    ///
    /// - `InternalServerError` if the blob's storage path is not a valid
    ///   intermediates key, if the blob has no valid recorded digest, if the
    ///   object is missing from storage, if reading its bytes fails, if decrypting
    ///   them fails, or if the artifacts cannot be decoded or do not match their
    ///   digest.
    /// - A storage error if the object store rejects the read.
    pub async fn load_intermediates(
        &self,
        workspace_id: Uuid,
        intermediates_blob: &Blob,
    ) -> Result<Artifacts> {
        self.load_stored::<IntermediateKey, _>(workspace_id, intermediates_blob, "intermediates")
            .await
    }

    /// Loads and decodes a redaction's applied report from its already-resolved
    /// blob: the [`AppliedReport`], the record of what the redaction redacted.
    /// Holds no database connection: only object-store I/O and decryption.
    ///
    /// The report is read through the built-in [`Schema`], which checks it
    /// against the digest recorded on the blob. An applied report's digest never
    /// matches a report's, so a detection analysis is never read back as one.
    ///
    /// # Errors
    ///
    /// - `InternalServerError` if the blob's storage path is not a valid report
    ///   key, if the blob has no valid recorded digest, if the object is missing
    ///   from storage, if reading its bytes fails, if decrypting them fails, or if
    ///   the report cannot be decoded or does not match its digest.
    /// - A storage error if the object store rejects the read.
    pub async fn load_applied_report(
        &self,
        workspace_id: Uuid,
        applied_report_blob: &Blob,
    ) -> Result<AppliedReport> {
        self.load_stored::<ReportKey, _>(workspace_id, applied_report_blob, "applied report")
            .await
    }

    /// Resolves the blob holding a redaction's applied report.
    ///
    /// The connection-bound step of loading an applied report; pair with
    /// [`load_applied_report`] to release the connection before the object-store
    /// round-trip. A redaction always produces an applied report, so a NULL pointer
    /// means its blob has since been reclaimed (404).
    ///
    /// [`load_applied_report`]: Self::load_applied_report
    ///
    /// # Errors
    ///
    /// - `NotFound` if the applied report's blob has been reclaimed.
    /// - A database error if the lookup fails.
    pub async fn resolve_applied_report_blob(
        &self,
        conn: &mut PgConn,
        redaction: &WorkspaceRedaction,
    ) -> Result<Blob> {
        blob_or_gone(
            conn,
            redaction.applied_report_blob_id,
            redaction.applied_report_expires_at,
            "The applied report for this redaction has been deleted",
        )
        .await
    }

    /// Resolves the blob holding a redaction's certificate.
    ///
    /// The connection-bound step of loading a certificate; pair with
    /// [`load_certificate`] to release the connection before the object-store
    /// round-trip. A redaction always issues a certificate, so a NULL pointer
    /// means its blob has since been reclaimed (404).
    ///
    /// [`load_certificate`]: Self::load_certificate
    ///
    /// # Errors
    ///
    /// - `NotFound` if the certificate's blob has been reclaimed.
    /// - A database error if the lookup fails.
    pub async fn resolve_certificate_blob(
        &self,
        conn: &mut PgConn,
        redaction: &WorkspaceRedaction,
    ) -> Result<Blob> {
        blob_or_gone(
            conn,
            redaction.certificate_blob_id,
            redaction.certificate_expires_at,
            "The certificate for this redaction has been deleted",
        )
        .await
    }

    /// Loads and decodes a redaction's [`DocumentCertificate`] from its already-resolved
    /// blob. Holds no database connection: only object-store I/O and decryption.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the object is missing from storage (its bytes were purged
    ///   after the blob was looked up).
    /// - `InternalServerError` if the blob's storage path is not a valid report
    ///   key, if reading its bytes fails, if decrypting them fails, or if the
    ///   certificate cannot be decoded.
    /// - A storage error if the object store rejects the read.
    pub async fn load_certificate(
        &self,
        workspace_id: Uuid,
        certificate_blob: &Blob,
    ) -> Result<DocumentCertificate> {
        let plaintext = self
            .read_decrypted::<ReportKey>(
                workspace_id,
                &certificate_blob.storage_path,
                "certificate",
            )
            .await?
            .ok_or_else(|| {
                ErrorKind::NotFound.with_message("The certificate is missing from storage")
            })?;
        serde_json::from_slice(&plaintext).map_err(|err| {
            ErrorKind::InternalServerError
                .with_message("Failed to decode certificate")
                .with_context(err.to_string())
        })
    }

    /// Reads a document's bytes from its blob and builds an engine [`Document`],
    /// stamping the run's id as the correlation id.
    ///
    /// The document's name is its original filename, and its format is resolved
    /// from the document's `file_extension` (the trusted, `NOT NULL` column the
    /// codec dispatches on — the filename may lie about the type). The name is the
    /// engine's identity for the document: it roots every part path and is how
    /// `anonymize` matches a report back to its document, so redaction would
    /// silently no-op if it differed between passes. Both detect and redact build
    /// from the same document through here, so the name is identical by
    /// construction.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the object is missing from storage (its bytes were purged
    ///   after the blob was looked up).
    /// - `InternalServerError` if the blob's storage path is not a valid document
    ///   key, if reading its bytes fails, or if decrypting them with the workspace
    ///   key fails.
    /// - A storage error if the object store rejects the read.
    pub async fn build_document(
        &self,
        document: &WorkspaceDocument,
        blob: &Blob,
        correlation_id: Uuid,
    ) -> Result<Document> {
        let bytes = self
            .read_decrypted::<DocumentKey>(document.workspace_id, &blob.storage_path, "document")
            .await?
            .ok_or_else(|| {
                ErrorKind::NotFound.with_message("Document content is missing from storage")
            })?;
        Ok(Document::new(document.original_filename.clone(), bytes)
            .with_extension(document.file_extension.clone())
            .with_correlation_id(correlation_id))
    }

    /// Reads, decrypts and decodes the [`Stored`] value in `blob`, from `K`'s
    /// store, through the built-in [`Schema`], checking it against the digest
    /// recorded on the blob. `what` names the content in error messages.
    async fn load_stored<K: ObjectKey, T: Stored>(
        &self,
        workspace_id: Uuid,
        blob: &Blob,
        what: &str,
    ) -> Result<T> {
        let expected = recorded_digest(blob)?;
        let plaintext = self
            .read_decrypted::<K>(workspace_id, &blob.storage_path, what)
            .await?
            .ok_or_else(|| {
                ErrorKind::InternalServerError
                    .with_message(format!("The {what} is missing from storage"))
            })?;
        Schema::builtin()
            .read(
                &expected,
                &mut serde_json::Deserializer::from_slice(&plaintext),
            )
            .map_err(|err| {
                ErrorKind::InternalServerError
                    .with_message(format!("Failed to decode {what}"))
                    .with_context(err.to_string())
            })
    }

    /// Reads and decrypts the object at `storage_path` in `K`'s store, or `None`
    /// if it is missing. `what` names the content in error messages.
    async fn read_decrypted<K: ObjectKey>(
        &self,
        workspace_id: Uuid,
        storage_path: &str,
        what: &str,
    ) -> Result<Option<Vec<u8>>> {
        let key = K::from_str(storage_path).map_err(|err| {
            ErrorKind::InternalServerError
                .with_message(format!("Invalid {what} storage key"))
                .with_context(err.to_string())
        })?;
        let Some(ciphertext) = self.infra.blobs.get_bytes(&key).await? else {
            return Ok(None);
        };
        let plaintext = self
            .crypto
            .decrypt(workspace_id, &ciphertext)
            .map_err(|err| {
                ErrorKind::InternalServerError
                    .with_message(format!("Failed to decrypt {what}"))
                    .with_context(err.to_string())
            })?;
        Ok(Some(plaintext))
    }
}

/// Fetches a blob by its optional id, mapping a reclaimed or expired blob to a
/// 404 with `gone_message`. A `None` id is the reclaimed case too: once the
/// bytes pass retention the referrer's pointer is nulled (the row is kept), so
/// an absent pointer and an absent blob row are the same "gone" outcome. A
/// referrer past `expires_at` is gone already, before the reaper clears its
/// pointer. Shared by the report, intermediate, applied report and certificate
/// resolvers, which differ only in their columns and message.
async fn blob_or_gone(
    conn: &mut PgConn,
    blob_id: Option<Uuid>,
    expires_at: Option<JiffTimestamp>,
    gone_message: &'static str,
) -> Result<Blob> {
    let gone = || ErrorKind::NotFound.with_message(gone_message);
    if expires_at.is_some_and(|at| Timestamp::from(at) <= Timestamp::now()) {
        return Err(gone());
    }
    let blob_id = blob_id.ok_or_else(gone)?;
    conn.find_blob_by_id(blob_id).await?.ok_or_else(gone)
}

/// The engine digest recorded on a report, applied report or intermediates blob when it
/// was written, which the decoded content must match.
///
/// # Errors
///
/// `InternalServerError` if the blob has no digest or it is not a valid one.
pub(crate) fn recorded_digest(blob: &Blob) -> Result<AuditDigest> {
    let digest = blob.audit_digest.as_deref().ok_or_else(|| {
        ErrorKind::InternalServerError.with_message("Stored analysis has no recorded digest")
    })?;
    let bytes = <[u8; 32]>::try_from(digest).map_err(|_| {
        ErrorKind::InternalServerError
            .with_message("Stored analysis has an invalid recorded digest")
            .with_context(format!("expected 32 bytes, found {}", digest.len()))
    })?;
    Ok(AuditDigest::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use nvisy_postgres::model::NewBlob;
    use nvisy_postgres::test_util::TestDatabase;

    use super::*;

    #[tokio::test]
    async fn a_referrer_past_its_expiry_is_gone_before_the_reaper_runs() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let mut conn = db.client.get_connection().await?;
        let blob = conn
            .find_or_create_blob(NewBlob::test(seeded.workspace_id))
            .await?;
        let hour = jiff::SignedDuration::from_hours(1);
        let later = JiffTimestamp::from(Timestamp::now() + hour);
        let earlier = JiffTimestamp::from(Timestamp::now() - hour);

        let live = blob_or_gone(&mut conn, Some(blob.id), Some(later), "gone").await?;
        assert_eq!(live.id, blob.id);
        let kept = blob_or_gone(&mut conn, Some(blob.id), None, "gone").await?;
        assert_eq!(kept.id, blob.id);

        // Its pointer and blob are still there, but it has expired.
        let expired = blob_or_gone(&mut conn, Some(blob.id), Some(earlier), "gone")
            .await
            .expect_err("an expired referrer is gone");
        assert_eq!(expired.kind(), ErrorKind::NotFound);
        Ok(())
    }
}
