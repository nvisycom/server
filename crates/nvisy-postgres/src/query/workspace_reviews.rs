//! Workspace review repository. A review is a named discussion on a document with
//! an explicit approval lifecycle (0..N per document, concurrent per audience): an author,
//! a title, a stream of comments and timeline events, and a status (`draft` →
//! `in_review` → `changes_requested`/`partially_approved` → `approved`, reopen). It
//! is anchored to its document; each assignee's approval names the redaction it
//! endorses, and the redaction a quorum approved is the review's output. A review is
//! created explicitly (not auto-created by detection/redaction). Opening a review
//! records the `review.opened` event; renaming, assignment, and each lifecycle
//! decision (`submitted`, `changes_requested`, `approved`, `reopened`)
//! record their own event on the review's one timeline ([`WorkspaceReviewEvent`]),
//! which the reader interleaves with the comments.
//!
//! [`WorkspaceReviewEvent`]: crate::model::WorkspaceReviewEvent

use std::future::Future;

use diesel::dsl::now;
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use jiff_diesel::Timestamp;
use uuid::Uuid;

use super::workspace_review_events::record_event;
use crate::model::{
    NewReviewAssignee, NewWorkspaceReview, UpdateWorkspaceReview, WorkspaceRedaction,
    WorkspaceReview, WorkspaceReviewApproval, WorkspaceReviewEvent,
};
use crate::types::{
    AccountRefRow, CursorPage, CursorPagination, DocumentReviewFilter, ReviewEventKind,
    ReviewStatus, TimeCursor, WithAccountRef, keyset, total,
};
use crate::{AsyncConnection, Error, PgConnection, Result, schema};

/// A review with the people on it: its author, its assigned reviewers, and their
/// approvals.
#[derive(Debug, Clone)]
pub struct ReviewDetails {
    /// The review.
    pub item: WorkspaceReview,
    /// The review's author.
    pub author: AccountRefRow,
    /// The assigned reviewers' account references (empty when unassigned).
    pub assignees: Vec<AccountRefRow>,
    /// The assignees' approvals, each naming the redaction it endorses, oldest
    /// first.
    pub approvals: Vec<WorkspaceReviewApproval>,
}

/// What a document's live reviews say about one of its redactions.
#[derive(Debug, Clone, PartialEq)]
pub struct RedactionReviewState {
    /// Whether it is the output of the document's latest approved review.
    pub approved: bool,
    /// Whether the document's latest approved review has another live
    /// redaction as its output, and reached its quorum after this one was
    /// made.
    pub superseded: bool,
    /// Whether a review of the document awaits a decision: in review, changes
    /// requested, or partially approved.
    pub open: bool,
    /// The approvals of it by the approved reviews that have it as their
    /// output, oldest first. A review still short of its quorum adds none.
    pub approvals: Vec<WorkspaceReviewApproval>,
}

/// Read and write operations on document reviews.
pub trait WorkspaceReviewRepository {
    /// Opens a new review on a document at [`ReviewStatus::Draft`], recording the
    /// `review.opened` timeline event in one transaction, and returns the review.
    /// `display_name` is the review's title. A document may have many concurrent
    /// reviews (one per audience).
    fn create_review(
        &mut self,
        new_review: NewWorkspaceReview,
    ) -> impl Future<Output = Result<WorkspaceReview>> + Send;

    /// Finds a live review by id within a workspace.
    fn find_review(
        &mut self,
        workspace_id: Uuid,
        review_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceReview>>> + Send;

    /// Finds a live review by id within a workspace, taking a row lock (`FOR
    /// UPDATE`) so a concurrent status change serializes behind this read.
    ///
    /// Call inside a transaction that then acts on the review's state (e.g. posting
    /// a comment only while it is not resolved): the lock makes the check and the
    /// write atomic, closing the read-then-write race the unlocked
    /// [`find_review`](Self::find_review) leaves open.
    fn lock_review_in_workspace(
        &mut self,
        workspace_id: Uuid,
        review_id: Uuid,
    ) -> impl Future<Output = Result<Option<WorkspaceReview>>> + Send;

    /// Lists a document's reviews, newest first, each paired with its assignees.
    fn list_document_reviews(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> impl Future<Output = Result<Vec<ReviewDetails>>> + Send;

    /// Lists a workspace's reviews (the review queue) with cursor pagination, each
    /// paired with its assignees' account references.
    fn cursor_list_reviews(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &DocumentReviewFilter,
    ) -> impl Future<Output = Result<CursorPage<ReviewDetails>>> + Send;

    /// Sets a review's title, recording a `review.renamed` timeline event carrying
    /// the new name, in one transaction.
    fn rename_review(
        &mut self,
        review_id: Uuid,
        display_name: String,
        actor: Uuid,
    ) -> impl Future<Output = Result<WorkspaceReview>> + Send;

    /// Soft-deletes a review and all of its comments (its events are left in place,
    /// hidden with the review).
    fn delete_review(&mut self, review_id: Uuid) -> impl Future<Output = Result<()>> + Send;

    /// Assigns a reviewer to a review (idempotent). Records an `assigned` event on
    /// first assignment. Assignment is metadata only (who is responsible); it does
    /// not change the review's status. The [`AssignmentOutcome`] reports the review
    /// and whether anything changed (`false` when the reviewer was already assigned).
    fn add_assignee(
        &mut self,
        review_id: Uuid,
        account_id: Uuid,
        actor: Uuid,
    ) -> impl Future<Output = Result<AssignmentOutcome>> + Send;

    /// Removes `account_id` from the review's assignees, recording an `unassigned`
    /// event when a row was removed. The [`AssignmentOutcome`] reports whether a
    /// link was removed (`false` when the reviewer was not assigned). If the removed
    /// reviewer had approved, their approval goes with the row, so the review's
    /// status is reconciled under the same lock, only ever downward: an `approved`
    /// review whose output falls below `required_approvals` is demoted (clearing
    /// its output), and a `partially_approved` review with no approvals left
    /// returns to `in_review`.
    fn remove_assignee(
        &mut self,
        review_id: Uuid,
        account_id: Uuid,
        actor: Uuid,
        required_approvals: u32,
    ) -> impl Future<Output = Result<AssignmentOutcome>> + Send;

    /// Lists a review's assignees' account references.
    fn list_review_assignees(
        &mut self,
        review_id: Uuid,
    ) -> impl Future<Output = Result<Vec<AccountRefRow>>> + Send;

    /// Loads the people on a review: its author, its assignees, and their
    /// approvals.
    fn review_details(
        &mut self,
        review: WorkspaceReview,
    ) -> impl Future<Output = Result<ReviewDetails>> + Send;

    /// What the live reviews of a redaction's document say about it, from the
    /// document's stored state: whether the latest approved review approved
    /// it, or another redaction after it was made, whether one awaits a
    /// decision, and the approvals of the reviews that approved it.
    fn redaction_review_state(
        &mut self,
        redaction: &WorkspaceRedaction,
    ) -> impl Future<Output = Result<RedactionReviewState>> + Send;

    /// Submits (or resubmits) a review for review, moving it from `draft` or
    /// `changes_requested` to `in_review` and recording a `submitted` event. Locks
    /// the review first and re-checks the status under the lock: a review in any other
    /// state is returned unchanged (`changed = false`), so a
    /// concurrent submit that lost the race neither reverts an approval nor re-fires
    /// the event.
    fn submit_review(
        &mut self,
        review_id: Uuid,
        actor: Uuid,
    ) -> impl Future<Output = Result<StatusOutcome>> + Send;

    /// Requests changes on a review, moving it to `changes_requested`, clearing all
    /// accumulated approvals, and recording a `changes_requested` event. Locks the
    /// review first.
    fn request_changes(
        &mut self,
        review_id: Uuid,
        actor: Uuid,
    ) -> impl Future<Output = Result<StatusOutcome>> + Send;

    /// Records `actor`'s approval of `redaction_id` and advances the status: once
    /// `required_approvals` assignees approve that same redaction the review becomes
    /// `approved` with it as the output, otherwise `partially_approved`. An
    /// assignee holds one approval, so approving a different redaction moves it;
    /// re-approving the same one is a no-op. Records an `approved` event on a new
    /// approval. Locks the review first and re-checks under the lock that it is
    /// awaiting a decision. The caller must be an assignee (the domain layer
    /// enforces this); an un-assigned actor records nothing, and the
    /// [`ApprovalOutcome`] reports `recorded = false`.
    fn approve_review(
        &mut self,
        review_id: Uuid,
        actor: Uuid,
        required_approvals: u32,
        redaction_id: Uuid,
    ) -> impl Future<Output = Result<ApprovalOutcome>> + Send;

    /// Reopens an approved review back to `in_review`, deleting its approvals and
    /// clearing its output `redaction_id`, and recording a `reopened` event. Locks the review
    /// first and re-checks the status under the lock: a review that is not approved is
    /// returned unchanged (`changed = false`), so a concurrent
    /// reopen that lost the race does not re-fire the event.
    fn reopen_review(
        &mut self,
        review_id: Uuid,
        actor: Uuid,
    ) -> impl Future<Output = Result<StatusOutcome>> + Send;

    /// Lists a review's activity events with cursor pagination, each paired with
    /// the actor's account reference (when the account still exists). Order follows
    /// `pagination.direction`; pass [`Direction::Ascending`] for a chronological
    /// (oldest-first) timeline.
    ///
    /// [`Direction::Ascending`]: crate::types::Direction::Ascending
    fn cursor_list_review_events(
        &mut self,
        review_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
    ) -> impl Future<
        Output = Result<CursorPage<WithAccountRef<WorkspaceReviewEvent, Option<AccountRefRow>>>>,
    > + Send;
}

/// The result of an assignee add/remove: the review and whether the operation
/// actually changed anything (`false` for an idempotent no-op — an already-assigned
/// add or a not-assigned remove). Adding never changes the status; removing an
/// assignee who had approved can demote a review that thereby falls below quorum.
#[derive(Debug, Clone)]
pub struct AssignmentOutcome {
    /// The review after the operation.
    pub review: WorkspaceReview,
    /// Whether a link was added or removed (vs an idempotent no-op).
    pub changed: bool,
}

/// The result of a status transition (submit, reopen): the review and whether the
/// status actually changed (`false` for a no-op, e.g. a concurrent request that lost
/// the race under the lock). The caller fires the lifecycle event only when `changed`.
#[derive(Debug, Clone)]
pub struct StatusOutcome {
    /// The review after the operation.
    pub review: WorkspaceReview,
    /// Whether the status transitioned (vs an unchanged no-op).
    pub changed: bool,
}

/// The result of an approval: the (possibly status-advanced) review, whether this
/// approval was newly recorded (`false` when the reviewer had already approved the
/// same redaction, or is not assigned), and how many approvals the named redaction
/// now holds.
#[derive(Debug, Clone)]
pub struct ApprovalOutcome {
    /// The review after the approval.
    pub review: WorkspaceReview,
    /// Whether an approval was recorded or moved (vs an idempotent no-op).
    pub recorded: bool,
    /// The count of approvals of the named redaction after the operation.
    pub approvals: u32,
}

impl WorkspaceReviewRepository for PgConnection {
    async fn create_review(&mut self, new_review: NewWorkspaceReview) -> Result<WorkspaceReview> {
        self.transaction(async |conn| {
            let review = diesel::insert_into(schema::workspace_reviews::table)
                .values(&new_review)
                .returning(WorkspaceReview::as_returning())
                .get_result::<WorkspaceReview>(conn)
                .await?;

            // Record the review's opening as the first timeline event, so the stream
            // begins with an explicit `review.opened` entry.
            record_event(
                conn,
                &review,
                ReviewEventKind::Opened,
                review.author_account_id,
                None,
            )
            .await?;

            Ok(review)
        })
        .await
    }

    async fn find_review(
        &mut self,
        workspace_id: Uuid,
        review_id: Uuid,
    ) -> Result<Option<WorkspaceReview>> {
        use schema::workspace_reviews::{self, dsl};

        Ok(workspace_reviews::table
            .filter(dsl::id.eq(review_id))
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::deleted_at.is_null())
            .select(WorkspaceReview::as_select())
            .first(self)
            .await
            .optional()?)
    }

    async fn lock_review_in_workspace(
        &mut self,
        workspace_id: Uuid,
        review_id: Uuid,
    ) -> Result<Option<WorkspaceReview>> {
        use schema::workspace_reviews::{self, dsl};

        Ok(workspace_reviews::table
            .filter(dsl::id.eq(review_id))
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::deleted_at.is_null())
            .select(WorkspaceReview::as_select())
            .for_update()
            .first(self)
            .await
            .optional()?)
    }

    async fn list_document_reviews(
        &mut self,
        workspace_id: Uuid,
        document_id: Uuid,
    ) -> Result<Vec<ReviewDetails>> {
        use schema::workspace_reviews::{self, dsl};

        let reviews: Vec<WorkspaceReview> = workspace_reviews::table
            .filter(dsl::workspace_id.eq(workspace_id))
            .filter(dsl::document_id.eq(document_id))
            .filter(dsl::deleted_at.is_null())
            .order((dsl::created_at.desc(), dsl::id.desc()))
            .select(WorkspaceReview::as_select())
            .load(self)
            .await?;

        attach_people(self, reviews).await
    }

    async fn cursor_list_reviews(
        &mut self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        filter: &DocumentReviewFilter,
    ) -> Result<CursorPage<ReviewDetails>> {
        use schema::workspace_reviews::{self, dsl};

        // The assignee and awaiting-approval filters are membership tests against
        // the link tables, so they are applied as EXISTS subqueries, not joins.
        let scoped = || {
            let mut query = workspace_reviews::table
                .filter(dsl::workspace_id.eq(workspace_id))
                .filter(dsl::deleted_at.is_null())
                .into_boxed();
            if let Some(document_id) = filter.document_id {
                query = query.filter(dsl::document_id.eq(document_id));
            }
            if let Some(author_account_id) = filter.author_account_id {
                query = query.filter(dsl::author_account_id.eq(author_account_id));
            }
            if let Some(assignee) = filter.assignee_account_id {
                use schema::workspace_review_assignees as wra;
                query = query.filter(diesel::dsl::exists(
                    wra::table
                        .filter(wra::review_id.eq(dsl::id))
                        .filter(wra::account_id.eq(assignee)),
                ));
            }
            if let Some(review_status) = filter.review_status {
                query = query.filter(dsl::review_status.eq(review_status));
            }
            if let Some(reviewer) = filter.awaiting_approval_by {
                use schema::{
                    workspace_review_approvals as wrp, workspace_review_assignees as wra,
                };
                query = query
                    .filter(
                        dsl::review_status
                            .eq_any([ReviewStatus::InReview, ReviewStatus::PartiallyApproved]),
                    )
                    .filter(diesel::dsl::exists(
                        wra::table
                            .filter(wra::review_id.eq(dsl::id))
                            .filter(wra::account_id.eq(reviewer)),
                    ))
                    .filter(diesel::dsl::not(diesel::dsl::exists(
                        wrp::table
                            .filter(wrp::review_id.eq(dsl::id))
                            .filter(wrp::account_id.eq(reviewer)),
                    )));
            }
            query
        };

        let total = total!(pagination, self, scoped().count());

        let after = pagination.after_pair();
        let reviews: Vec<WorkspaceReview> = keyset!(
            scoped(),
            dsl::created_at,
            dsl::id,
            pagination.direction,
            after
        )
        .select(WorkspaceReview::as_select())
        .limit(pagination.fetch_limit())
        .load(self)
        .await?;

        let items = attach_people(self, reviews).await?;

        Ok(CursorPage::new(items, total, pagination.limit, |row| {
            TimeCursor::new(row.item.created_at, row.item.id)
        }))
    }

    async fn review_details(&mut self, review: WorkspaceReview) -> Result<ReviewDetails> {
        let mut details = attach_people(self, vec![review]).await?;
        details
            .pop()
            .ok_or_else(|| Error::unexpected("review details for one review came back empty"))
    }

    async fn redaction_review_state(
        &mut self,
        redaction: &WorkspaceRedaction,
    ) -> Result<RedactionReviewState> {
        use schema::{
            workspace_detections as wd, workspace_document_states as states,
            workspace_review_approvals as wrap, workspace_reviews as wr,
        };

        // Both reads share one snapshot, so a review reopened between them
        // cannot leave the redaction approved with no approvals.
        let (state, approvals) = self
            .build_transaction()
            .read_only()
            .repeatable_read()
            .run(async |conn| {
                // The document's stored state holds its approved redaction. The
                // detection is read even when deleted: its document is still the
                // redaction's. A document with no state, a deleted one, has no review.
                let state: Option<(Option<Uuid>, Option<Timestamp>, bool)> = wd::table
                    .inner_join(states::table.on(states::document_id.eq(wd::input_document_id)))
                    .filter(wd::id.eq(redaction.detection_id))
                    .select((
                        states::approved_redaction_id,
                        states::approved_at,
                        states::has_open_review,
                    ))
                    .first(conn)
                    .await
                    .optional()?;

                // Only approvals that count: those of a review that reached its quorum
                // with this redaction as its output.
                let approvals = wrap::table
                    .inner_join(wr::table.on(wr::id.eq(wrap::review_id)))
                    .filter(wrap::redaction_id.eq(redaction.id))
                    .filter(wr::deleted_at.is_null())
                    .filter(wr::review_status.eq(ReviewStatus::Approved))
                    .filter(wr::redaction_id.eq(redaction.id))
                    .order((wrap::approved_at.asc(), wrap::account_id.asc()))
                    .select(WorkspaceReviewApproval::as_select())
                    .load(conn)
                    .await?;
                Ok::<_, Error>((state, approvals))
            })
            .await?;
        let (approved_redaction_id, approved_at, open) = state.unwrap_or((None, None, false));
        let approved = approved_redaction_id == Some(redaction.id);
        let superseded = !approved && approved_at.is_some_and(|at| at > redaction.created_at);

        Ok(RedactionReviewState {
            approved,
            superseded,
            open,
            approvals,
        })
    }

    async fn rename_review(
        &mut self,
        review_id: Uuid,
        display_name: String,
        actor: Uuid,
    ) -> Result<WorkspaceReview> {
        self.transaction(async |conn| {
            let review = lock_review(conn, review_id).await?;

            // Renaming to the current name is a no-op: no write, no rename event.
            if review.display_name == display_name {
                return Ok(review);
            }

            let review = {
                use schema::workspace_reviews::{self, dsl};
                diesel::update(workspace_reviews::table.filter(dsl::id.eq(review_id)))
                    .set(dsl::display_name.eq(display_name.clone()))
                    .returning(WorkspaceReview::as_returning())
                    .get_result(conn)
                    .await?
            };

            // The new name is the event's target so the timeline shows what it was
            // renamed to.
            let target = serde_json::json!({ "displayName": display_name });
            record_event(conn, &review, ReviewEventKind::Renamed, actor, Some(target)).await?;
            Ok(review)
        })
        .await
    }

    async fn delete_review(&mut self, review_id: Uuid) -> Result<()> {
        self.transaction(async |conn| {
            use schema::{workspace_review_comments, workspace_reviews};

            // Soft-delete the review and its live comments together, so a deleted
            // review leaves no live messages behind. (The FK cascade only fires on a
            // hard delete; comments are hidden here by their own `deleted_at`.)
            diesel::update(
                workspace_reviews::table
                    .filter(workspace_reviews::id.eq(review_id))
                    .filter(workspace_reviews::deleted_at.is_null()),
            )
            .set(workspace_reviews::deleted_at.eq(now))
            .execute(conn)
            .await?;

            diesel::update(
                workspace_review_comments::table
                    .filter(workspace_review_comments::review_id.eq(review_id))
                    .filter(workspace_review_comments::deleted_at.is_null()),
            )
            .set(workspace_review_comments::deleted_at.eq(now))
            .execute(conn)
            .await?;

            Ok(())
        })
        .await
    }

    async fn add_assignee(
        &mut self,
        review_id: Uuid,
        account_id: Uuid,
        actor: Uuid,
    ) -> Result<AssignmentOutcome> {
        self.transaction(async |conn| {
            // Lock the review row so the assignment insert serializes against a
            // concurrent assign/remove on the same review.
            let review = lock_review(conn, review_id).await?;

            let inserted = diesel::insert_into(schema::workspace_review_assignees::table)
                .values(&NewReviewAssignee {
                    review_id,
                    account_id,
                })
                .on_conflict_do_nothing()
                .execute(conn)
                .await?;

            // Already assigned: idempotent no-op, no event.
            if inserted == 0 {
                return Ok(AssignmentOutcome {
                    review,
                    changed: false,
                });
            }

            record_event(
                conn,
                &review,
                ReviewEventKind::Assigned,
                actor,
                Some(serde_json::json!({ "assigneeAccountId": account_id })),
            )
            .await?;

            // Assignment is metadata only: who is responsible, not what state the
            // review is in. The status is unchanged.
            Ok(AssignmentOutcome {
                review,
                changed: true,
            })
        })
        .await
    }

    async fn remove_assignee(
        &mut self,
        review_id: Uuid,
        account_id: Uuid,
        actor: Uuid,
        required_approvals: u32,
    ) -> Result<AssignmentOutcome> {
        self.transaction(async |conn| {
            use schema::workspace_review_assignees as wra;

            let review = lock_review(conn, review_id).await?;

            // Whether the reviewer held an approval: deleting the assignee row
            // cascades it away, which may drop the review below quorum.
            let had_approval = diesel::select(diesel::dsl::exists(
                schema::workspace_review_approvals::table
                    .filter(schema::workspace_review_approvals::review_id.eq(review_id))
                    .filter(schema::workspace_review_approvals::account_id.eq(account_id)),
            ))
            .get_result::<bool>(conn)
            .await?;

            let deleted = diesel::delete(
                wra::table
                    .filter(wra::review_id.eq(review_id))
                    .filter(wra::account_id.eq(account_id)),
            )
            .execute(conn)
            .await?;

            // Not assigned: nothing to do.
            if deleted == 0 {
                return Ok(AssignmentOutcome {
                    review,
                    changed: false,
                });
            }

            record_event(
                conn,
                &review,
                ReviewEventKind::Unassigned,
                actor,
                Some(serde_json::json!({ "assigneeAccountId": account_id })),
            )
            .await?;

            // Losing an approval can only demote: an approved review whose output
            // falls below quorum returns to partially_approved (or in_review when no
            // approvals are left) and drops its output, and a partially approved
            // review with none left returns to in_review. Reconciled under the same
            // lock, and never a promotion, since no one approved anything here.
            let mut review = review;
            if had_approval {
                let demoted = match (review.review_status, review.redaction_id) {
                    (ReviewStatus::Approved, Some(output))
                        if count_approvals(conn, review_id, output).await?
                            < required_approvals.max(1) =>
                    {
                        Some(if has_approvals(conn, review_id).await? {
                            ReviewStatus::PartiallyApproved
                        } else {
                            ReviewStatus::InReview
                        })
                    }
                    (ReviewStatus::PartiallyApproved, _)
                        if !has_approvals(conn, review_id).await? =>
                    {
                        Some(ReviewStatus::InReview)
                    }
                    _ => None,
                };
                if let Some(status) = demoted {
                    review = apply_update(
                        conn,
                        review_id,
                        UpdateWorkspaceReview {
                            review_status: Some(status),
                            redaction_id: Some(None),
                            ..Default::default()
                        },
                    )
                    .await?;
                }
            }

            Ok(AssignmentOutcome {
                review,
                changed: true,
            })
        })
        .await
    }

    async fn list_review_assignees(&mut self, review_id: Uuid) -> Result<Vec<AccountRefRow>> {
        use schema::{accounts, workspace_review_assignees as wra, workspace_review_assignees};

        Ok(workspace_review_assignees::table
            .inner_join(accounts::table.on(wra::account_id.eq(accounts::id)))
            .filter(wra::review_id.eq(review_id))
            .order(accounts::username.asc())
            .select(AccountRefRow::as_select())
            .load(self)
            .await?)
    }

    async fn submit_review(&mut self, review_id: Uuid, actor: Uuid) -> Result<StatusOutcome> {
        self.transaction(async |conn| {
            let review = lock_review(conn, review_id).await?;

            // Re-check the status under the row lock: the domain pre-check runs on an
            // unlocked read, so only here is the repository authoritative. Only a draft
            // or pushed-back review submits; any other state (already in review, or a
            // concurrent approve won the race) is left untouched — in particular an
            // approved review must not revert to in_review with its approval stamps
            // still set.
            if !matches!(
                review.review_status,
                ReviewStatus::Draft | ReviewStatus::ChangesRequested
            ) {
                return Ok(StatusOutcome {
                    review,
                    changed: false,
                });
            }

            let review = update_status(conn, review_id, ReviewStatus::InReview).await?;
            record_event(conn, &review, ReviewEventKind::Submitted, actor, None).await?;
            Ok(StatusOutcome {
                review,
                changed: true,
            })
        })
        .await
    }

    async fn request_changes(&mut self, review_id: Uuid, actor: Uuid) -> Result<StatusOutcome> {
        self.transaction(async |conn| {
            let review = lock_review(conn, review_id).await?;

            // Re-check the status under the row lock: the domain pre-check runs on an
            // unlocked read, so only here, holding the lock, is the repository
            // authoritative. Changes can be requested only on a review awaiting a
            // decision; any other state (a concurrent approve won the race, or it was
            // already pushed back) is left untouched.
            if !matches!(
                review.review_status,
                ReviewStatus::InReview | ReviewStatus::PartiallyApproved
            ) {
                return Ok(StatusOutcome {
                    review,
                    changed: false,
                });
            }

            // A pushback invalidates the approvals accumulated against the prior
            // state, and the output they approved, so clear both before moving the
            // status (matching reopen, so an invalidated approval keeps no output).
            clear_approvals(conn, review_id).await?;
            let review = apply_update(
                conn,
                review_id,
                UpdateWorkspaceReview {
                    review_status: Some(ReviewStatus::ChangesRequested),
                    redaction_id: Some(None),
                    ..Default::default()
                },
            )
            .await?;
            record_event(
                conn,
                &review,
                ReviewEventKind::ChangesRequested,
                actor,
                None,
            )
            .await?;
            Ok(StatusOutcome {
                review,
                changed: true,
            })
        })
        .await
    }

    async fn approve_review(
        &mut self,
        review_id: Uuid,
        actor: Uuid,
        required_approvals: u32,
        redaction_id: Uuid,
    ) -> Result<ApprovalOutcome> {
        self.transaction(async |conn| {
            use schema::{workspace_review_approvals as wrap, workspace_review_assignees as wra};

            let review = lock_review(conn, review_id).await?;

            // Re-check the status under the row lock: the domain pre-check runs on an
            // unlocked read, so a concurrent request-changes could have committed
            // between it and this lock. Only a review awaiting a decision can be
            // approved; otherwise return unchanged so the race's winner is not
            // overwritten.
            if !matches!(
                review.review_status,
                ReviewStatus::InReview | ReviewStatus::PartiallyApproved
            ) {
                let approvals = count_approvals(conn, review_id, redaction_id).await?;
                return Ok(ApprovalOutcome {
                    review,
                    recorded: false,
                    approvals,
                });
            }

            // Only an assignee approves. The review lock serializes this check with
            // the write below, so an assignee removed concurrently cannot slip in.
            let assigned = diesel::select(diesel::dsl::exists(
                wra::table
                    .filter(wra::review_id.eq(review_id))
                    .filter(wra::account_id.eq(actor)),
            ))
            .get_result::<bool>(conn)
            .await?;

            // The caller's current approval, if any. Approving the redaction they
            // already approved is a no-op; approving another moves their approval.
            let current: Option<Uuid> = wrap::table
                .filter(wrap::review_id.eq(review_id))
                .filter(wrap::account_id.eq(actor))
                .select(wrap::redaction_id)
                .first(conn)
                .await
                .optional()?;

            if !assigned || current == Some(redaction_id) {
                let approvals = count_approvals(conn, review_id, redaction_id).await?;
                return Ok(ApprovalOutcome {
                    review,
                    recorded: false,
                    approvals,
                });
            }

            diesel::insert_into(wrap::table)
                .values((
                    wrap::review_id.eq(review_id),
                    wrap::account_id.eq(actor),
                    wrap::redaction_id.eq(redaction_id),
                ))
                .on_conflict((wrap::review_id, wrap::account_id))
                .do_update()
                .set((
                    wrap::redaction_id.eq(redaction_id),
                    wrap::approved_at.eq(now),
                ))
                .execute(conn)
                .await?;

            record_event(
                conn,
                &review,
                ReviewEventKind::Approved,
                actor,
                Some(serde_json::json!({ "redactionId": redaction_id })),
            )
            .await?;

            // Quorum on the redaction just approved → approved with it as the output;
            // otherwise it rests at partially_approved with no output. Only this
            // redaction is judged, so an approval never promotes a different one.
            let approvals = count_approvals(conn, review_id, redaction_id).await?;
            let (status, output) = if approvals >= required_approvals.max(1) {
                (ReviewStatus::Approved, Some(redaction_id))
            } else {
                (ReviewStatus::PartiallyApproved, None)
            };
            let review = apply_update(
                conn,
                review_id,
                UpdateWorkspaceReview {
                    review_status: Some(status),
                    redaction_id: Some(output),
                    ..Default::default()
                },
            )
            .await?;

            Ok(ApprovalOutcome {
                review,
                recorded: true,
                approvals,
            })
        })
        .await
    }

    async fn reopen_review(&mut self, review_id: Uuid, actor: Uuid) -> Result<StatusOutcome> {
        self.transaction(async |conn| {
            let review = lock_review(conn, review_id).await?;

            // Re-check the status under the row lock: only an approved review reopens.
            // Any other state (a concurrent reopen already won) is left untouched and
            // reported unchanged, so the event does not fire twice.
            if review.review_status != ReviewStatus::Approved {
                return Ok(StatusOutcome {
                    review,
                    changed: false,
                });
            }

            // Reopening invalidates the approvals and the approved output: the review
            // returns to in_review so a new, better redaction can be approved.
            clear_approvals(conn, review_id).await?;
            let review = apply_update(
                conn,
                review_id,
                UpdateWorkspaceReview {
                    review_status: Some(ReviewStatus::InReview),
                    redaction_id: Some(None),
                    ..Default::default()
                },
            )
            .await?;
            record_event(conn, &review, ReviewEventKind::Reopened, actor, None).await?;
            Ok(StatusOutcome {
                review,
                changed: true,
            })
        })
        .await
    }

    async fn cursor_list_review_events(
        &mut self,
        review_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
    ) -> Result<CursorPage<WithAccountRef<WorkspaceReviewEvent, Option<AccountRefRow>>>> {
        use schema::workspace_review_events::dsl;
        use schema::{accounts, workspace_review_events};

        let scoped = || {
            workspace_review_events::table
                .left_join(accounts::table.on(dsl::actor_account_id.eq(accounts::id.nullable())))
                .filter(dsl::review_id.eq(review_id))
                .into_boxed()
        };

        let total = total!(pagination, self, scoped().count());

        let after = pagination.after_pair();
        let rows: Vec<(WorkspaceReviewEvent, Option<AccountRefRow>)> = keyset!(
            scoped(),
            dsl::created_at,
            dsl::id,
            pagination.direction,
            after
        )
        .select((
            WorkspaceReviewEvent::as_select(),
            Option::<AccountRefRow>::as_select(),
        ))
        .limit(pagination.fetch_limit())
        .load(self)
        .await?;

        let items: Vec<WithAccountRef<WorkspaceReviewEvent, Option<AccountRefRow>>> =
            rows.into_iter().map(WithAccountRef::from).collect();

        Ok(CursorPage::new(items, total, pagination.limit, |row| {
            TimeCursor::new(row.item.created_at, row.item.id)
        }))
    }
}

/// Loads a live review by id under a row lock (`FOR UPDATE`) or returns
/// `NotFound`, so a read-decide-write on its status serializes against concurrent
/// mutators (including a concurrent soft-delete). Call inside a transaction. Every
/// mutating method locks the review through this before acting, so a soft-deleted
/// review is uniformly `NotFound` to a mutation.
async fn lock_review(conn: &mut PgConnection, review_id: Uuid) -> Result<WorkspaceReview> {
    use schema::workspace_reviews::{self, dsl};

    Ok(workspace_reviews::table
        .filter(dsl::id.eq(review_id))
        .filter(dsl::deleted_at.is_null())
        .select(WorkspaceReview::as_select())
        .for_update()
        .first(conn)
        .await?)
}

/// Sets a review's status and returns the updated row.
async fn update_status(
    conn: &mut PgConnection,
    review_id: Uuid,
    status: ReviewStatus,
) -> Result<WorkspaceReview> {
    apply_update(
        conn,
        review_id,
        UpdateWorkspaceReview {
            review_status: Some(status),
            ..Default::default()
        },
    )
    .await
}

/// Applies a changeset to a review and returns the updated row. A `Default`
/// changeset (all `None`) touches only `updated_at` through the trigger.
async fn apply_update(
    conn: &mut PgConnection,
    review_id: Uuid,
    changes: UpdateWorkspaceReview,
) -> Result<WorkspaceReview> {
    use schema::workspace_reviews::{self, dsl};

    Ok(
        diesel::update(workspace_reviews::table.filter(dsl::id.eq(review_id)))
            .set(changes)
            .returning(WorkspaceReview::as_returning())
            .get_result(conn)
            .await?,
    )
}

/// Counts the approvals of `redaction_id` on a review.
async fn count_approvals(
    conn: &mut PgConnection,
    review_id: Uuid,
    redaction_id: Uuid,
) -> Result<u32> {
    use schema::workspace_review_approvals as wrap;

    let count: i64 = wrap::table
        .filter(wrap::review_id.eq(review_id))
        .filter(wrap::redaction_id.eq(redaction_id))
        .count()
        .get_result(conn)
        .await?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Whether a review holds any approval.
async fn has_approvals(conn: &mut PgConnection, review_id: Uuid) -> Result<bool> {
    use schema::workspace_review_approvals as wrap;

    Ok(diesel::select(diesel::dsl::exists(
        wrap::table.filter(wrap::review_id.eq(review_id)),
    ))
    .get_result::<bool>(conn)
    .await?)
}

/// Deletes every approval on a review (a pushback or reopen invalidates them),
/// leaving the assignments themselves in place.
async fn clear_approvals(conn: &mut PgConnection, review_id: Uuid) -> Result<()> {
    use schema::workspace_review_approvals as wrap;

    diesel::delete(wrap::table.filter(wrap::review_id.eq(review_id)))
        .execute(conn)
        .await?;
    Ok(())
}

/// Pairs each review with its author, its assignees, and their approvals, in one
/// grouped query each (no N+1), preserving the input order. A review whose author no longer
/// resolves is a broken invariant (the author is a live account).
async fn attach_people(
    conn: &mut PgConnection,
    reviews: Vec<WorkspaceReview>,
) -> Result<Vec<ReviewDetails>> {
    use std::collections::HashMap;

    use schema::{accounts, workspace_review_assignees as wra, workspace_review_assignees};

    let review_ids: Vec<Uuid> = reviews.iter().map(|r| r.id).collect();
    let author_ids: Vec<Uuid> = reviews.iter().map(|r| r.author_account_id).collect();

    let authors: HashMap<Uuid, AccountRefRow> = accounts::table
        .filter(accounts::id.eq_any(&author_ids))
        .select(AccountRefRow::as_select())
        .load::<AccountRefRow>(conn)
        .await?
        .into_iter()
        .map(|account| (account.id, account))
        .collect();

    let rows: Vec<(Uuid, AccountRefRow)> = workspace_review_assignees::table
        .inner_join(accounts::table.on(wra::account_id.eq(accounts::id)))
        .filter(wra::review_id.eq_any(&review_ids))
        .order(accounts::username.asc())
        .select((wra::review_id, AccountRefRow::as_select()))
        .load(conn)
        .await?;
    let mut by_review: HashMap<Uuid, Vec<AccountRefRow>> = HashMap::new();
    for (review_id, account) in rows {
        by_review.entry(review_id).or_default().push(account);
    }

    let approval_rows: Vec<WorkspaceReviewApproval> = schema::workspace_review_approvals::table
        .filter(schema::workspace_review_approvals::review_id.eq_any(&review_ids))
        .order(schema::workspace_review_approvals::approved_at.asc())
        .select(WorkspaceReviewApproval::as_select())
        .load(conn)
        .await?;
    let mut approvals_by_review: HashMap<Uuid, Vec<WorkspaceReviewApproval>> = HashMap::new();
    for approval in approval_rows {
        approvals_by_review
            .entry(approval.review_id)
            .or_default()
            .push(approval);
    }

    reviews
        .into_iter()
        .map(|item| {
            let author = authors
                .get(&item.author_account_id)
                .cloned()
                .ok_or_else(|| {
                    Error::unexpected(format!("review {} has no author account", item.id))
                })?;
            let assignees = by_review.remove(&item.id).unwrap_or_default();
            let approvals = approvals_by_review.remove(&item.id).unwrap_or_default();
            Ok(ReviewDetails {
                item,
                author,
                assignees,
                approvals,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::count_approvals;
    use crate::PgConn;
    use crate::model::{
        NewAccount, NewWorkspaceRedaction, NewWorkspaceReview, NewWorkspaceReviewComment,
        UpdateWorkspaceReviewComment,
    };
    use crate::query::{
        AccountRepository, TimelineCursor, TimelineSource, WorkspaceRedactionRepository,
        WorkspaceReviewCommentRepository, WorkspaceReviewEventRepository,
        WorkspaceReviewRepository,
    };
    use crate::test_util::TestDatabase;
    use crate::types::{
        Cursor, CursorPagination, Direction, DocumentReviewFilter, ReviewEventKind, ReviewStatus,
    };

    #[tokio::test]
    async fn create_lists_and_finds_reviews_per_document() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // A document can have many concurrent reviews, one per audience.
        let public = conn
            .create_review(NewWorkspaceReview {
                workspace_id: seeded.workspace_id,
                document_id: seeded.document_id,
                author_account_id: seeded.account_id,
                display_name: "Public release".to_owned(),
            })
            .await?;
        assert_eq!(public.review_status, ReviewStatus::Draft);
        assert_eq!(public.display_name, "Public release");

        let legal = conn
            .create_review(NewWorkspaceReview {
                workspace_id: seeded.workspace_id,
                document_id: seeded.document_id,
                author_account_id: seeded.account_id,
                display_name: "Court filing".to_owned(),
            })
            .await?;
        assert_ne!(public.id, legal.id);

        // Both are listed for the document.
        let reviews = conn
            .list_document_reviews(seeded.workspace_id, seeded.document_id)
            .await?;
        assert_eq!(reviews.len(), 2);

        // Found by id within the workspace.
        let found = conn.find_review(seeded.workspace_id, legal.id).await?;
        assert_eq!(found.map(|r| r.id), Some(legal.id));

        // Opening a review records a `review.opened` event as the timeline's start.
        let kinds: Vec<_> = conn
            .list_review_events_after(legal.id, None, 100)
            .await?
            .into_iter()
            .map(|row| row.item.kind)
            .collect();
        assert_eq!(kinds, vec![ReviewEventKind::Opened]);
        Ok(())
    }

    #[tokio::test]
    async fn multiple_concurrent_reviews_per_document_are_allowed() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // The same document is reviewed for different audiences at the same time; both
        // open reviews coexist.
        let first = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        let second = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        assert_ne!(first.id, second.id);

        let reviews = conn
            .list_document_reviews(seeded.workspace_id, seeded.document_id)
            .await?;
        assert_eq!(reviews.len(), 2, "both concurrent reviews are listed");
        Ok(())
    }

    #[tokio::test]
    async fn rename_records_the_new_name() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;

        let renamed = conn
            .rename_review(review.id, "A title".to_owned(), seeded.account_id)
            .await?;
        assert_eq!(renamed.display_name, "A title");

        let kinds: Vec<_> = conn
            .list_review_events_after(review.id, None, 100)
            .await?
            .into_iter()
            .map(|row| row.item.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![ReviewEventKind::Opened, ReviewEventKind::Renamed]
        );

        // Renaming to the current name is a no-op: no second rename event.
        conn.rename_review(review.id, "A title".to_owned(), seeded.account_id)
            .await?;
        let rename_events = conn
            .list_review_events_after(review.id, None, 100)
            .await?
            .into_iter()
            .filter(|row| row.item.kind == ReviewEventKind::Renamed)
            .count();
        assert_eq!(rename_events, 1, "an identical rename records no new event");
        Ok(())
    }

    #[tokio::test]
    async fn comment_edit_and_delete() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;

        let comment = conn
            .create_comment(NewWorkspaceReviewComment::test(
                review.id,
                seeded.account_id,
            ))
            .await?;
        assert_eq!(comment.review_id, review.id);

        let edited = conn
            .update_comment_body(
                comment.id,
                UpdateWorkspaceReviewComment {
                    body: Some("Edited.".to_owned()),
                },
            )
            .await?;
        assert_eq!(edited.body, "Edited.");

        conn.delete_comment(comment.id).await?;
        assert!(
            conn.find_comment_in_workspace(seeded.workspace_id, comment.id)
                .await?
                .is_none()
        );
        // The review still exists after deleting a message.
        assert!(
            conn.find_review(seeded.workspace_id, review.id)
                .await?
                .is_some()
        );
        Ok(())
    }

    #[tokio::test]
    async fn delete_review_hides_it_and_its_comments() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.create_comment(NewWorkspaceReviewComment::test(
            review.id,
            seeded.account_id,
        ))
        .await?;

        conn.delete_review(review.id).await?;
        assert!(
            conn.find_review(seeded.workspace_id, review.id)
                .await?
                .is_none()
        );
        assert_eq!(conn.list_review_comments(review.id).await?, vec![]);
        Ok(())
    }

    #[tokio::test]
    async fn create_reply_is_unique_per_triggering_comment() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        let trigger = conn
            .create_comment(NewWorkspaceReviewComment {
                parent_id: None,
                review_id: review.id,
                author_account_id: seeded.account_id,
                body: "@assistant help".to_owned(),
            })
            .await?;

        let reply = |body: &str| NewWorkspaceReviewComment {
            review_id: review.id,
            author_account_id: seeded.account_id,
            parent_id: Some(trigger.id),
            body: body.to_owned(),
        };

        // The first reply to the triggering comment posts.
        let first = conn.create_reply(reply("first")).await?;
        assert!(first.is_some());

        // A second reply to the same comment is rejected by the partial unique index
        // and reported as "already replied" (None), never a duplicate.
        let second = conn.create_reply(reply("second")).await?;
        assert!(second.is_none());

        // After the first reply is soft-deleted, a new reply may be posted again.
        conn.delete_comment(first.unwrap().id).await?;
        let third = conn.create_reply(reply("third")).await?;
        assert!(third.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn lock_comment_returns_only_live_in_scope_comments() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        let comment = conn
            .create_comment(NewWorkspaceReviewComment {
                parent_id: None,
                review_id: review.id,
                author_account_id: seeded.account_id,
                body: "@assistant help".to_owned(),
            })
            .await?;

        // A live comment in the workspace is locked and returned.
        let locked = conn
            .lock_comment_in_workspace(seeded.workspace_id, comment.id)
            .await?;
        assert_eq!(locked.map(|c| c.id), Some(comment.id));

        // A different workspace does not see it (scoped through its review).
        assert!(
            conn.lock_comment_in_workspace(uuid::Uuid::new_v4(), comment.id)
                .await?
                .is_none(),
            "a comment outside the workspace is not locked"
        );

        // Once soft-deleted it is gone: this is what keeps a reply from landing
        // under a parent deleted while the model ran.
        conn.delete_comment(comment.id).await?;
        assert!(
            conn.lock_comment_in_workspace(seeded.workspace_id, comment.id)
                .await?
                .is_none(),
            "a soft-deleted comment is not locked"
        );
        Ok(())
    }

    #[tokio::test]
    async fn assignment_is_metadata_and_records_timeline_without_changing_status()
    -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let bob = {
            let mut conn = db.client.get_connection().await?;
            conn.create_account(NewAccount::test()).await?.id
        };
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;

        // Assigning the first reviewer records the assignment but leaves the review
        // in `draft`: assignment is metadata, not a lifecycle trigger.
        let a = conn
            .add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        assert!(a.changed);
        assert_eq!(a.review.review_status, ReviewStatus::Draft);

        // A second assignee; re-adding the same one is an idempotent no-op.
        conn.add_assignee(review.id, bob, seeded.account_id).await?;
        let again = conn.add_assignee(review.id, bob, seeded.account_id).await?;
        assert!(
            !again.changed,
            "re-adding an existing assignee changes nothing"
        );
        assert_eq!(again.review.review_status, ReviewStatus::Draft);
        assert_eq!(conn.list_review_assignees(review.id).await?.len(), 2);

        // Removing assignees who have not approved never moves the status.
        let one_left = conn
            .remove_assignee(review.id, bob, seeded.account_id, 1)
            .await?;
        assert!(one_left.changed);
        assert_eq!(one_left.review.review_status, ReviewStatus::Draft);
        let none_left = conn
            .remove_assignee(review.id, seeded.account_id, seeded.account_id, 1)
            .await?;
        assert_eq!(none_left.review.review_status, ReviewStatus::Draft);
        assert_eq!(conn.list_review_assignees(review.id).await?, vec![]);

        // Removing a not-assigned reviewer is a no-op (changed = false).
        let noop = conn
            .remove_assignee(review.id, bob, seeded.account_id, 1)
            .await?;
        assert!(!noop.changed, "removing a non-assignee changes nothing");

        // The timeline records opened, then two assigns and two unassigns.
        let kinds: Vec<_> = conn
            .cursor_list_review_events(
                review.id,
                CursorPagination::new(50).with_direction(Direction::Ascending),
            )
            .await?
            .items
            .into_iter()
            .map(|e| e.item.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                ReviewEventKind::Opened,
                ReviewEventKind::Assigned,
                ReviewEventKind::Assigned,
                ReviewEventKind::Unassigned,
                ReviewEventKind::Unassigned,
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn lifecycle_moves_on_decisions_not_assignment() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        assert_eq!(review.review_status, ReviewStatus::Draft);

        // submit: draft -> in_review.
        let submitted = conn.submit_review(review.id, seeded.account_id).await?;
        assert!(submitted.changed);
        assert_eq!(submitted.review.review_status, ReviewStatus::InReview);

        // request-changes: in_review -> changes_requested.
        let pushed_back = conn.request_changes(review.id, seeded.account_id).await?;
        assert!(pushed_back.changed);
        assert_eq!(
            pushed_back.review.review_status,
            ReviewStatus::ChangesRequested
        );

        // resubmit (submit from changes_requested): -> in_review.
        let resubmitted = conn.submit_review(review.id, seeded.account_id).await?;
        assert!(resubmitted.changed);
        assert_eq!(resubmitted.review.review_status, ReviewStatus::InReview);

        // approve with a single required approval: -> approved, output recorded. Only
        // an assignee approves, so assign first.
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        let redaction_id = fixture.redaction_id;
        let outcome = conn
            .approve_review(review.id, seeded.account_id, 1, redaction_id)
            .await?;
        assert!(outcome.recorded);
        assert_eq!(outcome.approvals, 1);
        assert_eq!(outcome.review.review_status, ReviewStatus::Approved);
        assert_eq!(outcome.review.redaction_id, Some(redaction_id));

        // reopen: approved -> in_review, approvals + output cleared.
        let reopened = conn.reopen_review(review.id, seeded.account_id).await?;
        assert!(reopened.changed);
        assert_eq!(reopened.review.review_status, ReviewStatus::InReview);
        assert_eq!(reopened.review.redaction_id, None);

        let kinds: Vec<_> = conn
            .cursor_list_review_events(
                review.id,
                CursorPagination::new(50).with_direction(Direction::Ascending),
            )
            .await?
            .items
            .into_iter()
            .map(|e| e.item.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                ReviewEventKind::Opened,
                ReviewEventKind::Submitted,
                ReviewEventKind::ChangesRequested,
                ReviewEventKind::Submitted,
                ReviewEventKind::Assigned,
                ReviewEventKind::Approved,
                ReviewEventKind::Reopened,
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn two_approvals_pass_through_partially_approved() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let redaction_id = fixture.redaction_id;
        let bob = {
            let mut conn = db.client.get_connection().await?;
            conn.create_account(NewAccount::test()).await?.id
        };
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;

        // Both reviewers must be assigned to approve.
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.add_assignee(review.id, bob, seeded.account_id).await?;

        // First of two required approvals: partially_approved, with no output until
        // quorum.
        let first = conn
            .approve_review(review.id, seeded.account_id, 2, redaction_id)
            .await?;
        assert!(first.recorded);
        assert_eq!(first.approvals, 1);
        assert_eq!(first.review.review_status, ReviewStatus::PartiallyApproved);
        assert_eq!(first.review.redaction_id, None);

        // The same reviewer approving again is an idempotent no-op.
        let again = conn
            .approve_review(review.id, seeded.account_id, 2, redaction_id)
            .await?;
        assert!(!again.recorded);
        assert_eq!(again.approvals, 1);
        assert_eq!(again.review.review_status, ReviewStatus::PartiallyApproved);

        // Requesting changes while partially approved deletes the accumulated
        // approval, so quorum must be met afresh.
        let pushed_back = conn.request_changes(review.id, seeded.account_id).await?;
        assert_eq!(
            pushed_back.review.review_status,
            ReviewStatus::ChangesRequested
        );
        conn.submit_review(review.id, seeded.account_id).await?;
        let after = conn
            .approve_review(review.id, seeded.account_id, 2, redaction_id)
            .await?;
        assert_eq!(
            after.approvals, 1,
            "approvals were reset by request-changes"
        );
        assert_eq!(after.review.review_status, ReviewStatus::PartiallyApproved);

        // The second approval of the same redaction meets quorum: approved, with it
        // as the output.
        let second = conn.approve_review(review.id, bob, 2, redaction_id).await?;
        assert!(second.recorded);
        assert_eq!(second.approvals, 2);
        assert_eq!(second.review.review_status, ReviewStatus::Approved);
        assert_eq!(second.review.redaction_id, Some(redaction_id));
        Ok(())
    }

    #[tokio::test]
    async fn approvals_of_different_redactions_do_not_combine() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let redaction_id = fixture.redaction_id;
        let bob = {
            let mut conn = db.client.get_connection().await?;
            conn.create_account(NewAccount::test()).await?.id
        };
        let mut conn = db.client.get_connection().await?;

        // A second redaction of the same detection: a different, equally valid output.
        let other_redaction = conn
            .create_redaction(NewWorkspaceRedaction::test(
                fixture.detection_id,
                seeded.account_id,
            ))
            .await?
            .id;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.add_assignee(review.id, bob, seeded.account_id).await?;

        // Two approvals of two different redactions are not a quorum of two: each
        // redaction has one, so the review stays partially approved with no output.
        conn.approve_review(review.id, seeded.account_id, 2, redaction_id)
            .await?;
        let split = conn
            .approve_review(review.id, bob, 2, other_redaction)
            .await?;
        assert!(split.recorded);
        assert_eq!(split.approvals, 1);
        assert_eq!(split.review.review_status, ReviewStatus::PartiallyApproved);
        assert_eq!(split.review.redaction_id, None);

        // Bob approving the first redaction moves his approval to it: quorum.
        let agreed = conn.approve_review(review.id, bob, 2, redaction_id).await?;
        assert!(agreed.recorded);
        assert_eq!(agreed.approvals, 2);
        assert_eq!(agreed.review.review_status, ReviewStatus::Approved);
        assert_eq!(agreed.review.redaction_id, Some(redaction_id));
        assert_eq!(
            count_approvals(&mut conn, review.id, other_redaction).await?,
            0,
            "the moved approval no longer counts for the other redaction"
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_later_approval_of_another_redaction_supersedes_one() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let mut conn = db.client.get_connection().await?;
        let first = conn
            .find_redaction_in_workspace(seeded.workspace_id, fixture.redaction_id)
            .await?
            .expect("the seeded redaction");

        let untouched = conn.redaction_review_state(&first).await?;
        assert!(!untouched.approved && !untouched.superseded && !untouched.open);
        assert_eq!(untouched.approvals, Vec::new());

        let approve = async |conn: &mut PgConn, redaction_id| -> anyhow::Result<()> {
            let review = conn
                .create_review(NewWorkspaceReview::test(
                    seeded.workspace_id,
                    seeded.document_id,
                    seeded.account_id,
                ))
                .await?;
            conn.submit_review(review.id, seeded.account_id).await?;
            conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
                .await?;
            assert!(conn.redaction_review_state(&first).await?.open);
            conn.approve_review(review.id, seeded.account_id, 1, redaction_id)
                .await?;
            Ok(())
        };

        approve(&mut conn, first.id).await?;
        let approved = conn.redaction_review_state(&first).await?;
        assert!(approved.approved && !approved.superseded && !approved.open);
        assert_eq!(approved.approvals.len(), 1);
        assert_eq!(approved.approvals[0].account_id, seeded.account_id);

        // A redaction made after the approval is not superseded by it.
        let second = conn
            .create_redaction(NewWorkspaceRedaction::test(
                fixture.detection_id,
                seeded.account_id,
            ))
            .await?;
        let made_later = conn.redaction_review_state(&second).await?;
        assert!(!made_later.approved && !made_later.superseded);

        // Approving it supersedes the first.
        approve(&mut conn, second.id).await?;
        let replaced = conn.redaction_review_state(&first).await?;
        assert!(!replaced.approved && replaced.superseded);
        let replacing = conn.redaction_review_state(&second).await?;
        assert!(replacing.approved && !replacing.superseded);

        // Once the replacing redaction is deleted, it replaces nothing.
        {
            use diesel::prelude::*;
            use diesel_async::RunQueryDsl;

            use crate::schema::workspace_redactions::{self, dsl};
            diesel::update(workspace_redactions::table.filter(dsl::id.eq(second.id)))
                .set(dsl::deleted_at.eq(diesel::dsl::now))
                .execute(&mut conn)
                .await?;
        }
        assert!(!conn.redaction_review_state(&first).await?.superseded);
        Ok(())
    }

    #[tokio::test]
    async fn the_latest_approval_wins() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let mut conn = db.client.get_connection().await?;
        let first = conn
            .find_redaction_in_workspace(seeded.workspace_id, fixture.redaction_id)
            .await?
            .expect("the seeded redaction");
        let second = conn
            .create_redaction(NewWorkspaceRedaction::test(
                fixture.detection_id,
                seeded.account_id,
            ))
            .await?;
        let approve = async |conn: &mut PgConn, redaction_id| -> anyhow::Result<()> {
            let review = conn
                .create_review(NewWorkspaceReview::test(
                    seeded.workspace_id,
                    seeded.document_id,
                    seeded.account_id,
                ))
                .await?;
            conn.submit_review(review.id, seeded.account_id).await?;
            conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
                .await?;
            conn.approve_review(review.id, seeded.account_id, 1, redaction_id)
                .await?;
            Ok(())
        };

        // The first, then the second, then the first again: the first stands,
        // and only the second is superseded.
        approve(&mut conn, first.id).await?;
        approve(&mut conn, second.id).await?;
        approve(&mut conn, first.id).await?;
        let first_state = conn.redaction_review_state(&first).await?;
        assert!(first_state.approved && !first_state.superseded);
        let second_state = conn.redaction_review_state(&second).await?;
        assert!(!second_state.approved && second_state.superseded);
        Ok(())
    }

    #[tokio::test]
    async fn an_approval_short_of_its_quorum_does_not_count() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let mut conn = db.client.get_connection().await?;
        let redaction = conn
            .find_redaction_in_workspace(seeded.workspace_id, fixture.redaction_id)
            .await?
            .expect("the seeded redaction");
        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.approve_review(review.id, seeded.account_id, 2, redaction.id)
            .await?;

        let state = conn.redaction_review_state(&redaction).await?;
        assert!(state.open && !state.approved);
        assert_eq!(state.approvals, Vec::new());
        Ok(())
    }

    #[tokio::test]
    async fn a_lowered_quorum_promotes_only_the_redaction_approved() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let leading = fixture.redaction_id;
        let mut reviewers = Vec::new();
        for _ in 0..3 {
            let mut conn = db.client.get_connection().await?;
            reviewers.push(conn.create_account(NewAccount::test()).await?.id);
        }
        let (alice, bob, carol) = (reviewers[0], reviewers[1], reviewers[2]);
        let mut conn = db.client.get_connection().await?;

        let other = conn
            .create_redaction(NewWorkspaceRedaction::test(
                fixture.detection_id,
                seeded.account_id,
            ))
            .await?
            .id;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        for reviewer in [alice, bob, carol] {
            conn.add_assignee(review.id, reviewer, seeded.account_id)
                .await?;
        }

        // Under a quorum of three, two approvals of one redaction leave it partial.
        conn.approve_review(review.id, alice, 3, leading).await?;
        conn.approve_review(review.id, bob, 3, leading).await?;

        // The quorum is lowered to two, and Carol approves a different redaction.
        // Only Carol's redaction is judged: one approval is not a quorum, so the
        // review stays partial rather than approving the other redaction.
        let outcome = conn.approve_review(review.id, carol, 2, other).await?;
        assert!(outcome.recorded);
        assert_eq!(outcome.approvals, 1);
        assert_eq!(
            outcome.review.review_status,
            ReviewStatus::PartiallyApproved
        );
        assert_eq!(outcome.review.redaction_id, None);

        // Unassigning a reviewer never promotes: Carol held the only approval of
        // the other redaction, and the leading one stays short of an approval.
        let removed = conn
            .remove_assignee(review.id, carol, seeded.account_id, 2)
            .await?;
        assert!(removed.changed);
        assert_eq!(
            removed.review.review_status,
            ReviewStatus::PartiallyApproved
        );
        assert_eq!(removed.review.redaction_id, None);
        Ok(())
    }

    #[tokio::test]
    async fn submit_is_a_no_op_once_a_review_is_approved() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let redaction_id = fixture.redaction_id;
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.approve_review(review.id, seeded.account_id, 1, redaction_id)
            .await?;

        // A submit racing in after the review is approved finds it in a non-submittable
        // state under the lock: it changes nothing and leaves the approval intact.
        let outcome = conn.submit_review(review.id, seeded.account_id).await?;
        assert!(!outcome.changed, "an approved review does not re-submit");
        assert_eq!(outcome.review.review_status, ReviewStatus::Approved);
        assert_eq!(outcome.review.redaction_id, Some(redaction_id));
        assert_eq!(
            count_approvals(&mut conn, review.id, redaction_id).await?,
            1,
            "the approval survives the no-op submit"
        );
        Ok(())
    }

    #[tokio::test]
    async fn removing_an_approved_assignee_demotes_below_quorum() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let redaction_id = fixture.redaction_id;
        let bob = {
            let mut conn = db.client.get_connection().await?;
            conn.create_account(NewAccount::test()).await?.id
        };
        let mut conn = db.client.get_connection().await?;

        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.submit_review(review.id, seeded.account_id).await?;
        conn.add_assignee(review.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.add_assignee(review.id, bob, seeded.account_id).await?;

        // Two approvals meet a quorum of two: approved, output bound.
        conn.approve_review(review.id, seeded.account_id, 2, redaction_id)
            .await?;
        let approved = conn.approve_review(review.id, bob, 2, redaction_id).await?;
        assert_eq!(approved.review.review_status, ReviewStatus::Approved);

        // Removing one approver drops to one approval, below the quorum of two: the
        // review returns to partially_approved and its approved output is cleared.
        let outcome = conn
            .remove_assignee(review.id, bob, seeded.account_id, 2)
            .await?;
        assert!(outcome.changed);
        assert_eq!(
            outcome.review.review_status,
            ReviewStatus::PartiallyApproved
        );
        assert_eq!(
            outcome.review.redaction_id, None,
            "the approved output is cleared when the review falls below quorum"
        );

        // Removing the last approver too drops to zero approvals: back to in_review.
        let outcome = conn
            .remove_assignee(review.id, seeded.account_id, seeded.account_id, 2)
            .await?;
        assert_eq!(outcome.review.review_status, ReviewStatus::InReview);
        Ok(())
    }

    #[tokio::test]
    async fn queue_filters_by_assignee_and_status() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        let a = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.add_assignee(a.id, seeded.account_id, seeded.account_id)
            .await?;
        conn.submit_review(a.id, seeded.account_id).await?;

        // Filter to the reviewer's in_review queue: only `a` (assigned and submitted).
        let queue = conn
            .cursor_list_reviews(
                seeded.workspace_id,
                CursorPagination::new(50),
                &DocumentReviewFilter {
                    assignee_account_id: Some(seeded.account_id),
                    review_status: Some(ReviewStatus::InReview),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].item.id, a.id);
        assert_eq!(queue.items[0].assignees.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn queue_filters_to_reviews_awaiting_an_approval() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let fixture = db.seed_detection_and_redaction().await;
        let seeded = fixture.seeded;
        let me = seeded.account_id;
        let bob = {
            let mut conn = db.client.get_connection().await?;
            conn.create_account(NewAccount::test()).await?.id
        };
        let mut conn = db.client.get_connection().await?;
        let open = async |conn: &mut PgConn| {
            conn.create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                me,
            ))
            .await
        };

        // Awaiting me: assigned, submitted, and only bob has approved.
        let waiting = open(&mut conn).await?;
        conn.add_assignee(waiting.id, me, me).await?;
        conn.add_assignee(waiting.id, bob, me).await?;
        conn.submit_review(waiting.id, me).await?;
        conn.approve_review(waiting.id, bob, 2, fixture.redaction_id)
            .await?;

        // Not awaiting me: I already approved it.
        let approved = open(&mut conn).await?;
        conn.add_assignee(approved.id, me, me).await?;
        conn.submit_review(approved.id, me).await?;
        conn.approve_review(approved.id, me, 2, fixture.redaction_id)
            .await?;

        // Not awaiting me: still a draft.
        let draft = open(&mut conn).await?;
        conn.add_assignee(draft.id, me, me).await?;

        // Not awaiting me: submitted, but assigned to bob only.
        let elsewhere = open(&mut conn).await?;
        conn.add_assignee(elsewhere.id, bob, me).await?;
        conn.submit_review(elsewhere.id, me).await?;

        let queue = conn
            .cursor_list_reviews(
                seeded.workspace_id,
                CursorPagination::new(50),
                &DocumentReviewFilter {
                    awaiting_approval_by: Some(me),
                    ..Default::default()
                },
            )
            .await?;
        let ids: Vec<_> = queue.items.iter().map(|row| row.item.id).collect();
        assert_eq!(ids, vec![waiting.id]);
        Ok(())
    }

    /// A timeline entry's sort key: `(created_at, source, id)`.
    type Entry = (jiff::Timestamp, TimelineSource, uuid::Uuid);

    /// Fetches one page of the merged timeline after `cursor`, returning each
    /// entry's sort key and the next cursor.
    async fn timeline_page(
        conn: &mut PgConn,
        review_id: uuid::Uuid,
        after: Option<&TimelineCursor>,
        limit: i64,
    ) -> anyhow::Result<(Vec<Entry>, Option<TimelineCursor>)> {
        let pagination = CursorPagination {
            limit,
            after: after.cloned().map(Cursor::new),
            include_count: false,
            direction: Direction::Ascending,
        };
        let page = conn.list_review_timeline(review_id, &pagination).await?;
        let entries = page
            .items
            .iter()
            .map(|entry| {
                let cursor = entry.cursor();
                (cursor.created_at, cursor.source, cursor.id)
            })
            .collect();
        let next = page
            .next_cursor
            .as_deref()
            .and_then(Cursor::<TimelineCursor>::decode)
            .map(|cursor| cursor.key);
        Ok((entries, next))
    }

    #[tokio::test]
    async fn timeline_pages_comments_and_events_in_one_order() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // A review with a known set of timeline entries: opening (1 event), two
        // comments, and a rename (1 event) = 4 entries.
        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        conn.create_comment(NewWorkspaceReviewComment::test(
            review.id,
            seeded.account_id,
        ))
        .await?;
        conn.create_comment(NewWorkspaceReviewComment::test(
            review.id,
            seeded.account_id,
        ))
        .await?;
        conn.rename_review(review.id, "Renamed".to_owned(), seeded.account_id)
            .await?;

        // The full merged timeline (a big first page) is every entry in order.
        let (all, _) = timeline_page(&mut conn, review.id, None, 50).await?;
        assert_eq!(all.len(), 4);
        // It is sorted ascending by (created_at, source, id).
        let mut sorted = all.clone();
        sorted.sort();
        assert_eq!(all, sorted);

        // Paging in windows of 2 walks the same order with no gaps or repeats.
        let mut paged: Vec<Entry> = Vec::new();
        let mut cursor: Option<TimelineCursor> = None;
        loop {
            let (page, next) = timeline_page(&mut conn, review.id, cursor.as_ref(), 2).await?;
            paged.extend(page);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(paged, all);
        Ok(())
    }

    #[tokio::test]
    async fn timeline_pages_never_exceed_limit_or_skip_entries() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_document().await;
        let mut conn = db.client.get_connection().await?;

        // Comments all precede most events, so both streams fill their windows on
        // the first page: opening (1 event), four comments, then three renames.
        let review = conn
            .create_review(NewWorkspaceReview::test(
                seeded.workspace_id,
                seeded.document_id,
                seeded.account_id,
            ))
            .await?;
        for _ in 0..4 {
            conn.create_comment(NewWorkspaceReviewComment::test(
                review.id,
                seeded.account_id,
            ))
            .await?;
        }
        for name in ["First", "Second", "Third"] {
            conn.rename_review(review.id, name.to_owned(), seeded.account_id)
                .await?;
        }

        let (all, _) = timeline_page(&mut conn, review.id, None, 50).await?;
        assert_eq!(all.len(), 8);

        let mut paged: Vec<Entry> = Vec::new();
        let mut cursor: Option<TimelineCursor> = None;
        loop {
            let (page, next) = timeline_page(&mut conn, review.id, cursor.as_ref(), 2).await?;
            assert!(page.len() <= 2, "a page holds at most `limit` entries");
            paged.extend(page);
            match next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(paged, all);
        Ok(())
    }
}
