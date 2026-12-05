//! Notification handlers for account notification operations.
//!
//! This module provides handlers for listing notifications, checking unread
//! status, and marking notifications as read for the authenticated account.

use std::time::Duration;

use aide::axum::ApiRouter;
use aide::transform::TransformOperation;
use async_stream::stream;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::Event;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::domain::AccountNotificationService;
use crate::extract::{AuthState, Json, Path, Query};
use crate::handler::request::{
    AccountNotificationPathParams, AccountNotificationsQuery, CursorPagination,
};
use crate::handler::response::{
    AccountMarkedReadStatus, AccountNotification, AccountNotificationsPage, AccountUnreadStatus,
};
use crate::response::{ErrorResponse, Result, SseResponse, Watch, sse_event, watch};
use crate::service::{ServiceState, UnreadCountEvent};

/// Tracing target for notification operations.
const TRACING_TARGET: &str = "nvisy_server::handler::account_notifications";

/// Lists notifications for the authenticated account, each naming its
/// workspace, optionally only those about one workspace.
///
/// A pure read: it does not change read status. The client marks notifications
/// read explicitly via `POST /notifications/read/` (all) or
/// `POST /notifications/{notificationId}/read/` (one).
#[tracing::instrument(skip_all)]
async fn list_notifications(
    State(notifications): State<AccountNotificationService>,
    auth_state: AuthState,
    Query(query): Query<AccountNotificationsQuery>,
    Query(pagination): Query<CursorPagination>,
) -> Result<Json<AccountNotificationsPage>> {
    tracing::debug!(target: TRACING_TARGET, "Listing notifications");

    let page = notifications
        .list(
            auth_state.account_id,
            query.workspace,
            pagination.into_cursor(),
        )
        .await?;

    let response = AccountNotificationsPage::from_cursor_page(page, |listed| {
        AccountNotification::from_model(&listed)
    });

    tracing::debug!(
        target: TRACING_TARGET,
        notification_count = response.items.len(),
        "Notifications listed"
    );

    Ok(Json(response))
}

fn list_notifications_docs(op: TransformOperation) -> TransformOperation {
    op.summary("List notifications")
        .description(
            "Returns the authenticated account's notifications, most recent \
             first, each naming the workspace it is about; `workspace` keeps \
             only one workspace's. Read-only — use POST /notifications/read/ or \
             POST /notifications/{notificationId}/read/ to mark them read.",
        )
        .response::<200, Json<AccountNotificationsPage>>()
}

/// Returns the count of unread notifications for the authenticated account,
/// optionally only those about one workspace.
#[tracing::instrument(skip_all)]
async fn get_unread_status(
    State(notifications): State<AccountNotificationService>,
    auth_state: AuthState,
    Query(query): Query<AccountNotificationsQuery>,
) -> Result<Json<AccountUnreadStatus>> {
    tracing::debug!(target: TRACING_TARGET, "Checking unread notifications count");

    let unread_count = notifications
        .unread_count(auth_state.account_id, query.workspace)
        .await?;

    tracing::debug!(
        target: TRACING_TARGET,
        unread_count,
        "Unread notifications count retrieved"
    );

    Ok(Json(AccountUnreadStatus { unread_count }))
}

fn get_unread_status_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Get unread notifications count")
        .description(
            "Returns the number of unread notifications for the authenticated \
             account; `workspace` counts only one workspace's.",
        )
        .response::<200, Json<AccountUnreadStatus>>()
}

/// How long the unread stream waits for a live broadcast before re-reading the
/// authoritative count from the database (the fallback for a dropped best-effort
/// broadcast).
const UNREAD_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// Streams the authenticated account's unread-notification count as Server-Sent
/// Events.
///
/// Emits one `unread` event with the current count immediately, then forwards
/// each change as notifications arrive or are marked read. The stream stays open
/// until the client disconnects or the server begins shutting down.
///
/// Live changes arrive over a best-effort core-NATS broadcast; if none arrives
/// within a short interval the authoritative count is re-read from the database,
/// so a dropped broadcast self-heals rather than leaving a stale badge.
///
/// Authenticated like every other route (Bearer); browsers should consume it via
/// a `fetch` stream rather than the native `EventSource`, which cannot send an
/// `Authorization` header.
#[tracing::instrument(skip_all)]
async fn stream_unread_status(
    State(notifications): State<AccountNotificationService>,
    State(shutdown): State<CancellationToken>,
    auth_state: AuthState,
) -> Result<SseResponse<UnreadCountEvent>> {
    tracing::debug!(target: TRACING_TARGET, "Opening unread notifications stream");

    let account_id = auth_state.account_id;

    // Subscribe BEFORE reading the current count: core-NATS broadcasts are not
    // replayed, so a change published between the read and the subscription going
    // live would otherwise be missed until the next change.
    let mut updates = notifications.subscribe_unread(account_id).await?;

    let current = notifications.unread_count(account_id, None).await?;

    let stream = stream! {
        // Emit the current count first so a client that connects between changes
        // still learns the present state.
        yield unread_event(UnreadCountEvent { unread_count: current });

        while let Some(watched) = watch(&mut updates, UNREAD_POLL_INTERVAL, &shutdown).await {
            let closed = matches!(watched, Watch::Closed);
            match watched {
                Watch::Live(event) => yield unread_event(event),
                Watch::Reread | Watch::Closed => {
                    if let Some(unread_count) = reread_unread_count(&notifications, account_id).await {
                        yield unread_event(UnreadCountEvent { unread_count });
                    }
                    if closed {
                        break;
                    }
                }
            }
        }
    };

    Ok(SseResponse::new(stream))
}

/// Re-reads an account's unread count from the database, returning `None` if the
/// count can no longer be read (a transient error — the next poll retries).
async fn reread_unread_count(
    notifications: &AccountNotificationService,
    account_id: Uuid,
) -> Option<i64> {
    match notifications.unread_count(account_id, None).await {
        Ok(count) => Some(count),
        Err(err) => {
            tracing::debug!(target: TRACING_TARGET, error = %err, %account_id, "Failed to re-read unread count");
            None
        }
    }
}

/// Builds an `unread` SSE event carrying the account's current unread count.
fn unread_event(event: UnreadCountEvent) -> Event {
    sse_event("unread", &event)
}

/// `OpenAPI` documentation for the unread-count SSE stream.
fn stream_unread_status_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Stream unread notifications count").description(
        "Opens a Server-Sent Events stream of the account's unread \
             notification count. Emits the current count immediately, then each \
             change as notifications arrive or are marked read, until the client \
             disconnects. Each event's `data` is an `UnreadCountEvent` (see the \
             response schema). Authenticate with a Bearer token via a \
             `fetch`-based client; the native `EventSource` cannot send an \
             `Authorization` header.",
    )
}

/// Marks all of the authenticated account's unread notifications as read,
/// optionally only those about one workspace.
#[tracing::instrument(skip_all)]
async fn mark_all_notifications_read(
    State(notifications): State<AccountNotificationService>,
    auth_state: AuthState,
    Query(query): Query<AccountNotificationsQuery>,
) -> Result<Json<AccountMarkedReadStatus>> {
    tracing::debug!(target: TRACING_TARGET, "Marking all notifications as read");

    let marked_read = notifications
        .mark_all_read(auth_state.account_id, query.workspace)
        .await?;

    Ok(Json(AccountMarkedReadStatus { marked_read }))
}

fn mark_all_notifications_read_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Mark all notifications as read")
        .description(
            "Marks every unread notification for the authenticated account as \
             read (only one workspace's with `workspace`) and returns how many \
             it marked.",
        )
        .response::<200, Json<AccountMarkedReadStatus>>()
        .response::<401, Json<ErrorResponse>>()
}

/// Marks a single notification as read.
///
/// Scoped to the authenticated account: a notification owned by another account
/// (or a missing id) is reported as not found.
#[tracing::instrument(
    skip_all,
    fields(
        notification_id = %path_params.notification_id,
    )
)]
async fn mark_notification_read(
    State(notifications): State<AccountNotificationService>,
    auth_state: AuthState,
    Path(path_params): Path<AccountNotificationPathParams>,
) -> Result<StatusCode> {
    tracing::debug!(target: TRACING_TARGET, "Marking notification as read");

    notifications
        .mark_read(auth_state.account_id, path_params.notification_id)
        .await?;

    Ok(StatusCode::NO_CONTENT)
}

fn mark_notification_read_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Mark notification as read")
        .description("Marks a single notification of the authenticated account as read.")
        .response::<204, ()>()
        .response::<404, Json<ErrorResponse>>()
}

/// Returns a [`Router`] with all notification routes.
///
/// [`Router`]: axum::routing::Router
pub fn routes() -> ApiRouter<ServiceState> {
    use aide::axum::routing::{get_with, post_with};

    ApiRouter::new()
        .api_route(
            "/notifications",
            get_with(list_notifications, list_notifications_docs),
        )
        .api_route(
            "/notifications/unread",
            get_with(get_unread_status, get_unread_status_docs),
        )
        .api_route(
            "/notifications/unread/events",
            get_with(stream_unread_status, stream_unread_status_docs),
        )
        .api_route(
            "/notifications/read",
            post_with(
                mark_all_notifications_read,
                mark_all_notifications_read_docs,
            ),
        )
        .api_route(
            "/notifications/{notificationId}/read",
            post_with(mark_notification_read, mark_notification_read_docs),
        )
        .with_path_items(|item| item.tag("Notifications"))
}
