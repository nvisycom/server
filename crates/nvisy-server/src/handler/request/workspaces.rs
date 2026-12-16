//! Workspace request types.
//!
//! This module provides request DTOs for workspace management operations including
//! creation, updates, and archival. All request types support JSON serialization
//! and validation.

use garde::Validate;
use nvisy_postgres::model::{
    NewWorkspace, UpdateWorkspace as UpdateWorkspaceModel, UpdateWorkspaceMember,
};
use nvisy_postgres::types::{Handle, NotificationEvent};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::WorkspaceSettings;
use crate::extract::normalize::{trimmed, trimmed_opt};
use crate::extract::validators::NonBlank;
use crate::response::{ErrorKind, Result};

/// Request payload for creating a new workspace.
///
/// Creates a new workspace with the specified configuration. The creator is
/// automatically added as an owner of the workspace.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct CreateWorkspace {
    /// Display name of the workspace (2-32 characters).
    #[serde(deserialize_with = "trimmed")]
    #[garde(length(min = 2, max = 32, chars), pattern(NonBlank))]
    pub display_name: String,
    /// Optional handle. Derived from the display name when omitted.
    pub handle: Option<Handle>,
    /// Optional description of the workspace (max 500 characters).
    #[garde(length(max = 500, chars))]
    pub description: Option<String>,
    /// Workspace settings (approval requirement, data-retention rules). Defaults
    /// to requiring approval and ephemeral retention for every class of data when
    /// omitted.
    pub settings: Option<WorkspaceSettings>,
}

impl CreateWorkspace {
    /// Converts this request into a [`NewWorkspace`] model for database insertion.
    ///
    /// The handle is the caller-provided one, or derived from the display name.
    /// The returned handle is only the *preferred* value; the repository resolves
    /// collisions with a numeric suffix on insert.
    ///
    /// # Arguments
    ///
    /// * `account_id` - The ID of the account creating the workspace (becomes the owner).
    ///
    /// # Errors
    ///
    /// Returns `BadRequest` if no handle was given and the display name has no
    /// handle-able characters.
    pub fn into_model(self, account_id: Uuid) -> Result<NewWorkspace> {
        let handle = match self.handle {
            Some(handle) => handle,
            None => Handle::derive(&self.display_name).ok_or_else(|| {
                ErrorKind::BadRequest
                    .with_message("Could not derive a handle from the display name; provide one")
            })?,
        };

        Ok(NewWorkspace {
            display_name: self.display_name,
            handle,
            description: self.description,
            avatar_url: None,
            metadata: None,
            settings: self.settings.map(|settings| settings.to_column()),
            created_by: account_id,
        })
    }
}

/// Request payload to update an existing workspace.
///
/// All fields are optional; only provided fields will be updated. The handle is
/// immutable and set at creation, so it cannot be changed here.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct UpdateWorkspace {
    /// New display name for the workspace (2-32 characters).
    #[serde(default, deserialize_with = "trimmed_opt")]
    #[garde(length(min = 2, max = 32, chars), pattern(NonBlank))]
    pub display_name: Option<String>,
    /// New description for the workspace (max 500 characters).
    #[garde(length(max = 500, chars))]
    pub description: Option<String>,
    /// Replacement workspace settings (approval requirement, data-retention
    /// rules). When omitted, settings are left unchanged.
    pub settings: Option<WorkspaceSettings>,
}

impl UpdateWorkspace {
    /// Converts this request into the database update model, encoding replacement
    /// settings to JSON where present.
    ///
    /// # Errors
    ///
    /// Never returns `Err`; the `Result` return type is kept for signature
    /// consistency with the other request-to-model conversions.
    pub fn into_model(self) -> Result<UpdateWorkspaceModel> {
        Ok(UpdateWorkspaceModel {
            display_name: self.display_name,
            description: self.description.map(Some),
            settings: self.settings.map(|settings| settings.to_column()),
            ..Default::default()
        })
    }
}

/// Request payload for updating notification settings.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema, Validate)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct UpdateWorkspaceNotificationSettings {
    /// Whether to send email notifications.
    pub notify_via_email: Option<bool>,
    /// Notification events to receive in-app.
    pub notification_events_app: Option<Vec<NotificationEvent>>,
    /// Notification events to receive via email.
    pub notification_events_email: Option<Vec<NotificationEvent>>,
}

impl UpdateWorkspaceNotificationSettings {
    pub fn into_model(self) -> UpdateWorkspaceMember {
        UpdateWorkspaceMember {
            notify_via_email: self.notify_via_email,
            notification_events_app: self
                .notification_events_app
                .map(|events| events.into_iter().map(Some).collect()),
            notification_events_email: self
                .notification_events_email
                .map(|events| events.into_iter().map(Some).collect()),
            ..Default::default()
        }
    }
}
