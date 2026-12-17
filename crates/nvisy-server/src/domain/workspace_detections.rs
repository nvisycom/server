//! Workspace detection request-side domain logic: create, enqueue, list, read.
//!
//! Owns the create/enqueue orchestration a detection handler would otherwise
//! inline — synchronous fail-fast validation, the retention-override snapshot, and
//! the transaction that creates the detection row, records the start event, and
//! enqueues the analysis job — plus the read queries. The async analysis and
//! redaction execution live in the detection
//! worker, not here; the service only owns the request side and meets the worker
//! at the outbox job and the [`DetectionQueue`]. The streaming (SSE) and
//! inference-and-staging (redact) actions stay in the handler, loading a detection
//! through [`find`].
//!
//! [`find`]: WorkspaceDetectionService::find

use std::collections::HashMap;

use elide_runtime::PendingReport;
use elide_runtime::elide::audit::AuditDigest;
use elide_runtime::elide::content::HiddenContentPolicy;
use elide_runtime::elide::entity::LabelCatalog;
use elide_runtime::elide::report::Artifacts;
use elide_runtime::governance::compile_catalog;
use elide_runtime::governance::policy::Policy;
use elide_runtime::provider::DocumentContext;
use elide_runtime::review::EditSet;
use nvisy_postgres::model::{
    NewDetectionDecision, NewWorkspaceDetection, NewWorkspaceDetectionJob,
    WorkspaceDetection as WorkspaceDetectionModel,
};
use nvisy_postgres::query::{
    DetectionDocuments, DetectionEditRepository, DetectionListRow, DetectionPolicy,
    DetectionPolicyVersionRepository, EditWriteOutcome, OutboxRepository,
    WorkspaceDetectionRepository, WorkspaceDocumentRepository, WorkspacePolicyRepository,
};
use nvisy_postgres::types::{
    AccountRefRow, CursorPage, CursorPagination, DetectionFilter, DetectionStatus, Json, TimeCursor,
};
use nvisy_postgres::{AsyncConnection, PgClient, PgConn, PgConnection};
use uuid::Uuid;

use crate::domain::input::{CreateDetectionInput, DerivedPolicyInput, DetectionSourceInput};
use crate::domain::json::{encode, policy_to_run};
use crate::domain::output::{CreatedDetection, FoundDetection, WithPolicies};
use crate::domain::workspace_policies::resolve_derived_policy;
use crate::domain::{WorkspaceSettings, detection_decisions};
use crate::response::{Error, ErrorKind, Resource, Result};
use crate::service::event::EventEmitter;
use crate::service::{ArtifactReader, DetectionQueue, event, recorded_digest};
use crate::worker::detection::DetectionJob;

/// Tracing target for detection domain operations.
const TRACING_TARGET: &str = "nvisy_server::domain::detection";

/// The largest reviewer decision accepted, as compact JSON. The column allows
/// 64 KiB of `jsonb` text, which prints a space after every `:` and `,`; that
/// grows compact JSON by at most half (`,1` becomes `, 1`), so this bound keeps
/// any accepted decision within the column's.
const MAX_DECISION_BYTES: usize = 40 * 1024;

/// The detection to commit, bundling the row and the analysis-job inputs that
/// [`commit_detection`] persists in one transaction.
///
/// [`commit_detection`]: WorkspaceDetectionService::commit_detection
struct CommitDetection {
    /// Workspace the detection belongs to.
    workspace_id: Uuid,
    /// The detection row to insert.
    new_detection: NewWorkspaceDetection,
    /// Effective document scope for the analysis job.
    scope: Option<DocumentContext>,
    /// What becomes of the document's hidden content: the request's policy, or
    /// else its workspace's.
    hidden_content: HiddenContentPolicy,
    /// Policies the analysis job resolves.
    policies: CommitPolicies,
}

/// The policies a detection commits with: ids already validated, or a label set
/// whose derived policy is found or created inside the commit transaction, so a
/// detection that fails to commit leaves no derived policy behind.
enum CommitPolicies {
    /// Validated policy ids.
    Named(Vec<Uuid>),
    /// A label set, run as its derived policy.
    Derived(DerivedPolicyInput),
}

/// Creates and enqueues detections, and reads them back.
///
/// Holds the Postgres client (acquiring its own connection per call), the detection
/// queue (to broadcast the initial status and wake the outbox drainer after a create
/// commits), and the blob reader (to load a detection's report when
/// validating reviewer edits against it). Resolved per request from [`ServiceState`].
///
/// [`ServiceState`]: crate::service::ServiceState
#[derive(Clone)]
pub struct WorkspaceDetectionService {
    postgres: PgClient,
    detection: DetectionQueue,
    reader: ArtifactReader,
}

impl WorkspaceDetectionService {
    /// Creates a [`WorkspaceDetectionService`] over its clients.
    #[must_use]
    pub fn new(postgres: PgClient, detection: DetectionQueue, reader: ArtifactReader) -> Self {
        Self {
            postgres,
            detection,
            reader,
        }
    }

    /// Starts a detection over a document, against named policies or a label list.
    ///
    /// Validates the document and every named policy synchronously, or finds or
    /// creates the derived policy for a label list, and snapshots the retention
    /// override from the request. Then commits the detection row, its start event,
    /// and its analysis job in one transaction, broadcasts `Pending`, and wakes the
    /// drainer. An idempotency key that matches an existing detection replays it
    /// instead of creating a new one.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the input document or any named policy does not exist in the
    ///   workspace.
    /// - `Conflict` if the input document's bytes are no longer available.
    /// - A database error if a connection or the create transaction fails.
    pub async fn create(
        &self,
        origin: event::EventOrigin<'_>,
        caller: &AccountRefRow,
        idempotency_key: Option<String>,
        input: CreateDetectionInput,
    ) -> Result<CreatedDetection> {
        let workspace_id = origin.workspace_id;
        let mut conn = self.postgres.get_connection().await?;

        // Idempotent replay: a repeated workspace-scoped key returns the detection
        // created the first time, attributed to whoever originally triggered it.
        if let Some(key) = &idempotency_key
            && let Some(existing) = conn
                .find_detection_by_idempotency_key(workspace_id, key)
                .await?
        {
            return self.replay(&mut conn, workspace_id, existing.id).await;
        }

        let document = conn
            .find_document_in_workspace(workspace_id, input.document_id)
            .await?
            .ok_or_else(|| Error::not_found(Resource::Document))?;
        if document.blob_id.is_none() {
            return Err(Error::document_content_gone());
        }

        let policies = match input.source {
            // Every named policy must resolve to a live policy (any kind) in the
            // workspace, so an unknown id is a 404 now rather than a worker failure.
            DetectionSourceInput::Policies { policy_ids } => {
                for policy_id in &policy_ids {
                    if conn
                        .find_policy_in_workspace_with_creator(workspace_id, *policy_id)
                        .await?
                        .is_none()
                    {
                        return Err(Error::not_found(Resource::Policy));
                    }
                }
                CommitPolicies::Named(policy_ids)
            }
            // A label list runs as its derived policy (reused when an identical one
            // exists), resolved inside the commit transaction.
            DetectionSourceInput::Labels(derived) => CommitPolicies::Derived(derived),
        };

        // A request that sets no hidden-content policy runs under its workspace's.
        let hidden_content = match input.hidden_content {
            Some(policy) => policy,
            None => {
                WorkspaceSettings::load(&mut conn, workspace_id)
                    .await?
                    .hidden_content
            }
        };

        let retention_override = input.retention_override.map(|over| Json::encode(&over));
        let new_detection = NewWorkspaceDetection {
            workspace_id,
            input_document_id: document.id,
            account_id: origin.account_id,
            status: Some(DetectionStatus::Pending),
            idempotency_key,
            retention_override,
            ..Default::default()
        };

        let detection_row = self
            .commit_detection(
                &mut conn,
                origin,
                CommitDetection {
                    workspace_id,
                    new_detection,
                    scope: input.scope,
                    hidden_content,
                    policies,
                },
            )
            .await?;

        self.announce(&detection_row).await;

        tracing::info!(target: TRACING_TARGET, detection_id = %detection_row.id, "Detection queued");
        Ok(CreatedDetection {
            found: FoundDetection {
                detection: detection_row,
                trigger: caller.clone(),
                documents: DetectionDocuments {
                    input: Some(document.display_name),
                },
                edits: Vec::new(),
                policies: Vec::new(),
            },
            created: true,
        })
    }

    /// Builds the replay response for an existing detection matched by idempotency
    /// key.
    async fn replay(
        &self,
        conn: &mut PgConn,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<CreatedDetection> {
        Ok(CreatedDetection {
            found: found_detection(conn, workspace_id, detection_id).await?,
            created: false,
        })
    }

    /// Lists all of a workspace's detections with cursor pagination.
    ///
    /// # Errors
    ///
    /// - A database error if a connection or the query fails.
    pub async fn list_for_workspace(
        &self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &DetectionFilter,
    ) -> Result<CursorPage<WithPolicies<DetectionListRow>>> {
        // One snapshot, so a detection's policies match the status it lists
        // with: none until its analysis has committed.
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .build_transaction()
            .read_only()
            .repeatable_read()
            .run(async |conn| {
                let page = conn
                    .cursor_list_workspace_detections(workspace_id, pagination, filter)
                    .await?;
                with_policies(conn, page, |row| Some(row.detection.id)).await
            })
            .await?)
    }

    /// Lists a workspace's detection trees using the detection filters
    /// and cursor order. Children are fetched in one batch after paginating roots.
    ///
    /// # Errors
    ///
    /// - A database error if a connection or query fails.
    pub async fn list_trees(
        &self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &DetectionFilter,
    ) -> Result<CursorPage<nvisy_postgres::query::DetectionTreeRow>> {
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .cursor_list_detection_trees(workspace_id, pagination, filter)
            .await?)
    }

    /// Finds a detection by id within a workspace, with the triggering account and
    /// its input document name — the context a single-detection response renders from.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace.
    /// - A database error if a connection or a query fails.
    pub async fn find_with_documents(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<FoundDetection> {
        let mut conn = self.postgres.get_connection().await?;
        found_detection(&mut conn, workspace_id, detection_id).await
    }

    /// Finds a detection within a workspace, for a handler action (stream, redact)
    /// that then does its own work.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace.
    /// - A database error if a connection or the query fails.
    pub async fn find(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<WorkspaceDetectionModel> {
        let mut conn = self.postgres.get_connection().await?;
        conn.find_workspace_detection_by_id(workspace_id, detection_id)
            .await?
            .ok_or_else(|| Error::not_found(Resource::Detection))
    }

    /// Loads a detection's report: the analyzed document with every finding.
    ///
    /// The report's blob row is resolved on a connection released before the
    /// object-store load, so no pooled connection is held across it.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace.
    /// - `Conflict` if the detection has no report yet.
    /// - A database, storage, or decoding error if loading it fails.
    pub async fn report(&self, workspace_id: Uuid, detection_id: Uuid) -> Result<PendingReport> {
        let detection = self.find(workspace_id, detection_id).await?;
        let blob = {
            let mut conn = self.postgres.get_connection().await?;
            self.reader
                .resolve_report_blob(&mut conn, &detection)
                .await?
        };
        self.reader.load_report(workspace_id, &blob).await
    }

    /// The digest recorded on a detection's report when it was written.
    ///
    /// Identifies the analysis without loading it: a stored report never
    /// changes, so an unchanged digest means an unchanged analysis.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace, or its
    ///   report has been reclaimed.
    /// - `Conflict` if the detection has no report yet.
    /// - `InternalServerError` if the report has no valid recorded digest.
    /// - A database error if a lookup fails.
    pub async fn report_digest(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<AuditDigest> {
        let detection = self.find(workspace_id, detection_id).await?;
        let mut conn = self.postgres.get_connection().await?;
        let blob = self
            .reader
            .resolve_report_blob(&mut conn, &detection)
            .await?;
        recorded_digest(&blob)
    }

    /// Loads a detection's enrichment intermediates (an image's OCR layout, an
    /// audio transcript, tokenized text).
    ///
    /// The intermediates' blob row is resolved on a connection released before
    /// the object-store load, so no pooled connection is held across it.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace, or its
    ///   analysis ran no enricher.
    /// - A database, storage, or decoding error if loading them fails.
    pub async fn intermediates(&self, workspace_id: Uuid, detection_id: Uuid) -> Result<Artifacts> {
        let detection = self.find(workspace_id, detection_id).await?;
        let blob = {
            let mut conn = self.postgres.get_connection().await?;
            self.reader
                .resolve_intermediates_blob(&mut conn, &detection)
                .await?
        };
        self.reader.load_intermediates(workspace_id, &blob).await
    }

    /// Replaces a detection's reviewer edits under an optimistic-concurrency guard:
    /// the manual corrections layered over the report at redact time.
    /// Passing `None` clears them. `expected_rev` is the `edit_set_rev` the caller
    /// read; the write lands only if it still matches. The edits live on the
    /// detection so they survive between redactions and a solo user keeps their
    /// work without opening a review.
    ///
    /// The edits are stored one decision each, credited to the reviewer who set
    /// it: a decision this write leaves unchanged keeps its author, and a new or
    /// changed one is credited to `account_id`. Before storing, the edits are
    /// validated against the detection's report and trial-applied exactly
    /// as a redaction would apply them, so an invalid set is never persisted to
    /// wedge a later redaction, and the detection's finding count is taken from
    /// the result. Clearing needs no analysis and skips this, restoring the base
    /// analysis's count.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace, or its analysis
    ///   has been reclaimed.
    /// - `Conflict` if the detection has no analysis yet, or `expected_rev` is stale
    ///   (a concurrent edit won).
    /// - `BadRequest` if the edits do not validate against the report, give an
    ///   entity a label none of the detection's policies scopes, or hold a
    ///   decision too large to store.
    /// - A database error if a connection or the query fails.
    pub async fn set_edits(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
        account_id: Uuid,
        expected_rev: i32,
        edits: Option<EditSet>,
    ) -> Result<WorkspaceDetectionModel> {
        let (decisions, finding_count) = match &edits {
            None => (Vec::new(), None),
            Some(edits) => {
                let (decisions, count) = self
                    .prepare_decisions(workspace_id, detection_id, account_id, edits)
                    .await?;
                (decisions, Some(count))
            }
        };

        let mut conn = self.postgres.get_connection().await?;
        match conn
            .replace_detection_edits(
                workspace_id,
                detection_id,
                account_id,
                expected_rev,
                decisions,
                finding_count,
            )
            .await?
        {
            EditWriteOutcome::Updated(detection) => Ok(*detection),
            EditWriteOutcome::Stale => Err(ErrorKind::Conflict.with_message(
                "The detection's edits changed since you loaded them; reload and retry",
            )),
            EditWriteOutcome::Absent => Err(Error::not_found(Resource::Detection)),
        }
    }

    /// Splits `edits` into the decisions to store, after checking they apply to the
    /// detection's report as a redaction would apply them: under each
    /// decision's author, keeping a stored decision's author when it is unchanged.
    /// Returns them with how many findings stand once they apply.
    async fn prepare_decisions(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
        account_id: Uuid,
        edits: &EditSet,
    ) -> Result<(Vec<NewDetectionDecision>, i32)> {
        let detection = self.find(workspace_id, detection_id).await?;
        let stored: HashMap<String, (Uuid, serde_json::Value)> = {
            let mut conn = self.postgres.get_connection().await?;
            conn.list_detection_edits(detection.id)
                .await?
                .into_iter()
                .map(|row| {
                    let edit = row.item;
                    (
                        edit.decision_key,
                        (edit.account_id, edit.edit.as_value().clone()),
                    )
                })
                .collect()
        };

        let mut decisions = Vec::new();
        let mut attributed = Vec::new();
        for decision in detection_decisions::split(edits)? {
            let value = encode(&decision.edits, "detection edit")?;
            if value.to_string().len() > MAX_DECISION_BYTES {
                return Err(
                    ErrorKind::BadRequest.with_message("A reviewer edit is too large to store")
                );
            }
            let author = match stored.get(&decision.key) {
                Some((author, stored)) if *stored == value => *author,
                _ => account_id,
            };
            attributed.push((author, decision.edits));
            decisions.push(NewDetectionDecision {
                decision_key: decision.key,
                edit: Json::from_raw(value),
            });
        }

        // The set as sent is checked first: splitting keeps only the last of two
        // edits answering one question, which would hide their contradiction.
        let policies = self
            .resolve_pinned_policies(workspace_id, detection.id)
            .await?;
        detection_decisions::check_labels_scoped(edits, &policies)?;
        let mut pending = self.load_report(workspace_id, &detection).await?;
        edits.validate(&pending.report)?;
        detection_decisions::apply(&mut pending.report, &attributed)?;
        Ok((
            decisions,
            detection_decisions::finding_count(&pending.report),
        ))
    }

    /// Loads a detection's report (its [`PendingReport`]), for validating reviewer
    /// edits against its report. Resolves the report blob under a short-lived
    /// connection, then restores it from storage (no connection held across the
    /// object-store round-trip).
    ///
    /// [`PendingReport`]: elide_runtime::PendingReport
    ///
    /// # Errors
    ///
    /// - `Conflict` if the detection has no analysis yet.
    /// - `NotFound` if the analysis blob has been reclaimed.
    /// - `InternalServerError` if the stored report cannot be decoded.
    /// - A database error if a lookup fails.
    async fn load_report(
        &self,
        workspace_id: Uuid,
        detection: &WorkspaceDetectionModel,
    ) -> Result<PendingReport> {
        let report_blob = {
            let mut conn = self.postgres.get_connection().await?;
            self.reader
                .resolve_report_blob(&mut conn, detection)
                .await?
        };
        self.reader.load_report(workspace_id, &report_blob).await
    }

    /// The labels a reviewer may give an entity of the detection: every label
    /// its policies scope, at the versions it ran, each with its definition.
    ///
    /// It is the catalog the engine compiles from those policies, so a policy
    /// edited or deleted since the detection ran does not change it.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the detection does not exist in the workspace.
    /// - `Conflict` if the detection has not been analyzed yet.
    /// - `InternalServerError` if a pinned policy is malformed or no longer
    ///   compiles.
    /// - A database error if a connection or a query fails.
    pub async fn labels(&self, workspace_id: Uuid, detection_id: Uuid) -> Result<LabelCatalog> {
        let detection = self.find(workspace_id, detection_id).await?;
        let policies = self
            .resolve_pinned_policies(workspace_id, detection.id)
            .await?;
        if policies.is_empty() {
            return Err(ErrorKind::Conflict.with_message("The detection has not been analyzed yet"));
        }
        compile_catalog(&policies, &[]).map_err(|err| {
            ErrorKind::InternalServerError
                .with_message("The detection's policies no longer compile")
                .with_context(err.to_string())
        })
    }

    /// Loads the exact policy definitions a detection was analyzed with, from the
    /// versions pinned when it ran, in the order it ran them: the engine applies
    /// rules in that order, first match winning.
    ///
    /// Redaction derives from a detection's report, so it must reproduce the
    /// policy versions that produced that report rather than the policies' current
    /// versions — a policy edited since the detection ran would otherwise redact
    /// against a definition inconsistent with the analysis. A pinned version
    /// resolves even after its policy is soft-deleted, so a historical detection can
    /// always be re-redacted.
    ///
    /// # Errors
    ///
    /// - `InternalServerError` if a stored policy definition is malformed.
    /// - A database error if a connection or a query fails.
    pub async fn resolve_pinned_policies(
        &self,
        workspace_id: Uuid,
        detection_id: Uuid,
    ) -> Result<Vec<Policy>> {
        let mut conn = self.postgres.get_connection().await?;
        conn.list_pinned_policies(workspace_id, detection_id)
            .await?
            .into_iter()
            .map(|pinned| policy_to_run(pinned.version, pinned.display_name))
            .collect()
    }

    /// Commits the detection row, its start event, and its analysis job in one
    /// transaction.
    ///
    /// The job goes onto the outbox rather than being published inline, so the
    /// detection is never lost to a publish that failed after the row committed, nor
    /// marked failed for a publish that in fact went through: the drainer relays the
    /// outbox row to the work-queue, and the worker's claim dedups a redelivery.
    async fn commit_detection(
        &self,
        conn: &mut PgConn,
        origin: event::EventOrigin<'_>,
        detection: CommitDetection,
    ) -> Result<WorkspaceDetectionModel> {
        conn.transaction(async |conn| {
            // Lock the input document and re-check its bytes: the reaper's document
            // sweep skips locked rows, and once this commits the pending detection
            // keeps the bytes, so they cannot be released in between.
            let input = conn
                .lock_document_in_workspace(
                    detection.workspace_id,
                    detection.new_detection.input_document_id,
                )
                .await?;
            if input.is_none_or(|document| document.blob_id.is_none()) {
                return Err(Error::document_content_gone());
            }

            let policy_ids = match detection.policies {
                CommitPolicies::Named(policy_ids) => policy_ids,
                CommitPolicies::Derived(derived) => {
                    vec![
                        resolve_derived_policy(conn, origin, derived)
                            .await?
                            .policy
                            .policy
                            .id,
                    ]
                }
            };
            let detection_row = conn
                .create_workspace_detection(detection.new_detection)
                .await?;
            conn.emit_event(
                origin,
                event::DetectionStarted {
                    detection_id: detection_row.id,
                },
            )
            .await?;

            // Detection is just analysis: it produces findings and creates no
            // review. A reviewer opens a review explicitly (for a purpose) and links
            // the relevant detections/redactions to it.
            let job = DetectionJob {
                workspace_id: detection.workspace_id,
                detection_id: detection_row.id,
                scope: detection.scope,
                hidden_content: detection.hidden_content,
                policy_ids,
            };
            conn.insert_outbox(NewWorkspaceDetectionJob {
                detection_id: detection_row.id,
                job: encode(&job, "detection job")?,
            })
            .await?;
            Ok::<_, Error>(detection_row)
        })
        .await
    }

    /// Broadcasts `Pending` and wakes the outbox drainer after a detection commits.
    ///
    /// Broadcasting before waking avoids racing this instance's own worker: waking
    /// first could let the worker publish `Executing` ahead of this `Pending` and
    /// invert the order a watcher sees. Best-effort — the detection row is
    /// authoritative and the stream still guards against a late `Pending`.
    async fn announce(&self, detection: &WorkspaceDetectionModel) {
        self.detection
            .broadcast_status(detection.id, DetectionStatus::Pending)
            .await;
        self.detection.wake_drainer();
    }
}

/// Loads a detection with the account that triggered it and its input document
/// name(s), or a `NotFound`.
async fn found_detection(
    conn: &mut PgConn,
    workspace_id: Uuid,
    detection_id: Uuid,
) -> Result<FoundDetection> {
    // One read-only snapshot, so a concurrent save cannot pair the row's
    // `edit_set_rev` with decisions written after it: a client sending back what
    // it read must not trip the revision guard.
    let found = conn
        .build_transaction()
        .read_only()
        .repeatable_read()
        .run(async |conn| {
            let Some(found) = conn
                .find_detection_with_trigger(workspace_id, detection_id)
                .await?
            else {
                return Ok::<_, nvisy_postgres::Error>(None);
            };
            let documents = conn
                .detection_document_names(workspace_id, &found.item)
                .await?;
            let edits = conn.list_detection_edits(found.item.id).await?;
            let policies = conn.list_detection_policies(&[found.item.id]).await?;
            Ok(Some(FoundDetection {
                detection: found.item,
                trigger: found.account,
                documents,
                edits,
                policies,
            }))
        })
        .await?;
    found.ok_or_else(|| Error::not_found(Resource::Detection))
}

/// Pairs each row of `page` with the policies its detection, named by
/// `detection_of`, ran under, in one query for the whole page. Run it in the
/// transaction that read the page, so the two agree.
///
/// # Errors
///
/// - A database error if the query fails.
pub(crate) async fn with_policies<T>(
    conn: &mut PgConnection,
    page: CursorPage<T>,
    detection_of: impl Fn(&T) -> Option<Uuid>,
) -> nvisy_postgres::Result<CursorPage<WithPolicies<T>>> {
    let ids: Vec<Uuid> = page.items.iter().filter_map(&detection_of).collect();
    let mut policies: HashMap<Uuid, Vec<DetectionPolicy>> = HashMap::new();
    for policy in conn.list_detection_policies(&ids).await? {
        policies
            .entry(policy.detection_id)
            .or_default()
            .push(policy);
    }
    Ok(CursorPage {
        items: page
            .items
            .into_iter()
            .map(|item| WithPolicies {
                policies: detection_of(&item)
                    .and_then(|id| policies.remove(&id))
                    .unwrap_or_default(),
                item,
            })
            .collect(),
        total: page.total,
        next_cursor: page.next_cursor,
    })
}
