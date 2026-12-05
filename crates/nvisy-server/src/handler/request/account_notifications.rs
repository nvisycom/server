//! Notification request types: scope the inbox to one workspace.

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;

/// Query parameters scoping an account's notifications to one workspace.
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AccountNotificationsQuery {
    /// Keep only the notifications about this workspace (workspace id). Omit
    /// for every workspace.
    pub workspace: Option<Uuid>,
}
