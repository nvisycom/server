//! Account notifications repository for managing notification operations.

use std::future::Future;

use diesel::dsl::{InnerJoin, IntoBoxed};
use diesel::pg::Pg;
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
use jiff::Timestamp;
use uuid::Uuid;

use crate::model::{
    AccountNotification, NewAccountNotification, UpdateAccountNotification, Workspace,
};
use crate::schema::{account_notifications, workspace_members, workspaces};
use crate::types::{CursorPage, CursorPagination, TimeCursor, keyset, total};
use crate::{PgConnection, Result, schema};

/// A notification with the workspace it is about.
#[derive(Debug, Clone, PartialEq)]
pub struct ListedNotification {
    /// The notification.
    pub notification: AccountNotification,
    /// The workspace it is about.
    pub workspace: Workspace,
}

/// Repository for account notification database operations.
///
/// Handles user notifications including creation, delivery tracking, read status
/// management, and cleanup operations.
pub trait AccountNotificationRepository {
    /// Creates a new account notification.
    fn create_account_notification(
        &mut self,
        new_notification: NewAccountNotification,
    ) -> impl Future<Output = Result<AccountNotification>> + Send;

    /// Creates many account notifications in one statement, returning the number
    /// inserted. Used to fan a broadcast out to its recipients in a single query.
    fn create_account_notifications(
        &mut self,
        new_notifications: Vec<NewAccountNotification>,
    ) -> impl Future<Output = Result<usize>> + Send;

    /// Lists account notifications with cursor pagination, each with its
    /// workspace, in `workspace_id` only when given.
    ///
    /// Excludes expired notifications and those of deleted workspaces or of
    /// workspaces the account is no longer a member of, ordered by creation
    /// date descending.
    fn cursor_list_account_notifications(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
        pagination: CursorPagination<TimeCursor>,
    ) -> impl Future<Output = Result<CursorPage<ListedNotification>>> + Send;

    /// Marks all unread account notifications the list shows as read, in
    /// `workspace_id` only when given.
    ///
    /// Returns the count of notifications marked as read.
    fn mark_all_account_notifications_as_read(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> impl Future<Output = Result<usize>> + Send;

    /// Marks a single notification as read, scoped to its owning account.
    ///
    /// Returns `true` if a matching notification was updated. The `account_id`
    /// filter is part of the `WHERE` clause, so a notification belonging to
    /// another account (or a missing id) updates nothing and returns `false` —
    /// there is no cross-account read or probe.
    fn mark_account_notification_as_read(
        &mut self,
        account_id: Uuid,
        notification_id: Uuid,
    ) -> impl Future<Output = Result<bool>> + Send;

    /// Counts unread account notifications, in `workspace_id` only when given.
    ///
    /// Counts what the list shows: expired notifications and those of deleted
    /// workspaces or of workspaces the account has left are left out.
    fn count_unread_account_notifications(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> impl Future<Output = Result<i64>> + Send;
}

impl AccountNotificationRepository for PgConnection {
    async fn create_account_notification(
        &mut self,
        new_notification: NewAccountNotification,
    ) -> Result<AccountNotification> {
        use schema::account_notifications;

        Ok(diesel::insert_into(account_notifications::table)
            .values(&new_notification)
            .returning(AccountNotification::as_returning())
            .get_result(self)
            .await?)
    }

    async fn create_account_notifications(
        &mut self,
        new_notifications: Vec<NewAccountNotification>,
    ) -> Result<usize> {
        use schema::account_notifications;

        if new_notifications.is_empty() {
            return Ok(0);
        }

        Ok(diesel::insert_into(account_notifications::table)
            .values(&new_notifications)
            .execute(self)
            .await?)
    }

    async fn cursor_list_account_notifications(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
        pagination: CursorPagination<TimeCursor>,
    ) -> Result<CursorPage<ListedNotification>> {
        use diesel::dsl::count_star;
        use schema::account_notifications::dsl;

        let total = total!(
            pagination,
            self,
            listed(account_id, workspace_id).select(count_star())
        );

        let after = pagination.after_pair();
        let rows: Vec<(AccountNotification, Workspace)> = keyset!(
            listed(account_id, workspace_id),
            dsl::created_at,
            dsl::id,
            pagination.direction,
            after
        )
        .limit(pagination.fetch_limit())
        .select((AccountNotification::as_select(), Workspace::as_select()))
        .load(self)
        .await?;
        let items = rows
            .into_iter()
            .map(|(notification, workspace)| ListedNotification {
                notification,
                workspace,
            })
            .collect();

        Ok(CursorPage::new(items, total, pagination.limit, |listed| {
            TimeCursor::new(listed.notification.created_at, listed.notification.id)
        }))
    }

    async fn mark_all_account_notifications_as_read(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> Result<usize> {
        use schema::account_notifications::{self, dsl};

        let update_data = UpdateAccountNotification {
            read_at: Some(Some(jiff_diesel::Timestamp::from(Timestamp::now()))),
        };

        // Marks what the list shows unread, so the count it returns is the
        // count the unread badge showed.
        let unread = listed(account_id, workspace_id)
            .filter(dsl::read_at.is_null())
            .select(dsl::id);
        Ok(
            diesel::update(account_notifications::table.filter(dsl::id.eq_any(unread)))
                .set(&update_data)
                .execute(self)
                .await?,
        )
    }

    async fn mark_account_notification_as_read(
        &mut self,
        account_id: Uuid,
        notification_id: Uuid,
    ) -> Result<bool> {
        use schema::account_notifications::{self, dsl};

        let update_data = UpdateAccountNotification {
            read_at: Some(Some(jiff_diesel::Timestamp::from(Timestamp::now()))),
        };

        // Scope by account in the WHERE clause: a notification owned by another
        // account (or a missing id) matches no row, so this returns `false`
        // without ever revealing whether the id exists.
        let updated = diesel::update(
            account_notifications::table
                .filter(dsl::id.eq(notification_id))
                .filter(dsl::account_id.eq(account_id)),
        )
        .set(&update_data)
        .execute(self)
        .await?;

        Ok(updated > 0)
    }

    async fn count_unread_account_notifications(
        &mut self,
        account_id: Uuid,
        workspace_id: Option<Uuid>,
    ) -> Result<i64> {
        use diesel::dsl::count_star;
        use schema::account_notifications::dsl;

        Ok(listed(account_id, workspace_id)
            .filter(dsl::read_at.is_null())
            .select(count_star())
            .get_result(self)
            .await?)
    }
}

/// The notifications a list shows `account_id`, joined to their workspaces:
/// unexpired, of a live workspace it is still a member of, and in
/// `workspace_id` when given. The list, its total, the unread count and
/// mark-all-read all read through it, so they agree.
fn listed(
    account_id: Uuid,
    workspace_id: Option<Uuid>,
) -> IntoBoxed<'static, InnerJoin<account_notifications::table, workspaces::table>, Pg> {
    use diesel::dsl::{exists, now};
    use schema::account_notifications::dsl;

    let member = workspace_members::table
        .filter(workspace_members::workspace_id.eq(dsl::workspace_id))
        .filter(workspace_members::account_id.eq(account_id));
    let mut query = account_notifications::table
        .inner_join(workspaces::table)
        .filter(dsl::account_id.eq(account_id))
        .filter(dsl::expires_at.is_null().or(dsl::expires_at.gt(now)))
        .filter(workspaces::deleted_at.is_null())
        .filter(exists(member))
        .into_boxed();
    if let Some(workspace_id) = workspace_id {
        query = query.filter(dsl::workspace_id.eq(workspace_id));
    }
    query
}

#[cfg(test)]
mod tests {
    use jiff::{Span, Timestamp};

    use crate::PgConn;
    use crate::model::{AccountNotification, NewAccountNotification, NewWorkspace};
    use crate::query::{
        AccountNotificationRepository, WorkspaceMemberRepository, WorkspaceRepository,
    };
    use crate::test_util::{SeededWorkspace, TestDatabase, backdate};
    use crate::types::{CursorPagination, WorkspaceRole};

    /// Creates a notification already past its expiry: `created_at` two hours ago,
    /// `expires_at` an hour after that (so it reads as expired against `now()`
    /// while satisfying the `expires_at > created_at` check).
    async fn expired_notification(
        conn: &mut PgConn,
        seeded: SeededWorkspace,
    ) -> anyhow::Result<AccountNotification> {
        let created = Timestamp::now() - Span::new().hours(2);
        let notification = conn.create_account_notification(test(seeded)).await?;
        // Backdate `created_at` and set `expires_at` an hour later, together, so
        // the row is expired against `now()` while the `expires_at > created_at`
        // check still holds.
        backdate::notification_span(
            conn,
            notification.id,
            created,
            created + Span::new().hours(1),
        )
        .await?;
        Ok(notification)
    }

    /// Creates a notification whose `created_at` is an hour old, so two rows in one
    /// test have a strict, deterministic newest-first order.
    async fn old_notification(
        conn: &mut PgConn,
        seeded: SeededWorkspace,
    ) -> anyhow::Result<AccountNotification> {
        let notification = conn.create_account_notification(test(seeded)).await?;
        backdate::notification_created_at(
            conn,
            notification.id,
            Timestamp::now() - Span::new().hours(1),
        )
        .await?;
        Ok(notification)
    }

    /// A notification for the seeded account in its seeded workspace.
    fn test(seeded: SeededWorkspace) -> NewAccountNotification {
        NewAccountNotification::test(seeded.account_id, seeded.workspace_id)
    }

    #[tokio::test]
    async fn cursor_list_excludes_expired_and_orders_newest_first() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let mut conn = db.client.get_connection().await?;

        // Two live notifications (the first inserted an hour old so the newest-first
        // order is deterministic) and one already expired.
        let first = old_notification(&mut conn, seeded).await?;
        let second = conn.create_account_notification(test(seeded)).await?;
        let _expired = expired_notification(&mut conn, seeded).await?;

        let page = conn
            .cursor_list_account_notifications(seeded.account_id, None, CursorPagination::new(50))
            .await?;

        // The expired one is filtered out; the newest live one comes first, each
        // with its workspace.
        let ids: Vec<_> = page.items.iter().map(|n| n.notification.id).collect();
        assert_eq!(ids, vec![second.id, first.id]);
        assert!(
            page.items
                .iter()
                .all(|n| n.workspace.id == seeded.workspace_id)
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_workspace_scopes_the_list_the_count_and_mark_all() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let mut conn = db.client.get_connection().await?;
        let other = another_workspace(&db, &mut conn, seeded).await?;

        let here = conn.create_account_notification(test(seeded)).await?;
        conn.create_account_notification(test(other)).await?;

        let page = conn
            .cursor_list_account_notifications(
                seeded.account_id,
                Some(seeded.workspace_id),
                CursorPagination::new(50),
            )
            .await?;
        let ids: Vec<_> = page.items.iter().map(|n| n.notification.id).collect();
        assert_eq!(ids, vec![here.id]);
        assert_eq!(
            conn.count_unread_account_notifications(seeded.account_id, Some(other.workspace_id))
                .await?,
            1
        );

        // Marking one workspace's read leaves the other's unread.
        assert_eq!(
            conn.mark_all_account_notifications_as_read(
                seeded.account_id,
                Some(seeded.workspace_id)
            )
            .await?,
            1
        );
        assert_eq!(
            conn.count_unread_account_notifications(seeded.account_id, None)
                .await?,
            1
        );

        // A deleted workspace's notifications leave the list and the count.
        conn.delete_workspace(other.workspace_id).await?;
        assert_eq!(
            conn.count_unread_account_notifications(seeded.account_id, None)
                .await?,
            0
        );
        let page = conn
            .cursor_list_account_notifications(seeded.account_id, None, CursorPagination::new(50))
            .await?;
        assert_eq!(page.items.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_member_who_left_no_longer_sees_the_workspace_s() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let mut conn = db.client.get_connection().await?;
        let left = another_workspace(&db, &mut conn, seeded).await?;
        conn.create_account_notification(test(seeded)).await?;
        conn.create_account_notification(test(left)).await?;

        conn.remove_workspace_member(left.workspace_id, left.account_id)
            .await?;
        let page = conn
            .cursor_list_account_notifications(seeded.account_id, None, CursorPagination::new(50))
            .await?;
        assert_eq!(page.items.len(), 1);
        assert_eq!(
            conn.count_unread_account_notifications(seeded.account_id, None)
                .await?,
            1
        );

        // Mark-all marks what the list showed, as many as the badge counted.
        assert_eq!(
            conn.mark_all_account_notifications_as_read(seeded.account_id, None)
                .await?,
            1
        );
        Ok(())
    }

    /// Another workspace `seeded`'s account owns and is a member of.
    async fn another_workspace(
        db: &TestDatabase,
        conn: &mut PgConn,
        seeded: SeededWorkspace,
    ) -> anyhow::Result<SeededWorkspace> {
        let workspace = conn
            .create_workspace(NewWorkspace::test(seeded.account_id))
            .await?;
        db.seed_workspace_member(workspace.id, seeded.account_id, WorkspaceRole::Owner)
            .await;
        Ok(SeededWorkspace {
            workspace_id: workspace.id,
            ..seeded
        })
    }

    #[tokio::test]
    async fn create_many_inserts_each_and_counts_them() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let mut conn = db.client.get_connection().await?;

        let batch = vec![test(seeded), test(seeded), test(seeded)];
        assert_eq!(conn.create_account_notifications(batch).await?, 3);
        // An empty batch is a no-op, not an error.
        assert_eq!(conn.create_account_notifications(vec![]).await?, 0);

        assert_eq!(
            conn.count_unread_account_notifications(seeded.account_id, None)
                .await?,
            3
        );
        Ok(())
    }

    #[tokio::test]
    async fn mark_as_read_is_scoped_to_the_owning_account() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let owner = seeded.account_id;
        let other = db.seed_account().await;
        let mut conn = db.client.get_connection().await?;

        let notification = conn.create_account_notification(test(seeded)).await?;

        // Another account cannot mark it read; nothing is updated.
        assert!(
            !conn
                .mark_account_notification_as_read(other, notification.id)
                .await?
        );
        assert_eq!(
            conn.count_unread_account_notifications(owner, None).await?,
            1
        );

        // The owner can, and the unread count drops to zero.
        assert!(
            conn.mark_account_notification_as_read(owner, notification.id)
                .await?
        );
        assert_eq!(
            conn.count_unread_account_notifications(owner, None).await?,
            0
        );
        Ok(())
    }

    #[tokio::test]
    async fn mark_all_as_read_clears_only_the_accounts_unread() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_owned_workspace().await;
        let account_id = seeded.account_id;
        let mut conn = db.client.get_connection().await?;

        let _ = conn
            .create_account_notifications(vec![test(seeded), test(seeded)])
            .await?;

        assert_eq!(
            conn.mark_all_account_notifications_as_read(account_id, None)
                .await?,
            2
        );
        assert_eq!(
            conn.count_unread_account_notifications(account_id, None)
                .await?,
            0
        );
        // A second call has nothing left to mark.
        assert_eq!(
            conn.mark_all_account_notifications_as_read(account_id, None)
                .await?,
            0
        );
        Ok(())
    }
}
