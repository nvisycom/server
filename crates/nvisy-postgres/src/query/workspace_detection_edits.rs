//! Repository for a detection's reviewer decisions.
//!
//! A detection's edits are stored one decision per row, keyed by what the
//! decision is about and attributed to the reviewer who last set it. A write
//! replaces the whole set under the detection's `edit_set_rev` guard: a decision
//! the write leaves unchanged keeps its author, a new or changed one is
//! attributed to the writer, and one the write omits is deleted.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use diesel::dsl::now;
use diesel::prelude::*;
use diesel::sql_types::{Integer, Nullable};
use diesel_async::{AsyncConnection, RunQueryDsl};
use uuid::Uuid;

use crate::model::{NewDetectionDecision, WorkspaceDetection, WorkspaceDetectionEdit};
use crate::types::{AccountRefRow, Json, WithAccountRef};
use crate::{PgConnection, Result, schema};

diesel::define_sql_function! {
    /// `COALESCE(value, fallback)` for nullable integers.
    fn coalesce(value: Nullable<Integer>, fallback: Nullable<Integer>) -> Nullable<Integer>;
}

/// The outcome of a guarded write of a detection's edits.
#[derive(Debug, Clone)]
pub enum EditWriteOutcome {
    /// The write landed; carries the updated detection (with the bumped revision).
    Updated(Box<WorkspaceDetection>),
    /// The detection exists but its `edit_set_rev` no longer matches the expected
    /// one: a concurrent edit won, so this write was not applied.
    Stale,
    /// No live detection matches in the workspace.
    Absent,
}

/// Repository for the detection edit table.
pub trait DetectionEditRepository {
    /// Replaces a live detection's decisions, scoped to its workspace, under an
    /// optimistic-concurrency guard. `expected_rev` is the `edit_set_rev` the
    /// caller read; the write proceeds and bumps the revision only if it still
    /// matches. An empty `decisions` clears the detection's edits.
    ///
    /// A decision whose key and content are unchanged keeps its author and
    /// timestamps. A new or changed one is attributed to `account_id`. A stored
    /// decision whose key is absent from `decisions` is deleted. Keys in
    /// `decisions` must be distinct. The detection's finding count becomes
    /// `finding_count`, the count standing with `decisions` applied, or its base
    /// count when that is `None`.
    ///
    /// Returns [`EditWriteOutcome::Updated`] with the detection, [`Stale`] when the
    /// detection exists but its revision has moved on, or [`Absent`] when no live
    /// detection matches.
    ///
    /// [`Stale`]: EditWriteOutcome::Stale
    /// [`Absent`]: EditWriteOutcome::Absent
    fn replace_detection_edits(
        &mut self,
        workspace_id: Uuid,
        detection_id: Uuid,
        account_id: Uuid,
        expected_rev: i32,
        decisions: Vec<NewDetectionDecision>,
        finding_count: Option<i32>,
    ) -> impl Future<Output = Result<EditWriteOutcome>> + Send;

    /// Lists a detection's decisions with their authors, oldest-set first.
    fn list_detection_edits(
        &mut self,
        detection_id: Uuid,
    ) -> impl Future<Output = Result<Vec<WithAccountRef<WorkspaceDetectionEdit>>>> + Send;
}

impl DetectionEditRepository for PgConnection {
    async fn replace_detection_edits(
        &mut self,
        workspace_id: Uuid,
        detection_id: Uuid,
        account_id: Uuid,
        expected_rev: i32,
        decisions: Vec<NewDetectionDecision>,
        finding_count: Option<i32>,
    ) -> Result<EditWriteOutcome> {
        use schema::workspace_detection_edits::{self as edits, dsl as edit};
        use schema::workspace_detections::{self, dsl};

        self.transaction(async |conn| {
            // Bump the revision only while it still matches, so the next writer's
            // stale guard trips. The bump also locks the detection row, so the
            // decision rewrite below cannot interleave with a concurrent writer.
            // The finding count is rewritten with the decisions, or restored to
            // the base analysis's when they are cleared.
            let updated: Option<WorkspaceDetection> = diesel::update(
                workspace_detections::table
                    .filter(dsl::id.eq(detection_id))
                    .filter(dsl::workspace_id.eq(workspace_id))
                    .filter(dsl::deleted_at.is_null())
                    .filter(dsl::edit_set_rev.eq(expected_rev)),
            )
            .set((
                dsl::edit_set_rev.eq(dsl::edit_set_rev + 1),
                dsl::finding_count.eq(coalesce(
                    finding_count.into_sql::<Nullable<Integer>>(),
                    dsl::base_finding_count,
                )),
            ))
            .returning(WorkspaceDetection::as_returning())
            .get_result(conn)
            .await
            .optional()?;

            let Some(detection) = updated else {
                // No row updated: either the detection is gone (Absent) or its
                // revision moved on (Stale). A scoped existence check separates them.
                let exists: bool = diesel::select(diesel::dsl::exists(
                    workspace_detections::table
                        .filter(dsl::id.eq(detection_id))
                        .filter(dsl::workspace_id.eq(workspace_id))
                        .filter(dsl::deleted_at.is_null()),
                ))
                .get_result(conn)
                .await?;
                return Ok(if exists {
                    EditWriteOutcome::Stale
                } else {
                    EditWriteOutcome::Absent
                });
            };

            let stored: HashMap<String, serde_json::Value> = edits::table
                .filter(edit::detection_id.eq(detection_id))
                .select((edit::decision_key, edit::edit))
                .load::<(String, Json<serde_json::Value>)>(conn)
                .await?
                .into_iter()
                .map(|(key, value)| (key, value.as_value().clone()))
                .collect();

            // Delete the decisions the write omits.
            let keys: HashSet<&str> = decisions.iter().map(|d| d.decision_key.as_str()).collect();
            let omitted: Vec<&str> = stored
                .keys()
                .map(String::as_str)
                .filter(|key| !keys.contains(key))
                .collect();
            if !omitted.is_empty() {
                diesel::delete(
                    edits::table
                        .filter(edit::detection_id.eq(detection_id))
                        .filter(edit::decision_key.eq_any(&omitted)),
                )
                .execute(conn)
                .await?;
            }

            // Write the new and changed decisions as the caller; an unchanged one
            // is left alone, keeping its author.
            for decision in decisions {
                if stored.get(&decision.decision_key) == Some(decision.edit.as_value()) {
                    continue;
                }
                diesel::insert_into(edits::table)
                    .values((
                        edit::detection_id.eq(detection_id),
                        edit::decision_key.eq(&decision.decision_key),
                        edit::account_id.eq(account_id),
                        edit::edit.eq(&decision.edit),
                    ))
                    .on_conflict((edit::detection_id, edit::decision_key))
                    .do_update()
                    .set((
                        edit::account_id.eq(account_id),
                        edit::edit.eq(&decision.edit),
                        edit::updated_at.eq(now),
                    ))
                    .execute(conn)
                    .await?;
            }

            Ok(EditWriteOutcome::Updated(Box::new(detection)))
        })
        .await
    }

    async fn list_detection_edits(
        &mut self,
        detection_id: Uuid,
    ) -> Result<Vec<WithAccountRef<WorkspaceDetectionEdit>>> {
        use schema::accounts;
        use schema::workspace_detection_edits::{self as edits, dsl as edit};

        let rows: Vec<(WorkspaceDetectionEdit, AccountRefRow)> = edits::table
            .inner_join(accounts::table.on(edit::account_id.eq(accounts::id)))
            .filter(edit::detection_id.eq(detection_id))
            .order((edit::updated_at.asc(), edit::decision_key.asc()))
            .select((
                WorkspaceDetectionEdit::as_select(),
                AccountRefRow::as_select(),
            ))
            .load(self)
            .await?;
        Ok(rows.into_iter().map(WithAccountRef::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Marks the detection's analysis as committed with `findings` standing, as
    /// the detection worker does: edits apply only to an analysis.
    async fn analyzed(
        conn: &mut PgConnection,
        detection_id: Uuid,
        findings: i32,
    ) -> anyhow::Result<()> {
        use crate::schema::workspace_detections::{self, dsl};
        diesel::update(workspace_detections::table.filter(dsl::id.eq(detection_id)))
            .set((
                dsl::base_finding_count.eq(Some(findings)),
                dsl::finding_count.eq(Some(findings)),
            ))
            .execute(conn)
            .await?;
        Ok(())
    }
    use crate::PgConn;
    use crate::model::{NewAccount, NewWorkspaceDetection};
    use crate::query::{AccountRepository, WorkspaceDetectionRepository};
    use crate::test_util::TestDatabase;

    fn decision(key: &str, value: serde_json::Value) -> NewDetectionDecision {
        NewDetectionDecision {
            decision_key: key.to_owned(),
            edit: Json::from_raw(value),
        }
    }

    /// The stored decisions as `(key, author)`, in key order.
    async fn authors(conn: &mut PgConn, detection_id: Uuid) -> anyhow::Result<Vec<(String, Uuid)>> {
        let mut rows: Vec<_> = conn
            .list_detection_edits(detection_id)
            .await?
            .into_iter()
            .map(|row| (row.item.decision_key, row.account.id))
            .collect();
        rows.sort();
        Ok(rows)
    }

    #[tokio::test]
    async fn a_rewrite_keeps_unchanged_authors_and_attributes_the_rest() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let alice = seeded.account_id;
        let mut conn = db.client.get_connection().await?;
        let bob = conn.create_account(NewAccount::test()).await?.id;
        let detection = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                alice,
                seeded.document_id,
            ))
            .await?;
        analyzed(&mut conn, detection.id, 3).await?;

        // Alice sets two decisions.
        let outcome = conn
            .replace_detection_edits(
                seeded.workspace_id,
                detection.id,
                alice,
                0,
                vec![
                    decision("a", serde_json::json!({ "v": 1 })),
                    decision("b", serde_json::json!({ "v": 1 })),
                ],
                Some(1),
            )
            .await?;
        let EditWriteOutcome::Updated(updated) = outcome else {
            panic!("the first write lands");
        };
        assert_eq!(updated.edit_set_rev, 1);
        assert_eq!(updated.finding_count, Some(1));

        // Bob keeps `a`, changes `b`, and adds `c`.
        conn.replace_detection_edits(
            seeded.workspace_id,
            detection.id,
            bob,
            1,
            vec![
                decision("a", serde_json::json!({ "v": 1 })),
                decision("b", serde_json::json!({ "v": 2 })),
                decision("c", serde_json::json!({ "v": 1 })),
            ],
            Some(2),
        )
        .await?;
        assert_eq!(
            authors(&mut conn, detection.id).await?,
            vec![
                ("a".to_owned(), alice),
                ("b".to_owned(), bob),
                ("c".to_owned(), bob),
            ]
        );

        // Alice drops `c`; the others are unchanged and keep their authors.
        conn.replace_detection_edits(
            seeded.workspace_id,
            detection.id,
            alice,
            2,
            vec![
                decision("a", serde_json::json!({ "v": 1 })),
                decision("b", serde_json::json!({ "v": 2 })),
            ],
            Some(1),
        )
        .await?;
        assert_eq!(
            authors(&mut conn, detection.id).await?,
            vec![("a".to_owned(), alice), ("b".to_owned(), bob),]
        );

        // An empty write clears them, and restores the base count.
        let cleared = conn
            .replace_detection_edits(seeded.workspace_id, detection.id, bob, 3, Vec::new(), None)
            .await?;
        let EditWriteOutcome::Updated(cleared) = cleared else {
            panic!("the clear lands");
        };
        assert_eq!(cleared.finding_count, Some(3));
        assert_eq!(authors(&mut conn, detection.id).await?, Vec::new());
        Ok(())
    }

    #[tokio::test]
    async fn a_write_is_guarded_by_revision() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;
        let detection = conn
            .create_workspace_detection(NewWorkspaceDetection::test(
                seeded.workspace_id,
                seeded.account_id,
                seeded.document_id,
            ))
            .await?;
        assert_eq!(detection.edit_set_rev, 0, "a new detection starts at rev 0");
        analyzed(&mut conn, detection.id, 1).await?;
        let write = || vec![decision("a", serde_json::json!({ "v": 1 }))];

        conn.replace_detection_edits(
            seeded.workspace_id,
            detection.id,
            seeded.account_id,
            0,
            write(),
            Some(1),
        )
        .await?;

        // Reusing the old revision is stale, and changes nothing.
        let stale = conn
            .replace_detection_edits(
                seeded.workspace_id,
                detection.id,
                seeded.account_id,
                0,
                Vec::new(),
                None,
            )
            .await?;
        assert!(matches!(stale, EditWriteOutcome::Stale));
        assert_eq!(authors(&mut conn, detection.id).await?.len(), 1);

        // A detection that does not exist is absent.
        let absent = conn
            .replace_detection_edits(
                seeded.workspace_id,
                Uuid::now_v7(),
                seeded.account_id,
                0,
                write(),
                Some(1),
            )
            .await?;
        assert!(matches!(absent, EditWriteOutcome::Absent));
        Ok(())
    }
}
