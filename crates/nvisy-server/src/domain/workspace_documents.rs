//! Workspace document metadata domain logic: list, read, update, delete.
//!
//! Owns the document metadata rules — list-filter resolution against the engine's
//! codec registry, existence checks, and the delete that drops a document's blob
//! reference — in one place, factored out of the handler. The service holds the
//! engine (to resolve format and modality filter tokens). The byte-I/O actions
//! (upload, download) stay in the handler; they load a document through
//! [`find`].
//!
//! [`find`]: WorkspaceDocumentService::find

use std::collections::BTreeSet;

use nvisy_postgres::model::{
    UpdateWorkspaceDocument as UpdateDocumentModel, WorkspaceDocument as DocumentModel,
};
use nvisy_postgres::query::{
    DocumentWithBlob, ListedDocument, WorkspaceBlobRepository, WorkspaceDocumentRepository,
};
use nvisy_postgres::types::{
    CursorPage, CursorPagination, DocumentFilter, DocumentStage, TimeCursor, WithAccountRef,
};
use nvisy_postgres::{AsyncConnection, PgClient, PgConn};
use uuid::Uuid;

use crate::domain::input::ListDocumentsInput;
use crate::domain::output::{BulkDeleteOutcome, WithPolicies};
use crate::domain::workspace_detections::with_policies;
use crate::response::{Error, ErrorKind, Resource, Result};
use crate::service::event::EventEmitter;
use crate::service::{DocumentStager, EngineService, StagedDocument, event};

/// Tracing target for document domain operations.
const TRACING_TARGET: &str = "nvisy_server::domain::document";

/// Lists, reads, updates, and deletes workspace document metadata.
///
/// Holds the Postgres client (acquiring its own connection per call) and the
/// engine (to resolve list-filter format and modality tokens to file extensions).
/// Resolved per request from [`ServiceState`].
///
/// [`ServiceState`]: crate::service::ServiceState
#[derive(Clone)]
pub struct WorkspaceDocumentService {
    postgres: PgClient,
    engine: EngineService,
    stager: DocumentStager,
}

impl WorkspaceDocumentService {
    /// Creates a [`WorkspaceDocumentService`] over its clients.
    #[must_use]
    pub fn new(postgres: PgClient, engine: EngineService, stager: DocumentStager) -> Self {
        Self {
            postgres,
            engine,
            stager,
        }
    }

    /// Records a batch of staged uploads: every document, its blob, and its event
    /// in one transaction. The batch is atomic: on any failure no row is written
    /// and every staged object is reclaimed. After the commit, an object staged
    /// for content that deduplicated onto an existing blob is reclaimed too.
    ///
    /// # Errors
    ///
    /// - `BadRequest` if the batch is empty.
    /// - A database error if a connection or the transaction fails.
    pub async fn commit_uploads(
        &self,
        origin: event::EventOrigin<'_>,
        staged: Vec<StagedDocument>,
    ) -> Result<Vec<DocumentWithBlob>> {
        if staged.is_empty() {
            return Err(ErrorKind::BadRequest.with_message("No documents provided"));
        }

        // Acquisition and commit share the cleanup path: any failure after
        // staging must reclaim the objects, including an exhausted pool.
        let created = match self.insert_uploads(origin, &staged).await {
            Ok(created) => created,
            Err(err) => {
                self.stager.discard(&staged).await;
                return Err(err);
            }
        };

        for (staged_document, entry) in staged.iter().zip(&created) {
            if entry.blob.storage_path != staged_document.blob.storage_path {
                self.stager.discard_object(&staged_document.key).await;
            }
        }

        tracing::info!(
            target: TRACING_TARGET,
            document_count = created.len(),
            "Documents uploaded",
        );
        Ok(created)
    }

    /// Inserts the staged batch's rows and events in one transaction.
    async fn insert_uploads(
        &self,
        origin: event::EventOrigin<'_>,
        staged: &[StagedDocument],
    ) -> Result<Vec<DocumentWithBlob>> {
        let mut conn = self.postgres.get_connection().await?;
        conn.transaction(async |conn| {
            let mut created = Vec::with_capacity(staged.len());
            for staged_document in staged {
                let document = conn
                    .create_workspace_document(
                        staged_document.document.clone(),
                        staged_document.blob.clone(),
                    )
                    .await?;
                // The blob the document was pointed at (shared or freshly created),
                // for the response's content-addressed fields.
                let blob_id = document.blob_id.ok_or_else(|| {
                    ErrorKind::InternalServerError.with_message("Staged blob not found")
                })?;
                let blob = conn.find_blob_by_id(blob_id).await?.ok_or_else(|| {
                    ErrorKind::InternalServerError.with_message("Staged blob not found")
                })?;
                conn.emit_event(
                    origin,
                    event::DocumentCreated {
                        document_id: document.id,
                        document_name: document.display_name.clone(),
                        document_size_bytes: blob.file_size_bytes,
                    },
                )
                .await?;
                created.push(DocumentWithBlob { document, blob });
            }
            Ok::<_, Error>(created)
        })
        .await
    }

    /// Resolves a list query's format and modality facets against the engine's
    /// codec registry into the database filter.
    fn filter(&self, query: ListDocumentsInput) -> Result<DocumentFilter> {
        query.to_filter(&self.engine).map_err(|err| {
            ErrorKind::BadRequest
                .with_message("Unknown document format filter")
                .with_context(err.to_string())
        })
    }

    /// Counts a workspace's originals by stage, resolving the query's format and
    /// modality facets as [`list`](Self::list) does.
    ///
    /// # Errors
    ///
    /// - `BadRequest` if a format or modality filter token matches no known
    ///   extension or modality.
    /// - A database error if a connection or the query fails.
    pub async fn stage_counts(
        &self,
        workspace_id: Uuid,
        query: ListDocumentsInput,
    ) -> Result<Vec<(DocumentStage, i64)>> {
        let filter = self.filter(query)?;
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .count_workspace_documents_by_stage(workspace_id, filter)
            .await?)
    }

    /// Lists a workspace's documents with cursor pagination, each with its backing
    /// blob, creator, state, and latest detection with its policies, resolving the
    /// query's format and modality facets against the engine's codec registry.
    ///
    /// # Errors
    ///
    /// - `BadRequest` if a format or modality filter token matches no known
    ///   extension or modality.
    /// - A database error if a connection or the query fails.
    pub async fn list(
        &self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        query: ListDocumentsInput,
    ) -> Result<CursorPage<WithPolicies<WithAccountRef<ListedDocument>>>> {
        let filter = self.filter(query)?;

        // One snapshot, so a document's latest detection and its policies
        // agree.
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .build_transaction()
            .read_only()
            .repeatable_read()
            .run(async |conn| {
                let page = conn
                    .cursor_list_workspace_documents(workspace_id, pagination, filter)
                    .await?;
                with_policies(conn, page, |row| {
                    row.item
                        .latest_detection
                        .as_ref()
                        .map(|detection| detection.id)
                })
                .await
            })
            .await?)
    }

    /// Finds a document by id within a workspace, with its backing blob and
    /// creator, or a `NotFound`.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the document does not exist in the workspace.
    /// - A database error if a connection or the query fails.
    pub async fn find(
        &self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> Result<WithAccountRef<DocumentWithBlob>> {
        let mut conn = self.postgres.get_connection().await?;
        find_document_with_creator(&mut conn, workspace_id, document_id).await
    }

    /// Updates a document's metadata, returning it with its backing blob and
    /// creator. The update and its event commit together.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the document does not exist in the workspace.
    /// - A database error if a connection or the update transaction fails.
    pub async fn update(
        &self,
        origin: event::EventOrigin<'_>,
        document_id: Uuid,
        document_updates: UpdateDocumentModel,
    ) -> Result<WithAccountRef<DocumentWithBlob>> {
        let mut conn = self.postgres.get_connection().await?;
        find_document(&mut conn, origin.workspace_id, document_id).await?;

        conn.transaction(async |conn| {
            let updated = conn
                .update_workspace_document(document_id, document_updates)
                .await?;
            conn.emit_event(
                origin,
                event::DocumentUpdated {
                    document_id,
                    document_name: updated.display_name.clone(),
                },
            )
            .await?;
            Ok::<(), Error>(())
        })
        .await?;

        tracing::info!(target: TRACING_TARGET, "Document updated");
        find_document_with_creator(&mut conn, origin.workspace_id, document_id).await
    }

    /// Soft-deletes a document, dropping its blob reference, and records the event
    /// atomically. The backing object is not removed here: the reaper reclaims a
    /// blob once its last reference is gone and its retention window has passed.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the document does not exist in the workspace.
    /// - A database error if a connection or the delete transaction fails.
    pub async fn delete(&self, origin: event::EventOrigin<'_>, document_id: Uuid) -> Result<()> {
        let mut conn = self.postgres.get_connection().await?;
        let document = find_document(&mut conn, origin.workspace_id, document_id).await?;

        conn.transaction(async |conn| {
            conn.delete_workspace_document(document.id).await?;
            conn.emit_event(
                origin,
                event::DocumentDeleted {
                    document_id,
                    document_name: document.display_name.clone(),
                },
            )
            .await?;
            Ok::<(), Error>(())
        })
        .await?;

        tracing::info!(target: TRACING_TARGET, "Document deleted");
        Ok(())
    }

    /// Soft-deletes the live documents among the request's ids in one transaction,
    /// dropping each one's blob reference and recording a deletion event, and
    /// reports which ids were deleted versus skipped.
    ///
    /// Idempotent: an id that is unknown, already deleted, in another workspace, or
    /// held by an in-progress detection is reported as skipped rather than failing.
    ///
    /// # Errors
    ///
    /// - A database error if a connection or the delete transaction fails.
    pub async fn bulk_delete(
        &self,
        origin: event::EventOrigin<'_>,
        document_ids: Vec<Uuid>,
    ) -> Result<BulkDeleteOutcome> {
        let requested: BTreeSet<Uuid> = document_ids.into_iter().collect();
        let requested: Vec<Uuid> = requested.into_iter().collect();

        let mut conn = self.postgres.get_connection().await?;
        let documents = conn
            .transaction(async |conn| {
                let documents = conn
                    .delete_documents_in_workspace(origin.workspace_id, &requested)
                    .await?;
                for document in &documents {
                    conn.emit_event(
                        origin,
                        event::DocumentDeleted {
                            document_id: document.id,
                            document_name: document.display_name.clone(),
                        },
                    )
                    .await?;
                }
                Ok::<_, Error>(documents)
            })
            .await?;

        let deleted_ids: BTreeSet<Uuid> = documents.iter().map(|document| document.id).collect();
        let skipped: Vec<Uuid> = requested
            .into_iter()
            .filter(|id| !deleted_ids.contains(id))
            .collect();
        let deleted: Vec<Uuid> = deleted_ids.into_iter().collect();

        tracing::info!(
            target: TRACING_TARGET,
            deleted = deleted.len(),
            skipped = skipped.len(),
            "Documents bulk-deleted",
        );
        Ok(BulkDeleteOutcome { deleted, skipped })
    }
}

/// Finds a document within a workspace, or a `NotFound` error.
async fn find_document(
    conn: &mut PgConn,
    workspace_id: Uuid,
    document_id: Uuid,
) -> Result<DocumentModel> {
    conn.find_document_in_workspace(workspace_id, document_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::Document))
}

/// Finds a document within a workspace, with its backing blob and uploader's
/// identity, or a `NotFound` error.
async fn find_document_with_creator(
    conn: &mut PgConn,
    workspace_id: Uuid,
    document_id: Uuid,
) -> Result<WithAccountRef<DocumentWithBlob>> {
    conn.find_document_in_workspace_with_creator(workspace_id, document_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::Document))
}
