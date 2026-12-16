//! Typed workspace settings: the structured view of the `workspaces.settings`
//! JSONB column.
//!
//! Every configurable workspace preference lives here rather than as its own
//! column, so adding a setting never touches the schema. Data-retention rules
//! are one such setting (see [`RetentionSettings`]). The data layer stores
//! the column as raw JSON; the server owns its shape, so a setting can hold an
//! engine type such as the [`HiddenContentPolicy`].

use elide_runtime::elide::codec::pdf::RasterMode;
use elide_runtime::elide::content::HiddenContentPolicy;
use nvisy_postgres::PgConn;
use nvisy_postgres::model::Workspace;
use nvisy_postgres::query::WorkspaceRepository;
use nvisy_postgres::types::{Json, Retention, RetentionOverride, RetentionScope};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::response::{Error, Resource, Result};

/// How a workspace's document pages are rasterised to images for OCR during
/// detection.
///
/// A workspace-level policy over the engine's per-run raster mode: `Auto` lets
/// the engine decide from the text layer, `Always` renders every page (for
/// documents with unreliable text layers — scans, watermarks), and `Never`
/// relies on the text layer only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RasterPolicy {
    /// Extract the text layer where present and rasterise only pages that lack it.
    #[default]
    Auto,
    /// Always render every page to images, ignoring any text layer.
    #[serde(alias = "force")]
    Always,
    /// Rely on the text layer only; never rasterise pages.
    Never,
}

impl From<RasterPolicy> for RasterMode {
    /// The engine's per-detection page-rasterisation mode for `policy`.
    fn from(policy: RasterPolicy) -> Self {
        match policy {
            RasterPolicy::Auto => Self::Auto,
            RasterPolicy::Always => Self::always(),
            RasterPolicy::Never => Self::Never,
        }
    }
}

/// Retention for every scope. Missing fields default to [`Retention::Ephemeral`],
/// so an empty settings blob deletes each class of data once the processing
/// window has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct RetentionSettings {
    /// Retention for uploaded/imported source documents.
    pub original_documents: Retention,
    /// Retention for generated redacted documents.
    pub redacted_documents: Retention,
    /// Retention for detection reports, applied reports and certificates.
    pub reports: Retention,
    /// Retention for enrichment intermediates (OCR layout, transcript).
    pub intermediates: Retention,
}

impl RetentionSettings {
    /// The retention configured for `scope`.
    #[must_use]
    pub fn get(&self, scope: RetentionScope) -> Retention {
        match scope {
            RetentionScope::OriginalDocuments => self.original_documents,
            RetentionScope::RedactedDocuments => self.redacted_documents,
            RetentionScope::Reports => self.reports,
            RetentionScope::Intermediates => self.intermediates,
        }
    }

    /// The effective retention for `scope`: a detection's retention override wins
    /// over this workspace baseline; data with no override passes `None`.
    #[must_use]
    pub fn resolve(
        &self,
        scope: RetentionScope,
        override_: Option<&RetentionOverride>,
    ) -> Retention {
        override_
            .and_then(|over| over.get(scope))
            .unwrap_or_else(|| self.get(scope))
    }
}

/// A workspace's review approval policy: who may approve, how many approvals a
/// review needs before it is signed off, whether a redaction needs one, and
/// whether its file waits for one.
///
/// The defaults reproduce the minimal behaviour — a single approver, the author
/// allowed, reviews optional, downloads ungated — so a workspace that configures
/// nothing behaves as if reviews are a plain single sign-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewSettings {
    /// Whether the author of a review may cast an approval on it. `false` gives
    /// lightweight separation-of-duties (someone other than the author must approve).
    pub author_can_approve: bool,
    /// How many distinct reviewers must approve before a review reaches `approved`.
    /// `1` is a single sign-off; `2` or more is a multi-party rule, which makes the
    /// `partially_approved` state reachable. Clamped to at least 1 when read.
    pub min_approvals: u32,
    /// Whether every redaction needs an approved review before it is final: one
    /// no review has approved yet reads as needing review, even with no review
    /// open.
    pub required: bool,
    /// Whether a redacted file can be downloaded only once a review has
    /// approved its redaction, and not once another redaction replaced it.
    pub gate_downloads: bool,
}

impl Default for ReviewSettings {
    fn default() -> Self {
        Self {
            author_can_approve: true,
            min_approvals: 1,
            required: false,
            gate_downloads: false,
        }
    }
}

impl ReviewSettings {
    /// The number of distinct approvals a review needs, always at least 1 (a stored
    /// `0` would otherwise approve a review with no approvals at all).
    #[must_use]
    pub fn required_approvals(&self) -> u32 {
        self.min_approvals.max(1)
    }
}

/// Typed workspace settings, the JSON stored in the `workspaces.settings` column.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceSettings {
    /// How document pages are rasterised for OCR during detection.
    #[serde(alias = "ocr")]
    pub raster: RasterPolicy,
    /// Data-retention rules for the workspace.
    pub retention: RetentionSettings,
    /// The review approval policy (who may approve, how many approvals are needed).
    pub review: ReviewSettings,
    /// A soft per-file upload cap in bytes: an upload larger than this is
    /// rejected for this workspace. `None` imposes no workspace-specific cap.
    ///
    /// The server-wide hard limit still applies regardless; the effective cap is
    /// the smaller of the two.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_upload_bytes: Option<u64>,
    /// What becomes of a document's hidden content in a detection that sets no
    /// policy of its own. Unset, all hidden content is stripped.
    pub hidden_content: HiddenContentPolicy,
}

impl WorkspaceSettings {
    /// Reads `workspace`'s stored settings. A field that no longer decodes falls
    /// back to its default alone, so one stale setting never resets another.
    #[must_use]
    pub fn of(workspace: &Workspace) -> Self {
        workspace.settings.clone().cast::<Self>().or_default()
    }

    /// Loads the settings of the workspace `workspace_id`.
    ///
    /// # Errors
    ///
    /// `NotFound` if the workspace does not exist, or a database error.
    pub async fn load(conn: &mut PgConn, workspace_id: Uuid) -> Result<Self> {
        let workspace = conn
            .find_workspace_by_id(workspace_id)
            .await?
            .ok_or_else(|| Error::not_found(Resource::Workspace))?;
        Ok(Self::of(&workspace))
    }

    /// The settings as the `workspaces.settings` column stores them.
    #[must_use]
    pub fn to_column(&self) -> Json<serde_json::Value> {
        Json::encode(self).cast()
    }

    /// The effective per-file upload limit in bytes: the smaller of this
    /// workspace's own soft cap (the hard limit when it set none) and the
    /// server-wide `hard_max_upload_bytes`. Always a concrete number a client can
    /// enforce.
    #[must_use]
    pub fn effective_max_upload_bytes(&self, hard_max_upload_bytes: u64) -> u64 {
        self.max_upload_bytes.map_or(hard_max_upload_bytes, |soft| {
            soft.min(hard_max_upload_bytes)
        })
    }

    /// Returns these settings with `max_upload_bytes` replaced by the effective
    /// per-file limit for `hard_max_upload_bytes`, so a response always exposes a
    /// single concrete cap a client can enforce rather than the raw soft value.
    #[must_use]
    pub fn resolved(mut self, hard_max_upload_bytes: u64) -> Self {
        self.max_upload_bytes = Some(self.effective_max_upload_bytes(hard_max_upload_bytes));
        self
    }
}

#[cfg(test)]
mod tests {
    use nvisy_postgres::types::Retention;
    use serde_json::json;

    use super::*;

    /// Wraps a raw JSON value as a settings column for `or_default` testing.
    fn column(value: serde_json::Value) -> Json<WorkspaceSettings> {
        Json::from_raw(value)
    }

    #[test]
    fn empty_settings_blob_is_default() {
        let settings = column(json!({})).or_default();
        assert_eq!(settings.raster, RasterPolicy::Auto);
        assert_eq!(settings.retention, RetentionSettings::default());
    }

    #[test]
    fn a_stale_field_falls_back_alone() {
        let settings = column(json!({
            "review": { "minApprovals": 3 },
            "retention": {
                "originalDocuments": { "mode": "persistent", "days": 30 },
                "reports": { "mode": "fixed", "days": 30 },
            },
        }))
        .or_default();
        assert_eq!(settings.review.min_approvals, 3, "valid fields are kept");
        assert_eq!(
            settings.retention.original_documents,
            Retention::Persistent { days: 30 },
            "a valid sibling scope is kept",
        );
        assert_eq!(
            settings.retention.reports,
            Retention::default(),
            "only the stale scope resets",
        );
    }

    #[test]
    fn malformed_settings_blob_falls_back_to_default() {
        let settings = column(json!({ "retention": "nonsense" })).or_default();
        assert_eq!(settings.raster, RasterPolicy::Auto);
        assert_eq!(settings.retention, RetentionSettings::default());
    }

    #[test]
    fn raster_policy_defaults_to_auto_and_round_trips() {
        assert_eq!(column(json!({})).or_default().raster, RasterPolicy::Auto);
        let settings = WorkspaceSettings {
            raster: RasterPolicy::Always,
            ..Default::default()
        };
        assert_eq!(Json::encode(&settings).or_default(), settings);
    }

    #[test]
    fn max_upload_bytes_round_trips() {
        let settings = WorkspaceSettings {
            max_upload_bytes: Some(25 * 1024 * 1024),
            ..Default::default()
        };
        assert_eq!(Json::encode(&settings).or_default(), settings);
    }

    #[test]
    fn legacy_ocr_field_and_force_variant_still_deserialize() {
        // Settings persisted before the `ocr`/`force` rename must keep their
        // behaviour: the `ocr` key aliases `raster`, and `force` aliases `always`.
        let settings = column(json!({ "ocr": "force" })).or_default();
        assert_eq!(settings.raster, RasterPolicy::Always);

        let settings = column(json!({ "ocr": "never" })).or_default();
        assert_eq!(settings.raster, RasterPolicy::Never);
    }

    #[test]
    fn effective_max_upload_bytes_is_the_smaller_of_soft_and_hard() {
        let hard = 12 * 1024 * 1024;

        // No soft cap: the hard limit governs.
        let settings = WorkspaceSettings::default();
        assert_eq!(settings.effective_max_upload_bytes(hard), hard);

        // Soft cap below the hard limit wins.
        let settings = WorkspaceSettings {
            max_upload_bytes: Some(8 * 1024 * 1024),
            ..Default::default()
        };
        assert_eq!(settings.effective_max_upload_bytes(hard), 8 * 1024 * 1024);

        // Soft cap above the hard limit is clamped to it.
        let settings = WorkspaceSettings {
            max_upload_bytes: Some(64 * 1024 * 1024),
            ..Default::default()
        };
        assert_eq!(settings.effective_max_upload_bytes(hard), hard);
    }

    #[test]
    fn resolve_prefers_override() {
        let workspace = RetentionSettings {
            redacted_documents: Retention::Persistent { days: 30 },
            ..Default::default()
        };
        let over = RetentionOverride {
            redacted_documents: Some(Retention::Ephemeral),
            ..Default::default()
        };
        // Override wins when set.
        assert_eq!(
            workspace.resolve(RetentionScope::RedactedDocuments, Some(&over)),
            Retention::Ephemeral,
        );
        // Workspace baseline applies when there is no override.
        assert_eq!(
            workspace.resolve(RetentionScope::RedactedDocuments, None),
            Retention::Persistent { days: 30 },
        );
        // A scope the override leaves unset inherits the workspace value (here the
        // default, which is Ephemeral).
        assert_eq!(
            workspace.resolve(RetentionScope::Reports, Some(&over)),
            Retention::Ephemeral,
        );
    }

    #[test]
    fn original_documents_ignore_override() {
        let workspace = RetentionSettings {
            original_documents: Retention::Persistent { days: 30 },
            ..Default::default()
        };
        // Original documents are ingested, not produced by a detection, so an
        // override never applies — the workspace baseline always wins.
        assert_eq!(
            workspace.resolve(
                RetentionScope::OriginalDocuments,
                Some(&RetentionOverride::default())
            ),
            Retention::Persistent { days: 30 },
        );
    }
}
