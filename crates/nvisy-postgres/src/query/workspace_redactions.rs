//! Workspace redactions repository for managing redaction instances.

use std::future::Future;

use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use uuid::Uuid;

use crate::model::{NewWorkspaceRedaction, WorkspaceRedaction};
use crate::schema::accounts;
use crate::types::{
    AccountRefRow, CursorPage, CursorPagination, RedactionFilter, TimeCursor, WithAccountRef,
    keyset, total,
};
use crate::{AsyncConnection, Error, PgConnection, Result, schema};

/// The constraint that keeps certificate numbers unique.
const CERTIFICATE_NUMBER_UNIQUE: &str = "workspace_redactions_certificate_number_unique";

/// How many certificate numbers a redaction draws before a collision fails it.
const CERTIFICATE_NUMBER_ATTEMPTS: u32 = 3;

/// Redacted output metadata for one detection, used by the artifacts endpoint.
#[derive(Debug, Clone)]
pub struct DetectionRedactedOutput {
    /// Detection run that owns this output.
    pub detection_id: Uuid,
    /// Redaction pass that produced the output.
    pub redaction_id: Uuid,
    /// Output document id.
    pub document_id: Uuid,
    /// Display name of the output document.
    pub display_name: String,
    /// File extension without the dot.
    pub extension: String,
    /// Plaintext size in bytes.
    pub size: i64,
}

/// Repository for workspace redaction database operations.
///
/// A redaction is one redact pass over a detection's analysis; a detection can
/// have many. Each redaction owns the applied report of what it redacted and the redacted
/// document it produced.
pub trait WorkspaceRedactionRepository {
    /// Lists live outputs for a page of detections, newest first within each run.
    fn detection_outputs_batch(
        &mut self,
        workspace_id: Uuid,
        detection_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<DetectionRedactedOutput>>> + Send;

    /// Creates a new workspace redaction record.
    fn create_redaction(
        &mut self,
        new_redaction: NewWorkspaceRedaction,
    ) -> impl Future<Output = Result<WorkspaceRedaction>> + Send;

    /// Finds a redaction by its id, scoped to a workspace.
    ///
    /// A [`RedactionId`] is globally unique, so a redaction is addressable by id
    /// alone; this resolves it only within the given workspace by joining through
    /// its detection's own workspace.
    ///
    /// [`RedactionId`]: crate::types::RedactionId
    fn find_redaction_in_workspace(
        &mut self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceRedaction>>> + Send;

    /// The redacted documents among `document_ids` in a workspace whose live
    /// redaction is its input document's approved redaction: the output of the
    /// document's latest approved review.
    fn list_approved_outputs(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<Uuid>>> + Send;

    /// Finds the live redaction in a workspace that wrote the document
    /// `output_document_id`, even when its detection has since been deleted:
    /// the file it wrote is still its.
    fn find_redaction_by_output(
        &mut self,
        workspace_id: Uuid,
        output_document_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceRedaction>>> + Send;

    /// Finds the live redaction whose certificate has `certificate_number`, with
    /// the workspace it belongs to, across every workspace: a certificate's
    /// reader holds only its number.
    fn find_redaction_by_certificate_number(
        &mut self,
        certificate_number: i32,
    ) -> impl Future<Output = Result<Option<(WorkspaceRedaction, Uuid)>>> + Send;

    /// Lists a detection's redactions with cursor pagination, newest first.
    fn cursor_list_detection_redactions(
        &mut self,
        detection_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
    ) -> impl Future<Output = Result<CursorPage<WithAccountRef<WorkspaceRedaction>>>> + Send;

    /// Lists a workspace's redactions with cursor pagination, newest first,
    /// narrowed by an optional detection and document.
    ///
    /// Redactions carry no workspace column; the scope (and the `document_id`
    /// filter) is applied through the redaction's detection within its workspace.
    fn cursor_list_workspace_redactions(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &RedactionFilter,
    ) -> impl Future<Output = Result<CursorPage<WithAccountRef<WorkspaceRedaction>>>> + Send;
}

impl WorkspaceRedactionRepository for PgConnection {
    async fn detection_outputs_batch(
        &mut self,
        workspace_id: Uuid,
        detection_ids: &[Uuid],
    ) -> Result<Vec<DetectionRedactedOutput>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_documents::dsl as documents;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{
            workspace_blobs, workspace_detections, workspace_documents, workspace_redactions,
        };

        if detection_ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = workspace_redactions::table
            .inner_join(workspace_detections::table)
            .inner_join(
                workspace_documents::table
                    .on(redactions::output_document_id.eq(documents::id.nullable())),
            )
            .inner_join(
                workspace_blobs::table.on(documents::blob_id.eq(workspace_blobs::id.nullable())),
            )
            .filter(detections::workspace_id.eq(workspace_id))
            .filter(detections::deleted_at.is_null())
            .filter(redactions::deleted_at.is_null())
            .filter(documents::deleted_at.is_null())
            .filter(documents::workspace_id.eq(workspace_id))
            .filter(workspace_blobs::workspace_id.eq(workspace_id))
            .filter(workspace_blobs::purged_at.is_null())
            .order((redactions::created_at.desc(), redactions::id.desc()))
            .filter(redactions::detection_id.eq_any(detection_ids))
            .select((
                redactions::detection_id,
                redactions::id,
                documents::id,
                documents::display_name,
                documents::file_extension,
                workspace_blobs::file_size_bytes,
            ))
            .load::<(Uuid, Uuid, Uuid, String, String, i64)>(self)
            .await?;
        Ok(rows
            .into_iter()
            .map(
                |(detection_id, redaction_id, document_id, display_name, extension, size)| {
                    DetectionRedactedOutput {
                        detection_id,
                        redaction_id,
                        document_id,
                        display_name,
                        extension,
                        size,
                    }
                },
            )
            .collect())
    }

    async fn create_redaction(
        &mut self,
        new_redaction: NewWorkspaceRedaction,
    ) -> Result<WorkspaceRedaction> {
        use schema::workspace_redactions;

        // The certificate number is drawn at random and checked unlocked, so
        // two concurrent inserts can draw the same one; the loser draws again.
        // Each attempt runs under its own savepoint, so a losing insert does
        // not abort a surrounding transaction.
        let mut attempt = 1;
        loop {
            let inserted = self
                .transaction(async |conn| {
                    Ok::<_, Error>(
                        diesel::insert_into(workspace_redactions::table)
                            .values(&new_redaction)
                            .returning(WorkspaceRedaction::as_returning())
                            .get_result(conn)
                            .await?,
                    )
                })
                .await;
            match inserted {
                Err(err)
                    if attempt < CERTIFICATE_NUMBER_ATTEMPTS
                        && err.constraint() == Some(CERTIFICATE_NUMBER_UNIQUE) =>
                {
                    attempt += 1;
                }
                inserted => return inserted,
            }
        }
    }

    async fn find_redaction_in_workspace(
        &mut self,
        workspace_id: Uuid,
        redaction_id: Uuid,
    ) -> Result<Option<WorkspaceRedaction>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{workspace_detections, workspace_redactions};

        // Redactions carry no workspace column; scope through the detection's own
        // workspace so the id resolves only within its workspace.
        Ok(workspace_redactions::table
            .inner_join(workspace_detections::table)
            .filter(redactions::id.eq(redaction_id))
            .filter(redactions::deleted_at.is_null())
            .filter(detections::workspace_id.eq(workspace_id))
            .filter(detections::deleted_at.is_null())
            .select(WorkspaceRedaction::as_select())
            .first(self)
            .await
            .optional()?)
    }

    async fn list_approved_outputs(
        &mut self,
        workspace_id: Uuid,
        document_ids: &[Uuid],
    ) -> Result<Vec<Uuid>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{
            workspace_detections, workspace_document_states as states, workspace_redactions,
        };

        if document_ids.is_empty() {
            return Ok(Vec::new());
        }
        let outputs: Vec<Option<Uuid>> = workspace_redactions::table
            .inner_join(workspace_detections::table)
            .inner_join(states::table.on(states::document_id.eq(detections::input_document_id)))
            .filter(redactions::output_document_id.eq_any(document_ids))
            .filter(redactions::deleted_at.is_null())
            .filter(detections::workspace_id.eq(workspace_id))
            .filter(states::approved_redaction_id.eq(redactions::id.nullable()))
            .select(redactions::output_document_id)
            .load(self)
            .await?;
        Ok(outputs.into_iter().flatten().collect())
    }

    async fn find_redaction_by_output(
        &mut self,
        workspace_id: Uuid,
        output_document_id: Uuid,
    ) -> Result<Option<WorkspaceRedaction>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{workspace_detections, workspace_redactions};

        Ok(workspace_redactions::table
            .inner_join(workspace_detections::table)
            .filter(redactions::output_document_id.eq(output_document_id))
            .filter(redactions::deleted_at.is_null())
            .filter(detections::workspace_id.eq(workspace_id))
            .select(WorkspaceRedaction::as_select())
            .first(self)
            .await
            .optional()?)
    }

    async fn find_redaction_by_certificate_number(
        &mut self,
        certificate_number: i32,
    ) -> Result<Option<(WorkspaceRedaction, Uuid)>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{workspace_detections, workspace_redactions};

        Ok(workspace_redactions::table
            .inner_join(workspace_detections::table)
            .filter(redactions::certificate_number.eq(certificate_number))
            .filter(redactions::deleted_at.is_null())
            .filter(detections::deleted_at.is_null())
            .select((WorkspaceRedaction::as_select(), detections::workspace_id))
            .first(self)
            .await
            .optional()?)
    }

    async fn cursor_list_detection_redactions(
        &mut self,
        detection_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
    ) -> Result<CursorPage<WithAccountRef<WorkspaceRedaction>>> {
        use schema::workspace_redactions::{self, dsl};

        let scoped = || {
            workspace_redactions::table
                .filter(dsl::detection_id.eq(detection_id))
                .filter(dsl::deleted_at.is_null())
                .into_boxed()
        };
        let total = total!(pagination, self, scoped().count());
        let query = scoped().inner_join(accounts::table.on(accounts::id.eq(dsl::account_id)));

        let after = pagination.after_pair();
        let rows: Vec<(WorkspaceRedaction, AccountRefRow)> =
            keyset!(query, dsl::created_at, dsl::id, pagination.direction, after)
                .select((WorkspaceRedaction::as_select(), AccountRefRow::as_select()))
                .limit(pagination.fetch_limit())
                .load(self)
                .await?;

        let items = rows.into_iter().map(WithAccountRef::from).collect();
        Ok(CursorPage::new(items, total, pagination.limit, |row| {
            TimeCursor::new(row.item.created_at, row.item.id)
        }))
    }

    async fn cursor_list_workspace_redactions(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &RedactionFilter,
    ) -> Result<CursorPage<WithAccountRef<WorkspaceRedaction>>> {
        use schema::workspace_detections::dsl as detections;
        use schema::workspace_redactions::dsl as redactions;
        use schema::{workspace_detections, workspace_redactions};

        // One scoped builder for both the count and the page. Redactions carry no
        // workspace column, so scope (and the document filter) run through the
        // detection: `redactions ⋈ detections` on `workspace_id`, and on the
        // detection's `input_document_id` when a document is given.
        let scoped = || {
            let mut query = workspace_redactions::table
                .inner_join(workspace_detections::table)
                .filter(detections::workspace_id.eq(workspace_id))
                .filter(detections::deleted_at.is_null())
                .filter(redactions::deleted_at.is_null())
                .into_boxed();
            if let Some(detection_id) = filter.detection_id {
                query = query.filter(redactions::detection_id.eq(detection_id));
            }
            if let Some(document_id) = filter.document_id {
                query = query.filter(detections::input_document_id.eq(document_id));
            }
            query
        };
        let total = total!(pagination, self, scoped().count());
        let query =
            scoped().inner_join(accounts::table.on(accounts::id.eq(redactions::account_id)));

        let after = pagination.after_pair();
        let rows: Vec<(WorkspaceRedaction, AccountRefRow)> = keyset!(
            query,
            redactions::created_at,
            redactions::id,
            pagination.direction,
            after
        )
        .select((WorkspaceRedaction::as_select(), AccountRefRow::as_select()))
        .limit(pagination.fetch_limit())
        .load(self)
        .await?;

        let items = rows.into_iter().map(WithAccountRef::from).collect();
        Ok(CursorPage::new(items, total, pagination.limit, |row| {
            TimeCursor::new(row.item.created_at, row.item.id)
        }))
    }
}

#[cfg(test)]
mod tests {
    use jiff::{Span, Timestamp};
    use uuid::Uuid;

    use super::*;
    use crate::model::{NewWorkspaceDetection, NewWorkspaceRedaction};
    use crate::query::{WorkspaceDetectionRepository, WorkspaceRedactionRepository};
    use crate::test_util::{TestDatabase, backdate};

    #[tokio::test]
    async fn each_certificate_number_is_eight_digits_and_finds_its_redaction() -> anyhow::Result<()>
    {
        let db = TestDatabase::start().await;
        let (account_id, workspace_id, detection_id) = seed_detection(&db).await?;
        let mut conn = db.client.get_connection().await?;
        let first = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_id, account_id))
            .await?;
        let second = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_id, account_id))
            .await?;

        for redaction in [&first, &second] {
            assert!((10_000_000..=99_999_999).contains(&redaction.certificate_number));
        }
        assert_ne!(first.certificate_number, second.certificate_number);

        let (found, found_in) = conn
            .find_redaction_by_certificate_number(second.certificate_number)
            .await?
            .expect("the redaction holding the number");
        assert_eq!((found.id, found_in), (second.id, workspace_id));
        assert!(
            conn.find_redaction_by_certificate_number(1)
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn detection_outputs_exclude_other_workspaces_and_deleted_files() -> anyhow::Result<()> {
        use crate::model::{NewBlob, NewWorkspaceDocument};
        use crate::query::WorkspaceDocumentRepository;
        use crate::types::DocumentKind;

        let db = TestDatabase::start().await;
        let (account_id, workspace_id, detection_id) = seed_detection(&db).await?;
        let mut conn = db.client.get_connection().await?;
        let mut document = NewWorkspaceDocument::test(workspace_id, account_id, Uuid::nil());
        document.kind = Some(DocumentKind::Redacted);
        document.display_name = Some("redacted.txt".into());
        document.file_extension = Some("txt".into());
        let document = conn
            .create_workspace_document(document, NewBlob::test(workspace_id))
            .await?;
        let mut redaction = NewWorkspaceRedaction::test(detection_id, account_id);
        redaction.output_document_id = Some(document.id);
        let redaction = conn.create_redaction(redaction).await?;

        let outputs = conn
            .detection_outputs_batch(workspace_id, &[detection_id])
            .await?;
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].document_id, document.id);
        assert_eq!(outputs[0].redaction_id, redaction.id);
        assert_eq!(outputs[0].display_name, "redacted.txt");
        assert_eq!(outputs[0].extension, "txt");
        assert!(
            conn.detection_outputs_batch(Uuid::new_v4(), &[detection_id])
                .await?
                .is_empty()
        );
        assert!(
            conn.detection_outputs_batch(workspace_id, &[Uuid::new_v4()])
                .await?
                .is_empty()
        );

        conn.delete_workspace_document(document.id).await?;
        assert!(
            conn.detection_outputs_batch(workspace_id, &[detection_id])
                .await?
                .is_empty()
        );
        Ok(())
    }

    /// Seeds a detection and returns `(account_id, workspace_id, detection_id)` — a
    /// redaction's FK parent plus the context tests scope on.
    async fn seed_detection(db: &TestDatabase) -> anyhow::Result<(Uuid, Uuid, Uuid)> {
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;
        let detection = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                seeded.account_id,
                seeded.document_id,
            ))
            .await?;
        Ok((seeded.account_id, seeded.workspace_id, detection.id))
    }

    #[tokio::test]
    async fn create_then_find_is_scoped_to_the_detection_workspace() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let (account_id, workspace_id, detection_id) = seed_detection(&db).await?;
        let mut conn = db.client.get_connection().await?;

        let redaction = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_id, account_id))
            .await?;

        // Found within its own workspace.
        assert!(
            conn.find_redaction_in_workspace(workspace_id, redaction.id)
                .await?
                .is_some()
        );
        // Not found scoped to a different workspace.
        assert!(
            conn.find_redaction_in_workspace(Uuid::now_v7(), redaction.id)
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn cursor_list_returns_a_detections_redactions_newest_first() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let (account_id, _ws, detection_id) = seed_detection(&db).await?;
        let mut conn = db.client.get_connection().await?;

        // Backdate `first` an hour so the newest-first order is deterministic.
        let first = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_id, account_id))
            .await?;
        backdate::redaction_created_at(
            &mut conn,
            first.id,
            Timestamp::now() - Span::new().hours(1),
        )
        .await?;
        let second = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_id, account_id))
            .await?;

        let page = conn
            .cursor_list_detection_redactions(detection_id, CursorPagination::new(50))
            .await?;
        // Both belong to the detection, newest first.
        assert_eq!(
            page.items.iter().map(|r| r.item.id).collect::<Vec<_>>(),
            vec![second.id, first.id]
        );

        // A different detection has none of them.
        let empty = conn
            .cursor_list_detection_redactions(Uuid::now_v7(), CursorPagination::new(50))
            .await?;
        assert_eq!(empty.items, vec![]);
        Ok(())
    }

    #[tokio::test]
    async fn cursor_list_workspace_redactions_scopes_and_filters() -> anyhow::Result<()> {
        use crate::model::{NewBlob, NewWorkspaceDocument};
        use crate::query::WorkspaceDocumentRepository;
        use crate::types::RedactionFilter;

        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // Two detections in the same workspace over two different documents, each
        // with its own redaction. The second document is created here; the first is
        // the seeded one.
        let doc_a = seeded.document_id;
        let doc_b = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                NewBlob::test(seeded.workspace_id),
            )
            .await?
            .id;
        let detection_a = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                seeded.account_id,
                doc_a,
            ))
            .await?
            .id;
        let detection_b = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                seeded.account_id,
                doc_b,
            ))
            .await?
            .id;
        let redaction_a = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_a, seeded.account_id))
            .await?;
        let redaction_b = conn
            .create_redaction(NewWorkspaceRedaction::test(detection_b, seeded.account_id))
            .await?;

        // Unfiltered: the workspace's listing returns both.
        let all = conn
            .cursor_list_workspace_redactions(
                seeded.workspace_id,
                CursorPagination::new(50),
                &RedactionFilter::default(),
            )
            .await?;
        let mut ids = all.items.iter().map(|r| r.item.id).collect::<Vec<_>>();
        ids.sort();
        let mut want = vec![redaction_a.id, redaction_b.id];
        want.sort();
        assert_eq!(ids, want, "both redactions are listed for the workspace");

        // Filter by document: only that document's detection's redaction.
        let by_doc = conn
            .cursor_list_workspace_redactions(
                seeded.workspace_id,
                CursorPagination::new(50),
                &RedactionFilter {
                    document_id: Some(doc_a),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(
            by_doc.items.iter().map(|r| r.item.id).collect::<Vec<_>>(),
            vec![redaction_a.id],
            "the document filter scopes through the detection"
        );

        // Filter by detection: only that detection's redaction.
        let by_detection = conn
            .cursor_list_workspace_redactions(
                seeded.workspace_id,
                CursorPagination::new(50),
                &RedactionFilter {
                    detection_id: Some(detection_b),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(
            by_detection
                .items
                .iter()
                .map(|r| r.item.id)
                .collect::<Vec<_>>(),
            vec![redaction_b.id]
        );

        // A different workspace sees none of them.
        let other = conn
            .cursor_list_workspace_redactions(
                Uuid::now_v7(),
                CursorPagination::new(50),
                &RedactionFilter::default(),
            )
            .await?;
        assert_eq!(other.items, vec![]);
        Ok(())
    }
}
