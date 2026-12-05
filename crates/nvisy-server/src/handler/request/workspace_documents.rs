//! Document request types.

use std::borrow::Cow;
use std::collections::BTreeSet;

use derive_more::{AsRef, Into};
use elide_runtime::elide::codec::FormatRegistry;
use garde::Validate;
use nvisy_postgres::model;
use nvisy_postgres::types::{DocumentKind, DocumentStage};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::input::ListDocumentsInput;
use crate::extract::normalize::trimmed_opt;
use crate::extract::validators::NonBlank;
use crate::handler::utility::DocumentHash;
use crate::service::format_modality;

/// Request to update document metadata.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct UpdateWorkspaceDocument {
    /// New display name for the document.
    #[serde(default, deserialize_with = "trimmed_opt")]
    #[garde(length(chars, min = 1, max = 255), pattern(NonBlank))]
    pub display_name: Option<String>,
    /// Updated metadata.
    pub metadata: Option<serde_json::Value>,
}

impl From<UpdateWorkspaceDocument> for model::UpdateWorkspaceDocument {
    fn from(request: UpdateWorkspaceDocument) -> Self {
        Self {
            display_name: request.display_name,
            metadata: request.metadata,
            ..Default::default()
        }
    }
}

/// Request to delete several documents in one call.
///
/// The `100`-id cap bounds the work one call fans out into: the resolve query and
/// the delete transaction.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, Validate, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[garde(allow_unvalidated)]
pub struct DeleteWorkspaceDocuments {
    /// Ids of the documents to delete. Ids that are unknown, already deleted, or
    /// in another workspace are skipped rather than failing the request.
    #[garde(length(min = 1, max = 100))]
    pub document_ids: Vec<Uuid>,
}

/// Defines a transparent string newtype whose `OpenAPI` schema enumerates the
/// values the built-in codec registry supports, so the API advertises exactly
/// which values are accepted (each is validated again at request time).
///
/// The extractor closure maps each registered format to the strings it
/// contributes; the schema `enum` is their sorted, de-duplicated union.
macro_rules! registry_token {
    ($(#[$meta:meta])* $name:ident => $desc:literal, |$format:ident| $values:expr) => {
        $(#[$meta])*
        #[must_use]
        #[derive(Debug, Clone, Serialize, Deserialize, AsRef, Into)]
        #[serde(transparent)]
        #[as_ref(str)]
        pub struct $name(String);

        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
                let values: Vec<String> = FormatRegistry::with_builtin()
                    .iter()
                    .flat_map(|$format| $values)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                schemars::json_schema!({
                    "type": "string",
                    "enum": values,
                    "description": $desc,
                })
            }
        }
    };
}

registry_token!(
    /// A file-extension filter token (`pdf`, `png`).
    FormatToken => "A supported file extension.",
    |format| format.extensions().iter().map(|e| e.as_ref().to_owned())
);

registry_token!(
    /// A modality filter token (`text`, `tabular`, `image`, `audio`).
    ModalityToken => "A supported document modality.",
    |format| format_modality(format.id().as_str()).map(|modality| modality.as_str().to_owned())
);

/// Query parameters for listing documents.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkspaceDocuments {
    /// Filter by document role (`original`, `redacted`), one or more. Omit to
    /// list originals only: a redacted file is reached through its redaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Vec<DocumentKind>>,
    /// Filter by workflow stage, one or more. Matches originals only: a
    /// redacted document has no stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<Vec<DocumentStage>>,
    /// Search the display name or original filename (case-insensitive).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Filter by file extension. Each entry expands to its format's full
    /// extension set (so `jpg` also matches `jpeg`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<FormatToken>>,
    /// Filter by modality (`text`, `tabular`, `image`, `audio`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<Vec<ModalityToken>>,
    /// Filter to documents whose content is exactly this SHA-256. Lets a client
    /// check whether identical content already exists in the workspace before
    /// uploading it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<DocumentHash>,
}

impl From<ListWorkspaceDocuments> for ListDocumentsInput {
    fn from(query: ListWorkspaceDocuments) -> Self {
        ListDocumentsInput {
            kinds: Some(query.kind.unwrap_or_else(|| vec![DocumentKind::Original])),
            stages: query.stage,
            search: query.search,
            formats: query
                .formats
                .map(|t| t.into_iter().map(Into::into).collect()),
            modality: query
                .modality
                .map(|t| t.into_iter().map(Into::into).collect()),
            hash: query.hash.as_ref().map(DocumentHash::to_bytes),
        }
    }
}

/// Query parameters for counting a workspace's originals by stage: the list's
/// filters that narrow which documents are counted.
#[must_use]
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CountWorkspaceDocumentStages {
    /// Search the display name or original filename (case-insensitive).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search: Option<String>,
    /// Filter by file extension. Each entry expands to its format's full
    /// extension set (so `jpg` also matches `jpeg`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<FormatToken>>,
    /// Filter by modality (`text`, `tabular`, `image`, `audio`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modality: Option<Vec<ModalityToken>>,
}

impl From<CountWorkspaceDocumentStages> for ListDocumentsInput {
    fn from(query: CountWorkspaceDocumentStages) -> Self {
        ListDocumentsInput {
            kinds: Some(vec![DocumentKind::Original]),
            stages: None,
            search: query.search,
            formats: query
                .formats
                .map(|t| t.into_iter().map(Into::into).collect()),
            modality: query
                .modality
                .map(|t| t.into_iter().map(Into::into).collect()),
            hash: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter schemas must advertise the registry's supported values as an
    /// `OpenAPI` `enum`, so the API contract stays in sync with what the
    /// deployment actually accepts.
    #[test]
    fn filter_schemas_enumerate_supported_values() {
        let mut generator = SchemaGenerator::default();

        let formats = FormatToken::json_schema(&mut generator);
        let formats = formats.as_value()["enum"]
            .as_array()
            .expect("format schema has an enum");
        assert!(formats.iter().any(|v| v == "png"));
        assert!(formats.iter().any(|v| v == "txt"));

        let modalities = ModalityToken::json_schema(&mut generator);
        let modalities = modalities.as_value()["enum"]
            .as_array()
            .expect("modality schema has an enum");
        assert!(modalities.iter().any(|v| v == "text"));
        assert!(modalities.iter().any(|v| v == "image"));
    }
}
