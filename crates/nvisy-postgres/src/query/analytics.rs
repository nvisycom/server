//! Workspace analytics: aggregate queries over a workspace's files and
//! detections, for the analytics endpoint.
//!
//! Two entry points, each reading a consistent snapshot in one read-only
//! transaction: `snapshot` (storage and detection health) and
//! `detections_by_day` (the daily time series). Both compose several grouped
//! aggregates from private `load_*` helpers. Rows come back sparse (one per group
//! that has data, never zero-filled here) — the handler maps them onto the full
//! set of enum values, filling absent groups with zero, so the response is stable
//! regardless of what data exists.

use std::future::Future;

use bigdecimal::BigDecimal;
use diesel::pg::Pg;
use diesel::prelude::*;
use diesel::query_builder::{BoxedSelectStatement, FromClause};
use diesel::sql_types::Timestamptz;
use diesel_async::RunQueryDsl;
use uuid::Uuid;

use crate::types::{DetectionStatus, DocumentKind};
use crate::{PgConnection, Result, schema};

/// Per-day detection counts and durations, as loaded from the grouped detection
/// query.
#[derive(Debug, Clone, Queryable)]
struct DetectionDayCounts {
    day: jiff_diesel::Timestamp,
    detections: i64,
    // Conditional counts are `sum(CASE WHEN cond THEN 1 ELSE 0 END)`; Postgres
    // `sum` of bigint returns numeric, hence BigDecimal (nullable over no rows).
    // Converted to i64 when assembling the point.
    terminal: Option<BigDecimal>,
    failed: Option<BigDecimal>,
    // Duration in milliseconds, scaled and rounded to a bigint in SQL.
    avg_ms: Option<i64>,
    p95_ms: Option<i64>,
}

/// One day of detection activity for a workspace. Only days with at least one
/// detection are produced; the caller fills the gaps to a dense series over its
/// window. `day` is the UTC day (midnight) the detection counts fall in.
#[derive(Debug, Clone)]
pub struct DetectionDayPoint {
    /// The day (UTC midnight) this point covers.
    pub day: jiff::Timestamp,
    /// Detections started on this day.
    pub detections: i64,
    /// Detections that reached a terminal state (`complete` or `failed`) this day.
    pub terminal: i64,
    /// Detections that failed this day.
    pub failed: i64,
    /// Mean duration (milliseconds) of detections that completed this day; null if none did.
    pub avg_ms: Option<i64>,
    /// 95th-percentile duration (milliseconds) of detections completed this day; null if none.
    pub p95_ms: Option<i64>,
}

/// Live-document count and byte total for one document `kind`, as loaded.
/// `SUM(bigint)` is `numeric`, so the byte total arrives as `BigDecimal` and is
/// narrowed to `i64` when building [`StorageByKind`].
#[derive(Debug, Clone, Queryable)]
struct StorageKindRow {
    kind: DocumentKind,
    file_count: i64,
    total_bytes: Option<BigDecimal>,
}

/// Live-document count and byte total for one document `kind` in a workspace.
#[derive(Debug, Clone)]
pub struct StorageByKind {
    /// The document kind this row aggregates.
    pub kind: DocumentKind,
    /// Number of live documents of this kind.
    pub file_count: i64,
    /// Total bytes of live documents of this kind.
    pub total_bytes: i64,
}

/// Detection count for one `status` in a workspace.
#[derive(Debug, Clone, Queryable)]
pub struct DetectionStatusCount {
    /// The detection status this row aggregates.
    pub status: DetectionStatus,
    /// Number of detections in this status.
    pub count: i64,
}

/// Completed-detection duration summary for a workspace, in milliseconds. Both
/// are `None` until at least one detection has completed.
#[derive(Debug, Clone)]
pub struct DetectionDurations {
    /// Mean wall-clock duration of completed detections.
    pub avg_ms: Option<i64>,
    /// 95th-percentile duration of completed detections.
    pub p95_ms: Option<i64>,
}

/// A workspace's point-in-time analytics: storage and detection health read
/// together so the parts agree. Produced by
/// [`snapshot`](WorkspaceAnalyticsRepository::snapshot).
#[derive(Debug, Clone)]
pub struct AnalyticsSnapshot {
    /// Live-document counts and byte totals, one per document `kind` present.
    pub storage: Vec<StorageByKind>,
    /// Detection counts, one per `status` present.
    pub detections: Vec<DetectionStatusCount>,
    /// Completed-detection duration summary.
    pub durations: DetectionDurations,
}

/// Read-only aggregate queries backing the workspace analytics endpoint.
pub trait WorkspaceAnalyticsRepository {
    /// A workspace's analytics — storage by kind, detection counts by status, and
    /// completed-detection durations — read in one read-only, repeatable-read
    /// transaction so the parts reflect a single snapshot. Each breakdown lists
    /// only the groups that have data; the caller zero-fills the rest.
    ///
    /// The detection parts cover detections started in `[from, to)`, each bound
    /// applied only when given; storage is always the workspace's live files now.
    fn snapshot(
        &mut self,
        workspace_id: Uuid,
        from: Option<jiff::Timestamp>,
        to: Option<jiff::Timestamp>,
    ) -> impl Future<Output = Result<AnalyticsSnapshot>> + Send;

    /// Daily detection activity for a workspace over `[from, to)` (UTC day
    /// boundaries; `to` exclusive). Returns one row per day that has at least one
    /// detection — the series is sparse — so the caller gap-fills the window to a
    /// dense series (see `DetectionTimeSeries::from_window`). The window is
    /// bucketed by `date_trunc('day', started_at)`; detections are scoped through
    /// the detection. The caller is responsible for bounding the window.
    fn detections_by_day(
        &mut self,
        workspace_id: Uuid,
        from: jiff::Timestamp,
        to: jiff::Timestamp,
    ) -> impl Future<Output = Result<Vec<DetectionDayPoint>>> + Send;
}

impl WorkspaceAnalyticsRepository for PgConnection {
    async fn snapshot(
        &mut self,
        workspace_id: Uuid,
        from: Option<jiff::Timestamp>,
        to: Option<jiff::Timestamp>,
    ) -> Result<AnalyticsSnapshot> {
        let window = StartedWindow {
            from: from.map(jiff_diesel::Timestamp::from),
            to: to.map(jiff_diesel::Timestamp::from),
        };
        // The three reads run in one read-only, repeatable-read transaction so the
        // snapshot is internally consistent: a write landing between two of the
        // reads cannot make the detection counts and durations disagree.
        self.build_transaction()
            .read_only()
            .repeatable_read()
            .run(async |conn| {
                Ok(AnalyticsSnapshot {
                    storage: load_storage_by_kind(conn, workspace_id).await?,
                    detections: load_detections_by_status(conn, workspace_id, window).await?,
                    durations: load_detection_durations(conn, workspace_id, window).await?,
                })
            })
            .await
    }

    async fn detections_by_day(
        &mut self,
        workspace_id: Uuid,
        from: jiff::Timestamp,
        to: jiff::Timestamp,
    ) -> Result<Vec<DetectionDayPoint>> {
        use bigdecimal::ToPrimitive;

        let from = jiff_diesel::Timestamp::from(from);
        let to = jiff_diesel::Timestamp::from(to);
        let rows = load_detection_day_counts(self, workspace_id, from, to).await?;

        let to_i64 = |v: Option<BigDecimal>| v.and_then(|b| b.to_i64());
        let points = rows
            .into_iter()
            .map(|row| DetectionDayPoint {
                day: row.day.into(),
                detections: row.detections,
                terminal: to_i64(row.terminal).unwrap_or(0),
                failed: to_i64(row.failed).unwrap_or(0),
                avg_ms: row.avg_ms,
                p95_ms: row.p95_ms,
            })
            .collect();

        Ok(points)
    }
}

/// Live-document count and byte total per document `kind`. Bytes live on the
/// blob, so each document is joined to its blob for the size. Only kinds with a
/// live document appear; the caller zero-fills the rest.
async fn load_storage_by_kind(
    conn: &mut PgConnection,
    workspace_id: Uuid,
) -> Result<Vec<StorageByKind>> {
    use bigdecimal::ToPrimitive;
    use diesel::dsl::{count_star, sum};
    use schema::workspace_blobs::dsl as blobs;
    use schema::workspace_documents::dsl as documents;
    use schema::{workspace_blobs, workspace_documents};

    let rows: Vec<StorageKindRow> = workspace_documents::table
        .inner_join(workspace_blobs::table)
        .filter(documents::workspace_id.eq(workspace_id))
        .filter(documents::deleted_at.is_null())
        .group_by(documents::kind)
        .select((documents::kind, count_star(), sum(blobs::file_size_bytes)))
        .load(conn)
        .await?;

    // Byte totals are converted to i64 at the boundary so callers do not depend
    // on BigDecimal. NULL (an empty group) and the physically impossible i64
    // overflow both fall back to 0, so a failed conversion never fabricates a
    // huge total that would poison the workspace sum.
    Ok(rows
        .into_iter()
        .map(|row| StorageByKind {
            kind: row.kind,
            file_count: row.file_count,
            total_bytes: row.total_bytes.and_then(|b| b.to_i64()).unwrap_or(0),
        })
        .collect())
}

/// Optional bounds on when a detection started: `from` inclusive, `to`
/// exclusive, each applied only when given.
#[derive(Debug, Clone, Copy)]
struct StartedWindow {
    from: Option<jiff_diesel::Timestamp>,
    to: Option<jiff_diesel::Timestamp>,
}

/// A boxed aggregate over the detections table.
type DetectionAggregate<'a, ST, GB> =
    BoxedSelectStatement<'a, ST, FromClause<schema::workspace_detections::table>, Pg, GB>;

impl StartedWindow {
    /// Narrows a boxed detection aggregate to the detections that started
    /// within this window. Boxing after the select keeps `group_by` available,
    /// which a boxed source table would not.
    fn narrow<ST, GB>(
        self,
        query: DetectionAggregate<'_, ST, GB>,
    ) -> DetectionAggregate<'_, ST, GB> {
        use schema::workspace_detections::dsl as detections;

        let mut query = query;
        if let Some(from) = self.from {
            query = query.filter(detections::started_at.ge(from));
        }
        if let Some(to) = self.to {
            query = query.filter(detections::started_at.lt(to));
        }
        query
    }
}

/// Detection count per `status` within `window`. Only statuses with a detection
/// appear.
async fn load_detections_by_status(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    window: StartedWindow,
) -> Result<Vec<DetectionStatusCount>> {
    use diesel::dsl::count_star;
    use schema::workspace_detections;
    use schema::workspace_detections::dsl as detections;

    let query = workspace_detections::table
        .filter(detections::workspace_id.eq(workspace_id))
        .group_by(detections::status)
        .select((detections::status, count_star()))
        .into_boxed();
    Ok(window.narrow(query).load(conn).await?)
}

/// Mean and 95th-percentile duration (milliseconds) of the workspace's completed
/// detections within `window`. Both `None` when none has completed.
async fn load_detection_durations(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    window: StartedWindow,
) -> Result<DetectionDurations> {
    use diesel::dsl::sql;
    use diesel::sql_types::{BigInt, Nullable};
    use schema::workspace_detections;
    use schema::workspace_detections::dsl as detections;

    // Duration in milliseconds: the interval's epoch-seconds are scaled by 1000
    // and rounded to a bigint in SQL, so the value crosses the boundary already in
    // the API unit and type. `avg` and `percentile_cont` (an ordered-set aggregate
    // with no Diesel builtin) both return NULL over no rows. Columns are
    // table-qualified so the join can never make them ambiguous.
    let avg_ms = sql::<Nullable<BigInt>>(
        "round(avg(EXTRACT(EPOCH FROM (workspace_detections.completed_at \
         - workspace_detections.started_at)) * 1000))::bigint",
    );
    let p95_ms = sql::<Nullable<BigInt>>(
        "round(percentile_cont(0.95) WITHIN GROUP \
         (ORDER BY EXTRACT(EPOCH FROM (workspace_detections.completed_at \
         - workspace_detections.started_at))) * 1000)::bigint",
    );

    let query = workspace_detections::table
        .filter(detections::workspace_id.eq(workspace_id))
        // Durations describe successful analysis only. `completed_at` is stamped
        // on failure too, so filter on the terminal `Complete` status, not merely
        // on the timestamp being present.
        .filter(detections::status.eq(DetectionStatus::Complete))
        .select((avg_ms, p95_ms))
        .into_boxed();
    let (avg_ms, p95_ms): (Option<i64>, Option<i64>) = window.narrow(query).first(conn).await?;

    Ok(DetectionDurations { avg_ms, p95_ms })
}

/// The day bucket a detection's start falls in. Returns a fresh fragment per
/// call, as the builder consumes it in both `group_by` and `select`.
fn detection_day() -> diesel::expression::SqlLiteral<Timestamptz> {
    diesel::dsl::sql::<Timestamptz>("date_trunc('day', workspace_detections.started_at)")
}

/// Per-day detection counts and durations over `[from, to)`. Sparse: only days that
/// have a detection.
async fn load_detection_day_counts(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    from: jiff_diesel::Timestamp,
    to: jiff_diesel::Timestamp,
) -> Result<Vec<DetectionDayCounts>> {
    use diesel::dsl::{case_when, count_star, sql, sum};
    use diesel::sql_types::{BigInt, Nullable as SqlNullable};
    use schema::workspace_detections;
    use schema::workspace_detections::dsl as detections;

    // Durations in milliseconds (epoch-seconds scaled by 1000, rounded to bigint),
    // so the value crosses the boundary already in the API unit and type. The
    // percentile is an ordered-set aggregate with no Diesel builtin, so it and the
    // mean are `sql` fragments; the counts and predicates are fully typed.
    // Conditional counts are `sum(CASE WHEN cond THEN 1 ELSE 0 END)` since Diesel's
    // aggregate FILTER is not available on `count(*)`. Columns are table-qualified
    //
    // Durations describe successful analysis only, so both aggregates filter on
    // the terminal `complete` status: `completed_at` is stamped on failure too, so
    // a presence check alone would fold failed detections into avg/p95. The FILTER
    // clause is shared so the two fragments cannot drift apart.
    const COMPLETE_FILTER: &str = " FILTER (WHERE workspace_detections.status = 'complete')";
    let avg_ms = sql::<SqlNullable<BigInt>>(&format!(
        "round(avg(EXTRACT(EPOCH FROM (workspace_detections.completed_at \
         - workspace_detections.started_at))){COMPLETE_FILTER} * 1000)::bigint"
    ));
    let p95_ms = sql::<SqlNullable<BigInt>>(&format!(
        "round(percentile_cont(0.95) WITHIN GROUP \
         (ORDER BY EXTRACT(EPOCH FROM (workspace_detections.completed_at \
         - workspace_detections.started_at))){COMPLETE_FILTER} * 1000)::bigint"
    ));

    Ok(workspace_detections::table
        .filter(detections::workspace_id.eq(workspace_id))
        .filter(detections::started_at.ge(from))
        .filter(detections::started_at.lt(to))
        .group_by(detection_day())
        .select((
            detection_day(),
            count_star(),
            sum(case_when::<_, _, BigInt>(
                detections::status.eq_any(DetectionStatus::TERMINAL),
                1i64,
            )
            .otherwise(0i64)),
            sum(
                case_when::<_, _, BigInt>(detections::status.eq(DetectionStatus::Failed), 1i64)
                    .otherwise(0i64),
            ),
            avg_ms,
            p95_ms,
        ))
        .load(conn)
        .await?)
}

#[cfg(test)]
mod tests {
    use jiff::{Span, Timestamp};

    use super::*;
    use crate::PgConn;
    use crate::model::{NewBlob, NewWorkspaceDetection, NewWorkspaceDocument};
    use crate::query::{
        WorkspaceAnalyticsRepository, WorkspaceDetectionRepository, WorkspaceDocumentRepository,
    };
    use crate::test_util::{TestDatabase, backdate};

    /// Inserts a `Complete` detection that started `started_ago` in the past and
    /// finished `duration` later, returning its id — for the duration and
    /// per-day aggregates.
    async fn completed_detection(
        conn: &mut PgConn,
        workspace_id: Uuid,
        account_id: Uuid,
        input_document_id: Uuid,
        started_ago: Span,
        duration: Span,
    ) -> anyhow::Result<Uuid> {
        let started = Timestamp::now() - started_ago;
        let mut new = NewWorkspaceDetection::test(workspace_id, account_id, input_document_id);
        new.status = Some(DetectionStatus::Complete);
        let detection = conn.create_workspace_detection(new).await?;
        // Backdate the run span so the day-bucket and duration aggregates see a
        // known started/completed pair.
        backdate::detection_span(conn, detection.id, started, started + duration).await?;
        Ok(detection.id)
    }

    #[tokio::test]
    async fn snapshot_aggregates_storage_and_detections_by_group() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // Storage: the seeded original document plus a second original and a
        // redacted, each backed by its own blob.
        let mut redacted =
            NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil());
        redacted.kind = Some(DocumentKind::Redacted);
        let _ = conn
            .create_workspace_document(redacted, NewBlob::test(seeded.workspace_id))
            .await?;
        let _ = conn
            .create_workspace_document(
                NewWorkspaceDocument::test(seeded.workspace_id, seeded.account_id, Uuid::nil()),
                NewBlob::test(seeded.workspace_id),
            )
            .await?;

        // Detections: one Complete (with a duration) and one Pending.
        let _complete = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(2),
            Span::new().seconds(10),
        )
        .await?;
        let _pending = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                seeded.account_id,
                seeded.document_id,
            ))
            .await?;

        let snapshot = conn.snapshot(seeded.workspace_id, None, None).await?;

        // Storage: 2 original documents + 1 redacted, grouped by kind.
        let original = snapshot
            .storage
            .iter()
            .find(|s| s.kind == DocumentKind::Original)
            .expect("original kind present");
        assert_eq!(original.file_count, 2);
        assert!(
            snapshot
                .storage
                .iter()
                .any(|s| s.kind == DocumentKind::Redacted)
        );

        // Detections: one Complete, one Pending, grouped by status.
        let complete_count = snapshot
            .detections
            .iter()
            .find(|d| d.status == DetectionStatus::Complete)
            .map(|d| d.count);
        assert_eq!(complete_count, Some(1));
        assert!(
            snapshot
                .detections
                .iter()
                .any(|d| d.status == DetectionStatus::Pending && d.count == 1)
        );

        // Durations: a completed detection exists, so the summary is populated.
        assert_eq!(snapshot.durations.avg_ms, Some(10_000));
        Ok(())
    }
    #[tokio::test]
    async fn snapshot_window_scopes_detections_but_not_storage() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // One detection ten days ago (10s), one two hours ago (20s).
        let _old = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(240),
            Span::new().seconds(10),
        )
        .await?;
        let _recent = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(2),
            Span::new().seconds(20),
        )
        .await?;

        // A window over the last day sees only the recent detection.
        let from = Timestamp::now() - Span::new().hours(24);
        let windowed = conn.snapshot(seeded.workspace_id, Some(from), None).await?;
        let complete = |snapshot: &AnalyticsSnapshot| {
            snapshot
                .detections
                .iter()
                .find(|d| d.status == DetectionStatus::Complete)
                .map(|d| d.count)
        };
        assert_eq!(complete(&windowed), Some(1));
        assert_eq!(windowed.durations.avg_ms, Some(20_000));
        assert_eq!(windowed.durations.p95_ms, Some(20_000));

        // A window ending before both sees no detections at all.
        let to = Timestamp::now() - Span::new().hours(480);
        let before = conn.snapshot(seeded.workspace_id, None, Some(to)).await?;
        assert!(before.detections.is_empty());
        assert_eq!(before.durations.avg_ms, None);

        // Storage is the live files now, whatever the window.
        assert_eq!(before.storage.len(), windowed.storage.len());
        assert!(!before.storage.is_empty());

        // No window is all time.
        let all = conn.snapshot(seeded.workspace_id, None, None).await?;
        assert_eq!(complete(&all), Some(2));
        assert_eq!(all.durations.avg_ms, Some(15_000));
        Ok(())
    }

    #[tokio::test]
    async fn snapshot_is_scoped_to_the_workspace() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;

        // A different workspace with a detection.
        let other = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;
        let _ = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                other.workspace_id,
                other.account_id,
                other.document_id,
            ))
            .await?;

        // The unrelated workspace sees none of it.
        let snapshot = conn.snapshot(seeded.workspace_id, None, None).await?;
        assert!(snapshot.detections.is_empty());
        assert!(snapshot.storage.is_empty());

        // The owning workspace does.
        assert!(
            !conn
                .snapshot(other.workspace_id, None, None)
                .await?
                .detections
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn detections_by_day_buckets_within_the_window() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // Two detections started ~1 day ago (same UTC day), one ~3 days ago.
        let _recent = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(25),
            Span::new().seconds(5),
        )
        .await?;
        let _recent2 = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(26),
            Span::new().seconds(5),
        )
        .await?;
        let _old = completed_detection(
            &mut conn,
            seeded.workspace_id,
            seeded.account_id,
            seeded.document_id,
            Span::new().hours(72),
            Span::new().seconds(5),
        )
        .await?;
        // A window covering only the last two days excludes the 3-day-old one.
        let from = Timestamp::now() - Span::new().hours(48);
        let to = Timestamp::now() + Span::new().hours(1);
        let points = conn
            .detections_by_day(seeded.workspace_id, from, to)
            .await?;

        // One bucket (the two recent detections share a UTC day), 2 detections.
        let total: i64 = points.iter().map(|p| p.detections).sum();
        assert_eq!(total, 2, "the 3-day-old detection is outside the window");
        Ok(())
    }
}
