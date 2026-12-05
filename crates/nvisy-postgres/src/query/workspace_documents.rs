//! Workspace documents repository for managing human-facing files.
//!
//! A document is the human-facing file: an uploaded/imported original or a
//! redacted output. Its bytes live in a [`Blob`], shared and ref-counted;
//! creating a document records a reference to its blob and soft-deleting one drops
//! that reference, both in the same transaction as the document write. Each
//! document carries its own retention expiry, released past its window by the
//! reaper's referrer cleanup; object reclamation lives on the blob, which
//! [`WorkspaceBlobRepository`] owns.
//!
//! [`Blob`]: crate::model::Blob
//! [`WorkspaceBlobRepository`]: crate::query::WorkspaceBlobRepository

use std::future::Future;

use diesel::dsl::{Eq, InnerJoin, IntoBoxed, LeftJoin, LeftJoinOn, Nullable};
use diesel::pg::Pg;
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use pgtrgm::expression_methods::TrgmExpressionMethods;
use uuid::Uuid;

use crate::model::{
    Blob, NewBlob, NewWorkspaceDocument, NewWorkspaceDocumentExport, NewWorkspaceDocumentImport,
    UpdateWorkspaceDocument, WorkspaceDetection, WorkspaceDocument, WorkspaceDocumentState,
};
use crate::query::search::ilike_contains;
use crate::query::workspace_blobs::WorkspaceBlobRepository;
use crate::schema::{
    accounts, workspace_blobs, workspace_detections, workspace_document_states, workspace_documents,
};
use crate::types::{
    AccountRefRow, CursorPage, CursorPagination, DocumentFilter, DocumentKind, DocumentStage,
    TimeCursor, WithAccountRef, keyset, total,
};
use crate::{Error, PgConnection, Result, schema};

/// A document paired with its backing blob.
///
/// The document carries the human-facing fields (name, kind, creator); the blob
/// carries the content-addressed fields (extension, size, hash) and storage
/// location. Listings and lookups return the pair so a response never needs a
/// second query for the blob.
#[derive(Debug, Clone)]
pub struct DocumentWithBlob {
    /// The document.
    pub document: WorkspaceDocument,
    /// The document's backing blob.
    pub blob: Blob,
}

/// A listed document: the document, its backing blob, what its detections,
/// redactions, and reviews add up to, and its latest detection.
#[derive(Debug, Clone)]
pub struct ListedDocument {
    /// The document.
    pub document: WorkspaceDocument,
    /// The document's backing blob.
    pub blob: Blob,
    /// What its detections, redactions, and reviews add up to; `None` for a
    /// redacted document.
    pub state: Option<WorkspaceDocumentState>,
    /// Its latest live detection.
    pub latest_detection: Option<WorkspaceDetection>,
}

/// A document list row as loaded: the document, its blob, its creator, and its
/// left-joined state and latest detection.
type ListedRow = (
    WorkspaceDocument,
    Blob,
    AccountRefRow,
    Option<WorkspaceDocumentState>,
    Option<WorkspaceDetection>,
);

/// A live document imported from a connection, for deletion reconciliation.
///
/// A `source_key` no longer present in the remote listing identifies a document
/// whose source object was removed.
#[derive(Debug, Clone, Queryable)]
pub struct ImportedDocumentRef {
    /// The connection-side key the document was imported from.
    pub source_key: String,
    /// The imported document's id.
    pub document_id: Uuid,
    /// The backing blob's object-store path.
    pub storage_path: String,
}

/// Repository for workspace document database operations.
///
/// Handles document lifecycle management: upload/import tracking, blob
/// reference-counting on create and delete, export tracking, and listing.
pub trait WorkspaceDocumentRepository {
    /// Creates a document backed by `new_blob`, sharing an existing blob with
    /// identical content or inserting a fresh one, all in one transaction so the
    /// document and its blob reference commit together.
    fn create_workspace_document(
        &mut self,
        new_document: NewWorkspaceDocument,
        new_blob: NewBlob,
    ) -> impl Future<Output = Result<WorkspaceDocument>> + Send;

    /// Creates a document (backed by `new_blob`) and records its import origin
    /// (the connection and remote object key it came from) in one transaction.
    fn record_imported_document(
        &mut self,
        new_document: NewWorkspaceDocument,
        new_blob: NewBlob,
        connection_id: Uuid,
        source_key: String,
    ) -> impl Future<Output = Result<WorkspaceDocument>> + Send;

    /// Finds a document by ID within a specific workspace.
    ///
    /// Provides workspace-scoped access control at the database level.
    fn find_document_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceDocument>>> + Send;

    /// Finds a live document within a workspace and locks its row until the
    /// transaction ends (`FOR UPDATE`).
    ///
    /// The reaper's document sweep skips locked rows, so a caller that starts
    /// work on the document (a detection) can re-check its bytes under the lock
    /// and commit before the sweep can release them.
    fn lock_document_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceDocument>>> + Send;

    /// Finds a document by id within a workspace, paired with its backing blob and
    /// the handle and avatar of the account that created it.
    ///
    /// Provides workspace-scoped access control at the database level.
    fn find_document_in_workspace_with_creator(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> impl Future<Output = Result<Option<WithAccountRef<DocumentWithBlob>>>> + Send;

    /// Returns the remote object keys already imported (live) from a connection.
    ///
    /// Used to skip re-importing objects during a connection sync.
    fn imported_keys_for_connection(
        &mut self,
        connection_id: Uuid,
    ) -> impl Future<Output = Result<Vec<String>>> + Send;

    /// Records that `document_id` was exported to `connection_id` under
    /// `remote_key`, so a scheduled redacted export does not push it again.
    fn record_exported_document(
        &mut self,
        document_id: Uuid,
        connection_id: Uuid,
        remote_key: String,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Returns the live redacted documents in `connection`'s workspace that have
    /// not yet been exported to that connection, each with its backing blob. Backs
    /// scheduled export.
    fn redacted_documents_not_exported(
        &mut self,
        workspace_id: Uuid,
        connection_id: Uuid,
    ) -> impl Future<Output = Result<Vec<DocumentWithBlob>>> + Send;

    /// Returns the live documents in a workspace for a set of ids, each with its
    /// backing blob, in one query. Unknown or soft-deleted ids are absent; a
    /// document whose blob is gone is also absent. Backs batch export.
    fn find_documents_with_blobs(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<DocumentWithBlob>>> + Send;

    /// Returns each live document imported from a connection, for deletion
    /// reconciliation (a source key absent from the remote listing identifies a
    /// removed source object).
    fn imported_documents_for_connection(
        &mut self,
        connection_id: Uuid,
    ) -> impl Future<Output = Result<Vec<ImportedDocumentRef>>> + Send;

    /// Updates a document with new metadata or settings.
    fn update_workspace_document(
        &mut self,
        document_id: Uuid,
        updates: UpdateWorkspaceDocument,
    ) -> impl Future<Output = Result<WorkspaceDocument>> + Send;

    /// Soft-deletes a document and drops its blob reference, in one transaction.
    fn delete_workspace_document(
        &mut self,
        document_id: Uuid,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Counts the originals in a workspace that `filter` keeps, by stage. A
    /// stage no document is at is left out.
    fn count_workspace_documents_by_stage(
        &mut self,
        workspace_id: Uuid,
        filter: DocumentFilter,
    ) -> impl Future<Output = Result<Vec<(DocumentStage, i64)>>> + Send;

    /// Lists all documents in a workspace with cursor pagination and optional
    /// filtering, each with its state and latest detection, and paired with the
    /// handle and avatar of
    /// the account that created it.
    fn cursor_list_workspace_documents(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: DocumentFilter,
    ) -> impl Future<Output = Result<CursorPage<WithAccountRef<ListedDocument>>>> + Send;

    /// Soft-deletes the live documents among `document_ids` that belong to
    /// `workspace_id`, dropping each one's blob reference, and returns the rows it
    /// actually transitioned.
    ///
    /// Resolution and deletion are one atomic step: the `UPDATE ... RETURNING`
    /// guarded on `deleted_at IS NULL` transitions and returns only rows it
    /// changed, so a row concurrently deleted by another request is absent from
    /// the result and never double-reported. Ids that are unknown, already
    /// deleted, or in another workspace are simply absent rather than an error.
    /// Also drops each returned document's import-origin row so re-import is never
    /// blocked (see [`delete_workspace_document`]).
    ///
    /// [`delete_workspace_document`]: WorkspaceDocumentRepository::delete_workspace_document
    fn delete_documents_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<WorkspaceDocument>>> + Send;
}

impl WorkspaceDocumentRepository for PgConnection {
    async fn create_workspace_document(
        &mut self,
        mut new_document: NewWorkspaceDocument,
        new_blob: NewBlob,
    ) -> Result<WorkspaceDocument> {
        use diesel_async::AsyncConnection;
        use schema::workspace_documents;

        self.transaction(async |conn| {
            let blob = conn.find_or_create_blob(new_blob).await?;
            new_document.blob_id = blob.id;

            let document = diesel::insert_into(workspace_documents::table)
                .values(&new_document)
                .returning(WorkspaceDocument::as_returning())
                .get_result(conn)
                .await?;

            Ok::<_, Error>(document)
        })
        .await
    }

    async fn record_imported_document(
        &mut self,
        mut new_document: NewWorkspaceDocument,
        new_blob: NewBlob,
        connection_id: Uuid,
        source_key: String,
    ) -> Result<WorkspaceDocument> {
        use diesel_async::AsyncConnection;
        use schema::{workspace_document_imports, workspace_documents};

        self.transaction(async |conn| {
            let blob = conn.find_or_create_blob(new_blob).await?;
            new_document.blob_id = blob.id;

            let document = diesel::insert_into(workspace_documents::table)
                .values(&new_document)
                .returning(WorkspaceDocument::as_returning())
                .get_result(conn)
                .await?;

            diesel::insert_into(workspace_document_imports::table)
                .values(NewWorkspaceDocumentImport {
                    document_id: document.id,
                    connection_id,
                    source_key,
                })
                .execute(conn)
                .await?;

            Ok::<_, Error>(document)
        })
        .await
    }

    async fn find_document_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> Result<Option<WorkspaceDocument>> {
        use schema::workspace_documents::{self, dsl};

        Ok(workspace_documents::table
            .filter(dsl::id.eq(document_id))
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::deleted_at.is_null())
            .select(WorkspaceDocument::as_select())
            .first(self)
            .await
            .optional()?)
    }

    async fn lock_document_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> Result<Option<WorkspaceDocument>> {
        use schema::workspace_documents::{self, dsl};

        Ok(workspace_documents::table
            .filter(dsl::id.eq(document_id))
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::deleted_at.is_null())
            .select(WorkspaceDocument::as_select())
            .for_update()
            .first(self)
            .await
            .optional()?)
    }

    async fn find_document_in_workspace_with_creator(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> Result<Option<WithAccountRef<DocumentWithBlob>>> {
        use schema::workspace_documents::dsl;
        use schema::{accounts, workspace_blobs, workspace_documents};

        let row = workspace_documents::table
            .inner_join(accounts::table)
            .inner_join(workspace_blobs::table)
            .filter(dsl::id.eq(document_id))
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::deleted_at.is_null())
            .select((
                WorkspaceDocument::as_select(),
                Blob::as_select(),
                AccountRefRow::as_select(),
            ))
            .first::<(WorkspaceDocument, Blob, AccountRefRow)>(self)
            .await
            .optional()?;

        Ok(row.map(|row| WithAccountRef {
            item: DocumentWithBlob {
                document: row.0,
                blob: row.1,
            },
            account: row.2,
        }))
    }

    async fn imported_keys_for_connection(&mut self, connection_id: Uuid) -> Result<Vec<String>> {
        use schema::{workspace_document_imports, workspace_documents};

        Ok(workspace_document_imports::table
            .inner_join(workspace_documents::table)
            .filter(workspace_document_imports::connection_id.eq(connection_id))
            .filter(workspace_documents::deleted_at.is_null())
            .select(workspace_document_imports::source_key)
            .load::<String>(self)
            .await?)
    }

    async fn record_exported_document(
        &mut self,
        document_id: Uuid,
        connection_id: Uuid,
        remote_key: String,
    ) -> Result<()> {
        use schema::workspace_document_exports;

        diesel::insert_into(workspace_document_exports::table)
            .values(NewWorkspaceDocumentExport {
                document_id,
                connection_id,
                remote_key,
            })
            .on_conflict((
                workspace_document_exports::document_id,
                workspace_document_exports::connection_id,
            ))
            .do_update()
            .set((
                workspace_document_exports::remote_key.eq(diesel::upsert::excluded(
                    workspace_document_exports::remote_key,
                )),
                workspace_document_exports::exported_at.eq(diesel::dsl::now),
            ))
            .execute(self)
            .await?;

        Ok(())
    }

    async fn redacted_documents_not_exported(
        &mut self,
        workspace_id: Uuid,
        connection_id: Uuid,
    ) -> Result<Vec<DocumentWithBlob>> {
        use schema::workspace_documents::dsl;
        use schema::{workspace_blobs, workspace_document_exports, workspace_documents};

        let exported = workspace_document_exports::table
            .filter(workspace_document_exports::connection_id.eq(connection_id))
            .select(workspace_document_exports::document_id);

        let rows = workspace_documents::table
            .inner_join(workspace_blobs::table)
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::kind.eq(DocumentKind::Redacted))
            .filter(dsl::deleted_at.is_null())
            .filter(dsl::id.ne_all(exported))
            .select((WorkspaceDocument::as_select(), Blob::as_select()))
            .load::<(WorkspaceDocument, Blob)>(self)
            .await?;

        Ok(rows
            .into_iter()
            .map(|(document, blob)| DocumentWithBlob { document, blob })
            .collect())
    }

    async fn find_documents_with_blobs(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> Result<Vec<DocumentWithBlob>> {
        use schema::workspace_documents::dsl;
        use schema::{workspace_blobs, workspace_documents};

        if document_ids.is_empty() {
            return Ok(Vec::new());
        }

        let rows = workspace_documents::table
            .inner_join(workspace_blobs::table)
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::id.eq_any(document_ids))
            .filter(dsl::deleted_at.is_null())
            .select((WorkspaceDocument::as_select(), Blob::as_select()))
            .load::<(WorkspaceDocument, Blob)>(self)
            .await?;

        Ok(rows
            .into_iter()
            .map(|(document, blob)| DocumentWithBlob { document, blob })
            .collect())
    }

    async fn imported_documents_for_connection(
        &mut self,
        connection_id: Uuid,
    ) -> Result<Vec<ImportedDocumentRef>> {
        use schema::{workspace_blobs, workspace_document_imports, workspace_documents};

        Ok(workspace_document_imports::table
            .inner_join(workspace_documents::table.inner_join(workspace_blobs::table))
            .filter(workspace_document_imports::connection_id.eq(connection_id))
            .filter(workspace_documents::deleted_at.is_null())
            .select((
                workspace_document_imports::source_key,
                workspace_documents::id,
                workspace_blobs::storage_path,
            ))
            .load::<ImportedDocumentRef>(self)
            .await?)
    }

    async fn update_workspace_document(
        &mut self,
        document_id: Uuid,
        updates: UpdateWorkspaceDocument,
    ) -> Result<WorkspaceDocument> {
        use schema::workspace_documents::{self, dsl};

        // Scope to a live row: a concurrently deleted document yields `NotFound`
        // instead of reviving the dead row.
        Ok(diesel::update(workspace_documents::table)
            .filter(dsl::id.eq(document_id))
            .filter(dsl::deleted_at.is_null())
            .set(&updates)
            .returning(WorkspaceDocument::as_returning())
            .get_result(self)
            .await?)
    }

    async fn delete_workspace_document(&mut self, document_id: Uuid) -> Result<()> {
        use diesel_async::AsyncConnection;
        use schema::{workspace_document_imports, workspace_documents};

        // Soft-delete the document, drop its blob reference, and drop its
        // import-origin row (if any) atomically. The origin's `(connection_id,
        // source_key)` uniqueness would otherwise block ever re-importing that
        // source object, since the soft delete keeps the document row and its
        // `ON DELETE CASCADE` never fires.
        //
        // Guarded on `deleted_at IS NULL` so it is idempotent: the reaper's
        // reconcile sweep re-invokes this for an already-deleted row, and must not
        // move `deleted_at` forward or drop the blob reference twice.
        self.transaction(async |conn| {
            let deleted: Vec<Option<Uuid>> = diesel::update(
                workspace_documents::table
                    .filter(workspace_documents::id.eq(document_id))
                    .filter(workspace_documents::deleted_at.is_null()),
            )
            .set(workspace_documents::deleted_at.eq(diesel::dsl::now))
            .returning(workspace_documents::blob_id)
            .get_results(conn)
            .await?;

            // Only drop the blob reference if this call is the one that
            // transitioned the row (a second, concurrent delete returns nothing),
            // and only when the row still holds a blob (its bytes may already have
            // been reclaimed, nulling the pointer).
            for blob_id in deleted.into_iter().flatten() {
                conn.decrement_ref(blob_id).await?;
            }

            diesel::delete(
                workspace_document_imports::table
                    .filter(workspace_document_imports::document_id.eq(document_id)),
            )
            .execute(conn)
            .await?;

            Ok::<_, Error>(())
        })
        .await
    }

    async fn cursor_list_workspace_documents(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: DocumentFilter,
    ) -> Result<CursorPage<WithAccountRef<ListedDocument>>> {
        use schema::workspace_documents::dsl;
        use schema::{workspace_detections, workspace_document_states as states};

        let scoped = || listed(workspace_id, &filter);
        let total = total!(pagination, self, scoped().count());

        let after = pagination.after_pair();
        let rows: Vec<ListedRow> = keyset!(
            scoped(),
            dsl::created_at,
            dsl::id,
            pagination.direction,
            after
        )
        .select((
            WorkspaceDocument::as_select(),
            Blob::as_select(),
            AccountRefRow::as_select(),
            // A left-joined row loads by position, so each model's fields
            // follow its table's column order.
            states::all_columns.nullable(),
            workspace_detections::all_columns.nullable(),
        ))
        .limit(pagination.fetch_limit())
        .load(self)
        .await?;

        let items = rows
            .into_iter()
            .map(
                |(document, blob, account, state, latest_detection)| WithAccountRef {
                    item: ListedDocument {
                        document,
                        blob,
                        state,
                        latest_detection,
                    },
                    account,
                },
            )
            .collect();

        Ok(CursorPage::new(items, total, pagination.limit, |wc| {
            TimeCursor::new(wc.item.document.created_at, wc.item.document.id)
        }))
    }

    async fn count_workspace_documents_by_stage(
        &mut self,
        workspace_id: Uuid,
        filter: DocumentFilter,
    ) -> Result<Vec<(DocumentStage, i64)>> {
        use diesel::dsl::count_star;
        use schema::workspace_document_states as states;
        use schema::workspace_documents::dsl;

        // Only originals have a state, so the states of the listed documents
        // are the originals the filter keeps.
        let listed_ids = listed(workspace_id, &filter).select(dsl::id);
        Ok(states::table
            .filter(states::document_id.eq_any(listed_ids))
            .group_by(states::stage)
            .select((states::stage, count_star()))
            .load(self)
            .await?)
    }

    async fn delete_documents_in_workspace(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> Result<Vec<WorkspaceDocument>> {
        use schema::{workspace_document_imports, workspace_documents};

        // Transition and return only the live rows in this workspace, in one
        // atomic statement. The `deleted_at IS NULL` guard means a row a concurrent
        // request already deleted is not returned here, so it is never
        // double-counted, double-emitted, or double-dereferenced. This runs on the
        // caller's connection (not its own transaction) so the caller can commit
        // the deletion together with the events it emits for the returned rows.
        let deleted: Vec<WorkspaceDocument> = diesel::update(
            workspace_documents::table
                .filter(workspace_documents::id.eq_any(document_ids))
                .filter(workspace_documents::workspace_id.eq(workspace_id))
                .filter(workspace_documents::deleted_at.is_null()),
        )
        .set(workspace_documents::deleted_at.eq(diesel::dsl::now))
        .returning(WorkspaceDocument::as_returning())
        .get_results(self)
        .await?;

        // Drop each deleted document's blob reference so a blob with no more live
        // references becomes reclaimable once its retention passes. A document whose
        // bytes were already reclaimed has a null pointer and no reference to drop.
        let blob_ids: Vec<Uuid> = deleted
            .iter()
            .filter_map(|document| document.blob_id)
            .collect();
        for blob_id in blob_ids {
            self.decrement_ref(blob_id).await?;
        }

        // Drop the import-origin rows of exactly the documents just deleted, so
        // re-import is never blocked (see `delete_workspace_document`).
        let deleted_ids: Vec<Uuid> = deleted.iter().map(|document| document.id).collect();
        diesel::delete(
            workspace_document_imports::table
                .filter(workspace_document_imports::document_id.eq_any(&deleted_ids)),
        )
        .execute(self)
        .await?;

        Ok(deleted)
    }
}

/// What a document list reads from: each document with its creator and blob,
/// and its state and latest detection when it has them.
type ListedSource = LeftJoinOn<
    LeftJoin<
        InnerJoin<InnerJoin<workspace_documents::table, accounts::table>, workspace_blobs::table>,
        workspace_document_states::table,
    >,
    workspace_detections::table,
    Eq<workspace_document_states::latest_detection_id, Nullable<workspace_detections::id>>,
>;

/// The live documents of `workspace_id` that `filter` keeps, joined to their
/// creators, blobs, states and latest detections. The list, its total and the
/// stage counts all read through it, so they agree.
fn listed(workspace_id: Uuid, filter: &DocumentFilter) -> IntoBoxed<'_, ListedSource, Pg> {
    use schema::workspace_document_states as states;
    use schema::workspace_documents::dsl;

    // Content identity (extension, hash) lives on the blob, so each document
    // joins its blob.
    let mut query = workspace_documents::table
        .inner_join(accounts::table)
        .inner_join(workspace_blobs::table)
        .left_join(states::table)
        .left_join(
            workspace_detections::table
                .on(states::latest_detection_id.eq(workspace_detections::id.nullable())),
        )
        .filter(dsl::workspace_id.eq(workspace_id))
        .filter(dsl::deleted_at.is_null())
        .into_boxed();

    if let Some(kinds) = &filter.kinds {
        query = query.filter(dsl::kind.eq_any(kinds));
    }

    // A redacted document has no stage, so a stage constraint never matches
    // one.
    if let Some(stages) = &filter.stages {
        query = query.filter(states::stage.nullable().eq_any(stages));
    }

    // Hybrid name search: ILIKE substring (works for short queries) OR trigram
    // similarity (typo tolerance); both served by the trgm index.
    if let Some(term) = &filter.search {
        query = query.filter(
            dsl::display_name
                .ilike(ilike_contains(term))
                .or(dsl::display_name.trgm_similar_to(term))
                .or(dsl::original_filename.ilike(ilike_contains(term))),
        );
    }

    // A present-but-empty extension set matches nothing (an active facet with
    // no members), so it applies whenever `Some`.
    if let Some(extensions) = &filter.extensions {
        query = query.filter(dsl::file_extension.eq_any(extensions));
    }

    // The exact content hash (dedup lookup).
    if let Some(hash) = &filter.hash {
        query = query.filter(workspace_blobs::content_hash.eq(hash));
    }

    query
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{WorkspaceBlobRepository, WorkspaceDocumentRepository};
    use crate::test_util::TestDatabase;
    use crate::types::DocumentStage;

    /// The stage of the only document a stage filter of `stages` lists, if one.
    async fn listed_stage(
        conn: &mut PgConnection,
        workspace_id: Uuid,
        stages: Option<Vec<DocumentStage>>,
    ) -> anyhow::Result<Option<Option<DocumentStage>>> {
        let page = conn
            .cursor_list_workspace_documents(
                workspace_id,
                CursorPagination::new(10),
                DocumentFilter {
                    kinds: Some(vec![DocumentKind::Original]),
                    stages,
                    ..Default::default()
                },
            )
            .await?;
        assert!(page.items.len() <= 1);
        Ok(page
            .items
            .first()
            .map(|row| row.item.state.as_ref().map(|state| state.stage)))
    }

    #[tokio::test]
    async fn a_document_s_stage_follows_its_detections_reviews_and_redactions() -> anyhow::Result<()>
    {
        use crate::model::{NewWorkspaceDetection, NewWorkspaceRedaction, NewWorkspaceReview};
        use crate::query::{
            WorkspaceDetectionRepository, WorkspaceRedactionRepository, WorkspaceReviewRepository,
        };
        use crate::schema::workspace_detections::{self, dsl};
        use crate::types::DetectionStatus;

        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let workspace = seeded.workspace_id;
        let mut conn = db.client.get_connection().await?;
        let stage = async |conn: &mut PgConnection| -> anyhow::Result<Option<DocumentStage>> {
            Ok(listed_stage(conn, workspace, None)
                .await?
                .expect("the document is listed"))
        };
        let settle = async |conn: &mut PgConnection, id: Uuid, status| -> anyhow::Result<()> {
            diesel::update(workspace_detections::table.filter(dsl::id.eq(id)))
                .set(dsl::status.eq(status))
                .execute(conn)
                .await?;
            Ok(())
        };
        let detect = async |conn: &mut PgConnection| -> anyhow::Result<Uuid> {
            Ok(conn
                .create_workspace_detection(NewWorkspaceDetection::test(
                    workspace,
                    seeded.account_id,
                    seeded.document_id,
                ))
                .await?
                .id)
        };

        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Uploaded));
        let first = detect(&mut conn).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Detecting));
        settle(&mut conn, first, DetectionStatus::Failed).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Failed));
        settle(&mut conn, first, DetectionStatus::Complete).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Detected));

        let redaction = conn
            .create_redaction(NewWorkspaceRedaction::test(first, seeded.account_id))
            .await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Redacted));

        let review = conn
            .create_review(NewWorkspaceReview::test(
                workspace,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        assert_eq!(
            stage(&mut conn).await?,
            Some(DocumentStage::Redacted),
            "a draft awaits no decision"
        );
        conn.submit_review(review.id, seeded.account_id).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::InReview));
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.approve_review(review.id, seeded.account_id, 1, redaction.id)
            .await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Approved));
        assert_eq!(
            listed_stage(&mut conn, workspace, Some(vec![DocumentStage::Approved])).await?,
            Some(Some(DocumentStage::Approved))
        );
        assert_eq!(
            listed_stage(&mut conn, workspace, Some(vec![DocumentStage::Detected])).await?,
            None
        );

        // A newer detection starts the workflow over: the approval was of the
        // one before it.
        let second = detect(&mut conn).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Detecting));
        settle(&mut conn, second, DetectionStatus::Complete).await?;
        assert_eq!(stage(&mut conn).await?, Some(DocumentStage::Detected));
        Ok(())
    }

    #[tokio::test]
    async fn a_document_s_stage_is_its_own() -> anyhow::Result<()> {
        use crate::model::{NewWorkspaceDetection, NewWorkspaceReview};
        use crate::query::{WorkspaceDetectionRepository, WorkspaceReviewRepository};
        use crate::schema::{workspace_detections, workspace_redactions};
        use crate::types::DetectionStatus;

        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let workspace = seeded.workspace_id;
        let mut conn = db.client.get_connection().await?;
        diesel::update(workspace_detections::table)
            .set(workspace_detections::status.eq(DetectionStatus::Complete))
            .execute(&mut conn)
            .await?;

        // Another original in the same workspace, detected, with no review.
        let other = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(workspace, seeded.account_id, Uuid::nil()),
                NewBlob::test(workspace),
            )
            .await?;
        let detection = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                workspace,
                seeded.account_id,
                other.id,
            ))
            .await?;
        diesel::update(
            workspace_detections::table.filter(workspace_detections::id.eq(detection.id)),
        )
        .set(workspace_detections::status.eq(DetectionStatus::Complete))
        .execute(&mut conn)
        .await?;

        // The first document's review is approved; the other's stage does not
        // follow it.
        let review = conn
            .create_review(NewWorkspaceReview::test(
                workspace,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        let stages =
            async |conn: &mut PgConnection| -> anyhow::Result<Vec<(Uuid, Option<DocumentStage>)>> {
                let mut page = conn
                    .cursor_list_workspace_documents(
                        workspace,
                        CursorPagination::new(10),
                        DocumentFilter::default(),
                    )
                    .await?
                    .items
                    .into_iter()
                    .map(|row| {
                        (
                            row.item.document.id,
                            row.item.state.as_ref().map(|state| state.stage),
                        )
                    })
                    .collect::<Vec<_>>();
                page.sort_by_key(|(id, _)| *id == other.id);
                Ok(page)
            };
        assert_eq!(
            stages(&mut conn).await?,
            [
                (seeded.document_id, Some(DocumentStage::InReview)),
                (other.id, Some(DocumentStage::Detected)),
            ]
        );
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.approve_review(review.id, seeded.account_id, 1, fixture.redaction_id)
            .await?;
        assert_eq!(
            stages(&mut conn).await?,
            [
                (seeded.document_id, Some(DocumentStage::Approved)),
                (other.id, Some(DocumentStage::Detected)),
            ]
        );

        // A deleted redaction approves nothing, and leaves nothing redacted.
        diesel::update(
            workspace_redactions::table.filter(workspace_redactions::id.eq(fixture.redaction_id)),
        )
        .set(workspace_redactions::deleted_at.eq(diesel::dsl::now))
        .execute(&mut conn)
        .await?;
        assert_eq!(
            stages(&mut conn).await?[0],
            (seeded.document_id, Some(DocumentStage::Detected))
        );
        Ok(())
    }

    #[tokio::test]
    async fn deleting_an_account_refreshes_the_documents_it_touched() -> anyhow::Result<()> {
        use crate::model::{NewAccount, NewWorkspaceDetection};
        use crate::query::{AccountRepository, WorkspaceDetectionRepository};
        use crate::schema::accounts;

        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;
        let other = conn.create_account(NewAccount::test()).await?.id;
        conn.create_workspace_detection(NewWorkspaceDetection::test(
            seeded.workspace_id,
            other,
            seeded.document_id,
        ))
        .await?;
        assert_eq!(
            listed_stage(&mut conn, seeded.workspace_id, None).await?,
            Some(Some(DocumentStage::Detecting))
        );

        // The account's detection goes with it, by cascade.
        diesel::delete(accounts::table.filter(accounts::id.eq(other)))
            .execute(&mut conn)
            .await?;
        assert_eq!(
            listed_stage(&mut conn, seeded.workspace_id, None).await?,
            Some(Some(DocumentStage::Uploaded))
        );
        Ok(())
    }

    #[tokio::test]
    async fn stage_counts_cover_every_original_the_filter_keeps() -> anyhow::Result<()> {
        use crate::model::NewWorkspaceDetection;
        use crate::query::WorkspaceDetectionRepository;

        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let workspace = seeded.workspace_id;
        let mut conn = db.client.get_connection().await?;
        let mut upload = async |name: &str| -> anyhow::Result<WorkspaceDocument> {
            let mut document =
                NewWorkspaceDocument::test(workspace, seeded.account_id, Uuid::nil());
            document.display_name = Some(name.to_owned());
            Ok(conn
                .create_workspace_document(document, NewBlob::test(workspace))
                .await?)
        };

        // Two uploaded originals, one detecting, and a redacted output, which
        // has no stage.
        upload("alpha").await?;
        upload("beta").await?;
        let detecting = upload("gamma").await?;
        let mut output = NewWorkspaceDocument::test(workspace, seeded.account_id, Uuid::nil());
        output.kind = Some(DocumentKind::Redacted);
        conn.create_workspace_document(output, NewBlob::test(workspace))
            .await?;
        conn.create_workspace_detection(NewWorkspaceDetection::test(
            workspace,
            seeded.account_id,
            detecting.id,
        ))
        .await?;

        let mut counts = conn
            .count_workspace_documents_by_stage(workspace, DocumentFilter::default())
            .await?;
        counts.sort_by_key(|&(_, count)| -count);
        assert_eq!(
            counts,
            [(DocumentStage::Uploaded, 2), (DocumentStage::Detecting, 1)]
        );

        // The filter narrows them as it narrows the list.
        let counts = conn
            .count_workspace_documents_by_stage(
                workspace,
                DocumentFilter {
                    search: Some("alpha".to_owned()),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(counts, [(DocumentStage::Uploaded, 1)]);
        Ok(())
    }

    #[tokio::test]
    async fn a_redacted_document_has_no_stage() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let workspace = seeded.workspace_id;
        let mut conn = db.client.get_connection().await?;
        let mut output = NewWorkspaceDocument::test(workspace, seeded.account_id, Uuid::nil());
        output.kind = Some(DocumentKind::Redacted);
        conn.create_workspace_document(output, NewBlob::test(workspace))
            .await?;
        let redacted = conn
            .cursor_list_workspace_documents(
                workspace,
                CursorPagination::new(10),
                DocumentFilter {
                    kinds: Some(vec![DocumentKind::Redacted]),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(redacted.items[0].item.state, None);

        // So a stage filter never lists one.
        let staged = conn
            .cursor_list_workspace_documents(
                workspace,
                CursorPagination::new(10),
                DocumentFilter {
                    stages: Some(vec![DocumentStage::Uploaded]),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(staged.items.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn cursor_list_combines_kind_and_original_filename_search() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let mut conn = db.client.get_connection().await?;
        for kind in [
            DocumentKind::Original,
            DocumentKind::Original,
            DocumentKind::Redacted,
        ] {
            let mut document =
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil());
            document.kind = Some(kind);
            document.display_name = Some("Renamed document".into());
            document.original_filename = Some("Contract_50%.pdf".into());
            document.file_extension = Some("pdf".into());
            conn.create_workspace_document(document, NewBlob::test(seeded.workspace_id))
                .await?;
        }
        let filter = DocumentFilter {
            kinds: Some(vec![DocumentKind::Original]),
            search: Some("cOnTrAcT_50%".into()),
            extensions: Some(vec!["pdf".into()]),
            ..Default::default()
        };
        let first = conn
            .cursor_list_workspace_documents(
                seeded.workspace_id,
                CursorPagination::new(1).with_count(),
                filter.clone(),
            )
            .await?;
        assert_eq!(first.total, Some(2));
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].item.document.kind, DocumentKind::Original);
        let second = conn
            .cursor_list_workspace_documents(
                seeded.workspace_id,
                CursorPagination::from_cursor_string(1, first.next_cursor.as_deref()).with_count(),
                filter,
            )
            .await?;
        assert_eq!(second.total, Some(2));
        assert_eq!(second.items.len(), 1);
        assert_ne!(
            first.items[0].item.document.id,
            second.items[0].item.document.id
        );
        assert!(second.next_cursor.is_none());
        let redacted = conn
            .cursor_list_workspace_documents(
                seeded.workspace_id,
                CursorPagination::new(10),
                DocumentFilter {
                    kinds: Some(vec![DocumentKind::Redacted]),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(redacted.items.len(), 1);
        let both = conn
            .cursor_list_workspace_documents(
                seeded.workspace_id,
                CursorPagination::new(10),
                DocumentFilter::default(),
            )
            .await?;
        assert_eq!(both.items.len(), 3);
        let missing = conn
            .cursor_list_workspace_documents(
                seeded.workspace_id,
                CursorPagination::new(10),
                DocumentFilter {
                    search: Some("%no-match".into()),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(missing.items.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn create_find_update_and_soft_delete_drops_the_blob_reference() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let mut conn = db.client.get_connection().await?;

        // Create a document backed by a fresh blob; the blob is referenced once.
        let document = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                NewBlob::test(seeded.workspace_id),
            )
            .await?;
        let blob = conn
            .find_blob_by_id(document.blob_id.expect("document has a blob"))
            .await?
            .expect("blob present");
        assert_eq!(blob.ref_count, 1);

        // Found by id within its workspace.
        assert!(
            conn.find_document_in_workspace(seeded.workspace_id, document.id)
                .await?
                .is_some()
        );

        // Update the display name.
        let updated = conn
            .update_workspace_document(
                document.id,
                UpdateWorkspaceDocument {
                    display_name: Some("renamed.txt".to_owned()),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(updated.display_name, "renamed.txt");

        // Soft-delete drops the document from lookups and drops the blob reference.
        conn.delete_workspace_document(document.id).await?;
        assert!(
            conn.find_document_in_workspace(seeded.workspace_id, document.id)
                .await?
                .is_none()
        );
        let after = conn
            .find_blob_by_id(document.blob_id.expect("document has a blob"))
            .await?
            .expect("blob still present");
        assert_eq!(after.ref_count, 0, "soft-delete drops the blob reference");

        // Idempotent: a repeat delete does not drop the reference again.
        conn.delete_workspace_document(document.id).await?;
        let floored = conn
            .find_blob_by_id(document.blob_id.expect("document has a blob"))
            .await?
            .expect("blob present");
        assert_eq!(floored.ref_count, 0);
        Ok(())
    }

    #[tokio::test]
    async fn two_documents_sharing_content_share_one_blob() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let mut conn = db.client.get_connection().await?;

        // Two documents created from byte-identical blobs share one blob row, whose
        // reference count reaches two.
        let blob = NewBlob::test(seeded.workspace_id);
        let first = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                blob.clone(),
            )
            .await?;
        let second = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                blob,
            )
            .await?;
        assert_eq!(
            first.blob_id, second.blob_id,
            "identical content shares one blob"
        );
        assert_eq!(
            conn.find_blob_by_id(first.blob_id.expect("document has a blob"))
                .await?
                .expect("blob present")
                .ref_count,
            2
        );

        // Deleting one document leaves the shared blob live for the other.
        conn.delete_workspace_document(first.id).await?;
        assert_eq!(
            conn.find_blob_by_id(first.blob_id.expect("document has a blob"))
                .await?
                .expect("blob present")
                .ref_count,
            1,
            "the shared blob stays live while another document references it"
        );
        Ok(())
    }

    #[tokio::test]
    async fn bulk_delete_transitions_live_rows_and_reports_the_rest_skipped() -> anyhow::Result<()>
    {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let mut conn = db.client.get_connection().await?;

        let one = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                NewBlob::test(seeded.workspace_id),
            )
            .await?;
        let two = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                NewBlob::test(seeded.workspace_id),
            )
            .await?;

        // One live id, one unknown id: only the live one is transitioned.
        let unknown = Uuid::now_v7();
        let deleted = conn
            .delete_documents_in_workspace(seeded.workspace_id, &[one.id, unknown])
            .await?;
        let deleted_ids: Vec<Uuid> = deleted.iter().map(|d| d.id).collect();
        assert_eq!(deleted_ids, vec![one.id]);

        // The deleted document's blob reference was dropped; the untouched one's
        // stays.
        assert_eq!(
            conn.find_blob_by_id(one.blob_id.expect("document has a blob"))
                .await?
                .expect("blob present")
                .ref_count,
            0
        );
        assert_eq!(
            conn.find_blob_by_id(two.blob_id.expect("document has a blob"))
                .await?
                .expect("blob present")
                .ref_count,
            1
        );
        Ok(())
    }
}
