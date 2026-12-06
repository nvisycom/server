//! Repository for a detection's policy-version pins.
//!
//! The pins record the exact policy versions a detection's analysis ran against,
//! captured in the transaction that commits the analysis. They make a detection
//! reproducible against the config that produced it.

use std::future::Future;

use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use uuid::Uuid;

use crate::model::{DetectionPolicyVersion, WorkspacePolicyVersion};
use crate::types::PolicyKind;
use crate::{PgConnection, Result, schema};

/// A policy a detection ran under, at the version its analysis pinned.
#[derive(Debug, Clone, PartialEq, Eq, Queryable)]
pub struct DetectionPolicy {
    /// The detection that ran under it.
    pub detection_id: Uuid,
    /// The policy.
    pub policy_id: Uuid,
    /// The policy's display name now. A derived policy's is its content hash.
    pub display_name: String,
    /// How the policy came to exist.
    pub kind: PolicyKind,
    /// The version the analysis ran, as the policy numbers it.
    pub version_number: i32,
}

/// A policy version a detection pinned, with its policy's name now.
#[derive(Debug, Clone, PartialEq)]
pub struct PinnedPolicy {
    /// The version the analysis ran.
    pub version: WorkspacePolicyVersion,
    /// The policy's display name now.
    pub display_name: String,
}

/// Repository for the detection policy-version pin table.
pub trait DetectionPolicyVersionRepository {
    /// Records the policy versions a detection's analysis ran against, in the
    /// order it ran them.
    ///
    /// Run inside the transaction that commits the analysis so the pins commit
    /// with it. A repeat of the same `(detection, version)` is ignored. The caller
    /// resolves versions within the run's workspace, so only same-workspace
    /// versions are ever pinned.
    fn record_detection_policy_versions(
        &mut self,
        detection_id: Uuid,
        version_ids: &[Uuid],
    ) -> impl Future<Output = Result<()>> + Send;

    /// Lists the policy versions a detection in `workspace_id` pinned, in the
    /// order its analysis ran them, each with its policy's name now. A policy
    /// since deleted is still listed.
    fn list_pinned_policies(
        &mut self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> impl Future<Output = Result<Vec<PinnedPolicy>>> + Send;

    /// Lists the policies each of `detection_ids` ran under, at the versions
    /// they pinned, ordered by detection, then by display name. A policy since
    /// deleted is still listed; a detection whose analysis has not completed
    /// pinned none.
    fn list_detection_policies(
        &mut self,
        detection_ids: &[Uuid],
    ) -> impl Future<Output = Result<Vec<DetectionPolicy>>> + Send;
}

impl DetectionPolicyVersionRepository for PgConnection {
    async fn record_detection_policy_versions(
        &mut self,
        detection_id: Uuid,
        version_ids: &[Uuid],
    ) -> Result<()> {
        use schema::workspace_detection_policy_versions;

        if version_ids.is_empty() {
            return Ok(());
        }

        let rows: Vec<DetectionPolicyVersion> = dedup(version_ids)
            .into_iter()
            .zip(0..)
            .map(|(policy_version_id, position)| DetectionPolicyVersion {
                detection_id,
                policy_version_id,
                position,
            })
            .collect();

        diesel::insert_into(workspace_detection_policy_versions::table)
            .values(&rows)
            .on_conflict_do_nothing()
            .execute(self)
            .await?;

        Ok(())
    }

    async fn list_pinned_policies(
        &mut self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<Vec<PinnedPolicy>> {
        use schema::{
            workspace_detection_policy_versions as pins, workspace_policies as policies,
            workspace_policy_versions as versions,
        };

        let rows: Vec<(WorkspacePolicyVersion, String)> = pins::table
            .inner_join(versions::table)
            .inner_join(policies::table.on(policies::id.eq(versions::policy_id)))
            .filter(pins::detection_id.eq(detection_id))
            .filter(versions::workspace_id.eq(workspace_id))
            .order(pins::position)
            .select((WorkspacePolicyVersion::as_select(), policies::display_name))
            .load(self)
            .await?;

        Ok(rows
            .into_iter()
            .map(|(version, display_name)| PinnedPolicy {
                version,
                display_name,
            })
            .collect())
    }

    async fn list_detection_policies(
        &mut self,
        detection_ids: &[Uuid],
    ) -> Result<Vec<DetectionPolicy>> {
        use schema::{
            workspace_detection_policy_versions as pins, workspace_policies as policies,
            workspace_policy_versions as versions,
        };

        if detection_ids.is_empty() {
            return Ok(Vec::new());
        }

        Ok(pins::table
            .inner_join(versions::table)
            .inner_join(policies::table.on(policies::id.eq(versions::policy_id)))
            .filter(pins::detection_id.eq_any(detection_ids))
            .order((pins::detection_id, policies::display_name, policies::id))
            .select((
                pins::detection_id,
                policies::id,
                policies::display_name,
                policies::kind,
                versions::version_number,
            ))
            .load(self)
            .await?)
    }
}

/// Deduplicates ids, preserving first-seen order.
fn dedup(ids: &[Uuid]) -> Vec<Uuid> {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    ids.iter().copied().filter(|id| seen.insert(*id)).collect()
}

#[cfg(test)]
mod tests {
    use crate::model::{NewWorkspaceDetection, NewWorkspacePolicy};
    use crate::query::{
        DetectionPolicyVersionRepository, WorkspaceDetectionRepository, WorkspacePolicyRepository,
    };
    use crate::test_util::TestDatabase;

    #[tokio::test]
    async fn records_dedups_and_lists_pinned_versions() -> anyhow::Result<()> {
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
        let first = conn
            .create_workspace_policy(
                NewWorkspacePolicy::test(seeded.workspace_id, seeded.account_id),
                serde_json::json!({ "v": 1 }),
                None,
            )
            .await?;
        let second = conn
            .create_workspace_policy(
                NewWorkspacePolicy::test(seeded.workspace_id, seeded.account_id),
                serde_json::json!({ "v": 2 }),
                None,
            )
            .await?;

        // A repeated version id is deduplicated, keeping its first place.
        conn.record_detection_policy_versions(
            detection.id,
            &[second.version.id, first.version.id, second.version.id],
        )
        .await?;

        // Each version is listed once, in the order it was recorded.
        let pinned = conn
            .list_pinned_policies(seeded.workspace_id, detection.id)
            .await?;
        let versions: Vec<_> = pinned.iter().map(|pinned| pinned.version.id).collect();
        assert_eq!(versions, [second.version.id, first.version.id]);
        assert_eq!(pinned[0].display_name, second.policy.display_name);

        // Each pinned policy lists with its version, and no other detection's.
        let listed = conn.list_detection_policies(&[detection.id]).await?;
        let mut policies: Vec<_> = listed.iter().map(|policy| policy.policy_id).collect();
        policies.sort();
        let mut expected = vec![first.policy.id, second.policy.id];
        expected.sort();
        assert_eq!(policies, expected);
        assert!(
            listed
                .iter()
                .all(|policy| policy.detection_id == detection.id)
        );
        assert!(listed.iter().all(|policy| policy.version_number == 1));

        // Recording again is idempotent (no duplicate-key error).
        conn.record_detection_policy_versions(detection.id, &[first.version.id])
            .await?;
        assert_eq!(
            conn.list_pinned_policies(seeded.workspace_id, detection.id)
                .await?
                .len(),
            2
        );
        Ok(())
    }

    #[tokio::test]
    async fn recording_an_empty_set_is_a_noop() -> anyhow::Result<()> {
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

        conn.record_detection_policy_versions(detection.id, &[])
            .await?;
        assert_eq!(
            conn.list_pinned_policies(seeded.workspace_id, detection.id)
                .await?,
            []
        );
        Ok(())
    }
}
