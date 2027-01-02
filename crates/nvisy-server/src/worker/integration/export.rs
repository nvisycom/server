//! The export path: pushing workspace files out to a connection.
//!
//! [`Exporter`] streams a stored file from the first-party blob store, decrypts
//! it, and uploads it to the connection as a new provider file, recording each
//! export so a later run does not push it again. Stateless beyond its [`Infra`]
//! and connector, so it is cheap to clone.

use std::collections::HashSet;
use std::io;
use std::str::FromStr;

use bytes::Bytes;
use futures::{Stream, TryStreamExt};
use nvisy_core::{ByteStream, Error as CoreError, FileUpload};
use nvisy_postgres::PgConn;
use nvisy_postgres::model::{Blob, WorkspaceConnection, WorkspaceDocument};
use nvisy_postgres::query::{
    DocumentWithBlob, WorkspaceDocumentRepository, WorkspaceRedactionRepository,
};
use nvisy_postgres::types::DocumentKind;
use nvisy_s3::DocumentKey;
use tokio::io::AsyncRead;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use super::connector::Connector;
use super::count_transferred;
use super::file_source::FileSource;
use super::naming::{export_key, mime_from_extension};
use crate::domain::WorkspaceSettings;
use crate::response::{ErrorKind, Result};
use crate::service::{ConnectionConfig, CryptoService, Infra};

/// Tracing target for connection sync operations.
const TRACING_TARGET: &str = "nvisy_server::worker::integration";

/// Object-store key prefix for scheduled redacted exports, keeping them apart
/// from imported originals.
const EXPORT_PREFIX_REDACTED: &str = "redacted/";

/// Object-store key prefix for manually exported files.
const EXPORT_PREFIX_SELECTED: &str = "exports/";

/// Keeps the files among `files` that may leave the workspace as the batch is
/// selected: every original, and, where the workspace gates downloads, only the
/// redacted files whose redaction a review approved and no later approval
/// replaced. Each one held back is logged and dropped. Each upload checks its
/// file again as it starts.
async fn released(
    conn: &mut PgConn,
    workspace_id: Uuid,
    files: Vec<DocumentWithBlob>,
) -> Result<Vec<DocumentWithBlob>> {
    if !WorkspaceSettings::load(conn, workspace_id)
        .await?
        .review
        .gate_downloads
    {
        return Ok(files);
    }
    let redacted: Vec<Uuid> = files
        .iter()
        .filter(|file| file.document.kind == DocumentKind::Redacted)
        .map(|file| file.document.id)
        .collect();
    let approved: HashSet<Uuid> = conn
        .list_approved_outputs(workspace_id, &redacted)
        .await?
        .into_iter()
        .collect();
    Ok(files
        .into_iter()
        .filter(|file| {
            let held = file.document.kind == DocumentKind::Redacted
                && !approved.contains(&file.document.id);
            if held {
                tracing::debug!(
                    target: TRACING_TARGET,
                    file_id = %file.document.id,
                    "Holding back a redacted file no review has released",
                );
            }
            !held
        })
        .collect())
}

/// Exports workspace files out to a connection.
#[derive(Clone)]
pub(super) struct Exporter {
    infra: Infra,
    crypto: CryptoService,
    connector: Connector,
    /// Maximum files uploaded concurrently within a single export batch.
    export_concurrency: usize,
}

impl Exporter {
    pub(super) fn new(
        infra: Infra,
        crypto: CryptoService,
        connector: Connector,
        export_concurrency: usize,
    ) -> Self {
        Self {
            infra,
            crypto,
            connector,
            // At least one, so a misconfigured zero never stalls the pipeline.
            export_concurrency: export_concurrency.max(1),
        }
    }

    /// Exports a caller-selected set of workspace files to the connection, each
    /// as a new provider file. Ids not found in the workspace, and redacted
    /// files held back until a review approves them, are skipped.
    /// Returns the number exported. Backs the manual export endpoint.
    #[tracing::instrument(
        name = "sync.export_selected",
        skip_all,
        fields(connection_id = %connection.id, selected = file_ids.len()),
    )]
    pub(super) async fn export_selected(
        &self,
        connection: &WorkspaceConnection,
        config: &ConnectionConfig,
        file_ids: Vec<Uuid>,
    ) -> Result<u64> {
        tracing::debug!(target: TRACING_TARGET, "Exporting selected files to connection");

        let files = {
            let mut conn = self.infra.postgres.get_connection().await?;
            let files = conn
                .find_documents_with_blobs(connection.workspace_id, &file_ids)
                .await?;
            if files.len() != file_ids.len() {
                tracing::warn!(
                    target: TRACING_TARGET,
                    requested = file_ids.len(),
                    resolved = files.len(),
                    "Skipping export of files not found in the workspace or with reclaimed content",
                );
            }
            released(&mut conn, connection.workspace_id, files).await?
        };
        let exported = self
            .export_files(connection, config, files, EXPORT_PREFIX_SELECTED)
            .await?;

        tracing::debug!(target: TRACING_TARGET, exported, "Selected export complete");
        Ok(exported)
    }

    /// Exports every redacted output in the connection's workspace that has not
    /// yet been exported to this connection and may leave the workspace. Backs
    /// scheduled export syncs. One held back until a review approves it is not
    /// recorded, so a later run exports it once one does.
    ///
    /// Each redacted file is streamed out and its export recorded so a later run
    /// does not push it again. A single file failing is logged and skipped rather
    /// than aborting the run. Returns the number of files exported.
    #[tracing::instrument(
        name = "sync.export_redacted",
        skip_all,
        fields(connection_id = %connection.id),
    )]
    pub(super) async fn export_redacted(
        &self,
        connection: &WorkspaceConnection,
        config: &ConnectionConfig,
    ) -> Result<u64> {
        tracing::debug!(target: TRACING_TARGET, "Exporting redacted outputs to connection");

        let pending = {
            let mut conn = self.infra.postgres.get_connection().await?;
            let pending = conn
                .redacted_documents_not_exported(connection.workspace_id, connection.id)
                .await?;
            released(&mut conn, connection.workspace_id, pending).await?
        };
        let exported = self
            .export_files(connection, config, pending, EXPORT_PREFIX_REDACTED)
            .await?;

        tracing::debug!(target: TRACING_TARGET, exported, "Redacted export complete");
        Ok(exported)
    }

    /// Exports each file to the connection as a new provider file, recording the
    /// export so it is not pushed again. A file service creates a new file named
    /// after the output; an object store writes it under `object_prefix` so
    /// exports never overwrite imported originals. A single file failing is logged
    /// and skipped rather than aborting the run. Returns the number exported.
    ///
    /// Files are uploaded with bounded concurrency (up to `export_concurrency` at
    /// once), mirroring the import pipeline. Each export is independent (its own
    /// read/decrypt/upload/record), so concurrency preserves the per-file
    /// skip-on-failure behavior.
    ///
    /// The provider source is connected once for the whole batch (validating the
    /// endpoint and refreshing an OAuth token at most once), not per file, and is
    /// shared by the concurrent uploads. A connect failure is a batch-wide fault
    /// and is propagated, so the run is recorded as failed rather than silently
    /// reporting zero exports.
    async fn export_files(
        &self,
        connection: &WorkspaceConnection,
        config: &ConnectionConfig,
        files: Vec<DocumentWithBlob>,
        object_prefix: &str,
    ) -> Result<u64> {
        let source = self.connector.file_source(connection, config).await?;
        let source = source.as_ref();
        let object_store = matches!(config, ConnectionConfig::ObjectStore(_));

        Ok(
            count_transferred(files, self.export_concurrency, |file| async move {
                let remote_key = export_key(&file.document, object_store, object_prefix);
                let exported = self
                    .export_one(source, connection, &file.document, &file.blob, &remote_key)
                    .await;
                match &exported {
                    // A redacted file a review stopped releasing is held back,
                    // not failed.
                    Err(err) if err.kind() == ErrorKind::Forbidden => tracing::debug!(
                        target: TRACING_TARGET,
                        file_id = %file.document.id,
                        "Holding back a redacted file no review has released",
                    ),
                    Err(err) => tracing::warn!(
                        target: TRACING_TARGET,
                        file_id = %file.document.id, error = %err,
                        "Skipping file that failed to export",
                    ),
                    Ok(()) => {}
                }
                exported.is_ok()
            })
            .await,
        )
    }

    /// Exports one stored workspace file to `remote_key` on an already-connected
    /// `source`.
    ///
    /// Streams the file's bytes from the files store, decrypts them, and uploads
    /// them to the external store. On success the export is recorded so a
    /// scheduled redacted export never re-pushes a file already exported here.
    /// A redacted file the workspace's review gate no longer releases is
    /// refused before any bytes move, and left unrecorded for a later run.
    #[tracing::instrument(
        name = "sync.export_one",
        skip_all,
        fields(connection_id = %connection.id, file_id = %document.id, key = %remote_key),
    )]
    async fn export_one(
        &self,
        source: &dyn FileSource,
        connection: &WorkspaceConnection,
        document: &WorkspaceDocument,
        blob: &Blob,
        remote_key: &str,
    ) -> Result<()> {
        tracing::debug!(target: TRACING_TARGET, "Exporting file to connection");

        // The batch was filtered when it was selected; an approval since then
        // may have replaced this file, so it is checked again as it leaves.
        if document.kind == DocumentKind::Redacted {
            let mut conn = self.infra.postgres.get_connection().await?;
            if WorkspaceSettings::load(&mut conn, connection.workspace_id)
                .await?
                .review
                .gate_downloads
                && conn
                    .list_approved_outputs(connection.workspace_id, &[document.id])
                    .await?
                    .is_empty()
            {
                return Err(ErrorKind::Forbidden
                    .with_message("No review releases this redacted file any longer"));
            }
        }

        let file_key = DocumentKey::from_str(&blob.storage_path).map_err(|err| {
            ErrorKind::InternalServerError
                .with_message("Invalid file storage path")
                .with_context(err.to_string())
        })?;
        let stored = self.infra.blobs.get(&file_key).await?.ok_or_else(|| {
            ErrorKind::InternalServerError.with_message("File content is missing from storage")
        })?;

        // Stored ciphertext reader -> decrypt -> external streaming upload.
        let plaintext = Box::pin(
            self.crypto
                .decrypt_reader(connection.workspace_id, stored.into_reader()),
        );
        let body: ByteStream = Box::pin(reader_to_stream(plaintext).map_err(|err| {
            CoreError::internal("failed to read the stored file for export").with_source(err)
        }));
        let content_type = mime_from_extension(&document.file_extension);
        // The blob's `file_size_bytes` is the plaintext size (measured on import
        // before encryption), which is exactly what the decrypted body streams out
        // — the Content-Length a provider like Dropbox requires up front.
        source
            .put_stream(FileUpload {
                key: remote_key,
                content_type: content_type.as_str(),
                content_length: u64::try_from(blob.file_size_bytes.max(0)).unwrap_or(0),
                body,
            })
            .await?;

        // Record the export (upsert) so both manual and scheduled paths dedupe:
        // a document exported here is not re-pushed by a later scheduled export.
        self.record_exported_file(document, connection, remote_key)
            .await?;

        tracing::debug!(target: TRACING_TARGET, "File exported");
        Ok(())
    }

    /// Records that a document was exported to a connection so a scheduled export
    /// does not push it again.
    async fn record_exported_file(
        &self,
        document: &WorkspaceDocument,
        connection: &WorkspaceConnection,
        remote_key: &str,
    ) -> Result<()> {
        let mut conn = self.infra.postgres.get_connection().await?;
        conn.record_exported_document(document.id, connection.id, remote_key.to_owned())
            .await?;
        Ok(())
    }
}

/// Adapts the decrypted-file [`AsyncRead`] into a byte stream for the provider
/// upload, surfacing read errors as [`io::Error`]; the caller maps that into its
/// own error type. Lets a stored file be piped blob store → decrypt → provider
/// without buffering the whole body in memory.
fn reader_to_stream<R>(reader: R) -> impl Stream<Item = Result<Bytes, io::Error>> + Unpin + Send
where
    R: AsyncRead + Unpin + Send,
{
    ReaderStream::new(reader)
}
