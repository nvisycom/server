//! Detection report handlers: list a detection's entities, read one entity with
//! its trail, export its report, and read the enrichment intermediates it
//! extracted.
//!
//! Once a detection is complete, the entities it kept can be listed for review
//! without their audit trails, any one entity read with its trail, its whole
//! report (the decrypted `PendingReport` of detected findings, trails included)
//! downloaded as JSON or a zip of CSV tables, and the enrichment intermediates
//! (an image's OCR layout, an audio clip's transcript) read for client-side
//! search and entity addition. The detection lifecycle itself (create, list,
//! redact) lives in [`detections`].
//!
//! [`detections`]: super::detections

use aide::axum::ApiRouter;
use aide::axum::routing::get_with;
use aide::transform::TransformOperation;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, HeaderName};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum_extra::TypedHeader;
use axum_extra::headers::{ETag, IfNoneMatch};
use elide_runtime::PendingReport;
use elide_runtime::elide::audit::AuditDigest;
use elide_runtime::elide::report::{Artifacts, PartEntity};
use elide_runtime::export::ExportCsv;
use elide_runtime::review::ReportSummary;
use uuid::Uuid;

use crate::domain;
use crate::extract::{Authorized, Json, Path, Query, markers};
use crate::handler::request::{
    DetectionEntityPathParams, ExportFormat, ExportQuery, WorkspaceDetectionPathParams,
};
use crate::handler::utility::{CacheDocs, DownloadDocs};
use crate::response::{Error, ErrorKind, ErrorResponse, Result, attachment_headers};
use crate::service::ServiceState;

/// Tracing target for detection report operations.
const TRACING_TARGET: &str = "nvisy_server::handler::detection_reports";

/// Headers that let a client cache a response derived from a detection's report.
type ReportCaching = (TypedHeader<ETag>, [(HeaderName, HeaderValue); 1]);

/// Whether a client's cached copy of a response derived from a report is stale.
enum Revalidation {
    /// The client's copy is current: send this `304 Not Modified`.
    Unchanged(Response),
    /// The client has no current copy: send the response with these headers.
    Changed(ReportCaching),
}

impl Revalidation {
    /// `Unchanged` (a `304 Not Modified`) when `if_none_match` names `etag`,
    /// otherwise `Changed` with the headers to send.
    ///
    /// Both carry the tag with `Cache-Control: private, no-cache`, so the
    /// client revalidates each time.
    fn of(etag: ETag, if_none_match: Option<&IfNoneMatch>) -> Self {
        let unchanged = if_none_match.is_some_and(|known| !known.precondition_passes(&etag));
        let caching = (
            TypedHeader(etag),
            [(CACHE_CONTROL, HeaderValue::from_static("private, no-cache"))],
        );
        if unchanged {
            tracing::debug!(target: TRACING_TARGET, "Report-derived response not modified");
            return Self::Unchanged((StatusCode::NOT_MODIFIED, caching).into_response());
        }
        Self::Changed(caching)
    }
}

/// The tag of everything derived from the stored report with `digest`.
///
/// A stored report never changes, so its recorded digest tags it without a
/// load.
fn report_etag(digest: &AuditDigest) -> ETag {
    format!("\"{digest}\"")
        .parse()
        .expect("a quoted hex digest is a valid entity tag")
}

/// The tag of one entity of the stored report with `digest`.
///
/// It adds the entity's id to the report's tag: a client holds it only from a
/// response that found the entity, which the unchanged report still holds,
/// while the report's own tag cannot stand in for an entity it lacks.
fn entity_etag(digest: &AuditDigest, entity_id: Uuid) -> ETag {
    format!("\"{digest}-{entity_id}\"")
        .parse()
        .expect("a quoted hex digest and uuid is a valid entity tag")
}

/// Lists the entities the detection kept, without their audit trails, for
/// review.
///
/// Fetches and decrypts the engine's `PendingReport` from the reports bucket and
/// summarizes its report. Available once the detection is complete. Requires
/// `DownloadReports`.
///
/// A stored report never changes, so the response carries its recorded digest
/// as an `ETag` and asks the client to revalidate it (`no-cache`). A request
/// whose `If-None-Match` names that tag gets `304 Not Modified` before the
/// report is loaded.
#[tracing::instrument(
    skip_all,
    fields(
        detection_id = %path_params.detection_id,
    )
)]
async fn list_detection_entities(
    State(detections): State<domain::WorkspaceDetectionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<WorkspaceDetectionPathParams>,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
) -> Result<Response> {
    tracing::debug!(target: TRACING_TARGET, "Listing detection entities");

    let workspace_id = authz.workspace.id;
    let detection_id = path_params.detection_id.as_uuid();

    let digest = detections.report_digest(workspace_id, detection_id).await?;
    let if_none_match = if_none_match.as_ref().map(|TypedHeader(known)| known);
    let caching = match Revalidation::of(report_etag(&digest), if_none_match) {
        Revalidation::Unchanged(response) => return Ok(response),
        Revalidation::Changed(caching) => caching,
    };

    let pending = detections.report(workspace_id, detection_id).await?;
    // The report was written by this engine, so a part it cannot summarize is
    // a fault on our side, not in the request.
    let summary = ReportSummary::of(&pending.report).map_err(|err| {
        ErrorKind::InternalServerError
            .with_message("Failed to summarize the detection's findings")
            .with_context(err.to_string())
    })?;

    tracing::debug!(target: TRACING_TARGET, "Detection entities listed");

    Ok((caching, Json(summary)).into_response())
}

fn list_detection_entities_docs(op: TransformOperation) -> TransformOperation {
    op.summary("List detection entities")
        .description(
            "Returns what detection found, without reviewer edits: the report's parts in \
             path order, each with the entities detection kept, without their audit trails. \
             Each entity says what it is and where, whether a reviewer suppressed it, and its \
             `origins` (each detection that found it). Entities detection dropped are left out; \
             the full report, trails included, is the report download. The edits are stored on \
             the detection (`edits`) and applied at redact time.\n\nA stored report never \
             changes: the response carries an `ETag` and `Cache-Control: private, no-cache`, \
             and a request sending that tag in `If-None-Match` gets `304 Not Modified` \
             without the body.",
        )
        .cached_response::<Json<ReportSummary>>(
            "The entities match the `If-None-Match` tag; no body.",
        )
        .response::<409, Json<ErrorResponse>>()
}

/// Returns one entity of the detection's report with its audit trail.
///
/// Finds the entity in any part, including an entity detection dropped, so a
/// reviewer can see why it was dropped. Caches like the entity list, under a
/// tag of the report's digest and the entity's id, so an unknown entity is a
/// 404 whatever tag the request sends. Requires `DownloadReports`.
#[tracing::instrument(
    skip_all,
    fields(
        detection_id = %path_params.detection_id,
        entity_id = %path_params.entity_id,
    )
)]
async fn get_detection_entity(
    State(detections): State<domain::WorkspaceDetectionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<DetectionEntityPathParams>,
    if_none_match: Option<TypedHeader<IfNoneMatch>>,
) -> Result<Response> {
    tracing::debug!(target: TRACING_TARGET, "Getting detection entity");

    let workspace_id = authz.workspace.id;
    let detection_id = path_params.detection_id.as_uuid();

    let digest = detections.report_digest(workspace_id, detection_id).await?;
    let etag = entity_etag(&digest, path_params.entity_id);
    let if_none_match = if_none_match.as_ref().map(|TypedHeader(known)| known);
    let caching = match Revalidation::of(etag, if_none_match) {
        Revalidation::Unchanged(response) => return Ok(response),
        Revalidation::Changed(caching) => caching,
    };

    let pending = detections.report(workspace_id, detection_id).await?;
    let found = pending
        .report
        .parts()
        .find(path_params.entity_id)
        .ok_or_else(|| ErrorKind::NotFound.with_message("The detection has no such entity"))?;

    tracing::debug!(target: TRACING_TARGET, "Detection entity retrieved");

    // The entity borrows the report, so it is serialized before the report drops.
    Ok((caching, Json(found)).into_response())
}

fn get_detection_entity_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Get detection entity")
        .description(
            "Returns one entity of the detection's report, as in the full report: what it is and \
             where, its state, and its audit trail. `id` is the path of the part holding it and \
             `modality` that part's modality. Entities detection dropped are found too. Caches \
             like the entity list, under an `ETag` of its own: a request sending it in \
             `If-None-Match` gets `304 Not Modified` without the body.",
        )
        .cached_response::<Json<PartEntity<'static>>>(
            "The entity matches the `If-None-Match` tag; no body.",
        )
        .response::<404, Json<ErrorResponse>>()
        .response::<409, Json<ErrorResponse>>()
}

/// Returns the detection's enrichment intermediates — an image's OCR layout, an
/// audio clip's transcript, tokenized text — as the content the analysis
/// extracted, so a client can search it and add entities the analysis missed.
///
/// Available only for a detection whose analysis enriched (ran an enricher for a
/// group); a detection with no enrichment has none — 404. Requires
/// `DownloadOriginalDocuments`, since intermediates carry the original document's
/// content.
#[tracing::instrument(
    skip_all,
    fields(
        detection_id = %path_params.detection_id,
    )
)]
async fn get_detection_intermediates(
    State(detections): State<domain::WorkspaceDetectionService>,
    authz: Authorized<markers::DownloadOriginalDocuments>,
    Path(path_params): Path<WorkspaceDetectionPathParams>,
) -> Result<Json<Artifacts>> {
    tracing::debug!(target: TRACING_TARGET, "Getting detection intermediates");

    let intermediates = detections
        .intermediates(authz.workspace.id, path_params.detection_id.as_uuid())
        .await?;

    tracing::debug!(target: TRACING_TARGET, "Detection intermediates retrieved");

    Ok(Json(intermediates))
}

fn get_detection_intermediates_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Get detection intermediates")
        .description(
            "Returns the detection's enrichment intermediates — an image's OCR layout, an audio \
             clip's transcript, or tokenized text — as an object with a `parts` list, each part \
             carrying its path `id`, `modality`, and the extracted `artifact`, so a client can \
             search the content and add entities the analysis missed. A detection whose analysis \
             ran no enricher has no intermediates (404).",
        )
        .response::<200, Json<Artifacts>>()
        .response::<401, Json<ErrorResponse>>()
        .response::<403, Json<ErrorResponse>>()
        .response::<404, Json<ErrorResponse>>()
}

/// Downloads a detection's report as a file, in the requested `format`.
///
/// `json` yields a pretty-printed JSON file with the full structure — body,
/// parts, context, and each entity's provenance chain. `csv` (the default)
/// yields a zip of `entities.csv`, `trail.csv`, and `reviews.csv`, which
/// join on `entity_id`. Requires `DownloadReports` permission.
#[tracing::instrument(
    skip_all,
    fields(
        detection_id = %path_params.detection_id,
        format = ?query.format,
    )
)]
async fn download_detection_report(
    State(detections): State<domain::WorkspaceDetectionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<WorkspaceDetectionPathParams>,
    Query(query): Query<ExportQuery>,
) -> Result<(HeaderMap, Body)> {
    tracing::debug!(target: TRACING_TARGET, "Downloading detection report");

    let detection_id = path_params.detection_id.as_uuid();
    let pending = detections.report(authz.workspace.id, detection_id).await?;

    let (content_type, filename, body) = match query.format {
        ExportFormat::Json => {
            let buffer = serde_json::to_vec_pretty(&pending).map_err(|err| {
                ErrorKind::InternalServerError
                    .with_message("Failed to export report as JSON")
                    .with_context(err.to_string())
            })?;
            (
                "application/json",
                format!("report-{detection_id}.json"),
                buffer,
            )
        }
        ExportFormat::Csv => {
            let archive = build_report_csv_zip(&pending)?;
            (
                "application/zip",
                format!("report-{detection_id}.csv.zip"),
                archive,
            )
        }
    };

    let headers = attachment_headers(
        &filename,
        HeaderValue::from_static(content_type),
        u64::try_from(body.len()).unwrap_or(u64::MAX),
    );

    tracing::debug!(target: TRACING_TARGET, "Detection report exported");
    Ok((headers, Body::from(body)))
}

fn download_detection_report_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Download detection report")
        .description(
            "Downloads the detection's report as a file. `format` is `csv` (default) — a zip of \
             entities.csv, trail.csv, and reviews.csv — or `json`, a pretty-printed JSON file.",
        )
        .download_response(
            "The detection's exported report.",
            &["application/zip", "application/json"],
        )
        .response::<409, Json<ErrorResponse>>()
}

/// Bundles the report's CSV tables into an in-memory zip archive.
///
/// The engine's export writes one deflate-compressed CSV per table
/// (`entities.csv`, `trail.csv`, `reviews.csv`), all joining on `entity_id`.
fn build_report_csv_zip(report: &PendingReport) -> Result<Vec<u8>> {
    let mut archive = std::io::Cursor::new(Vec::new());
    report.write_zip(&mut archive).map_err(archive_error)?;
    Ok(archive.into_inner())
}

/// Maps a report-archive build failure — CSV serialization, zip, or IO — to an
/// internal error.
fn archive_error(error: impl std::fmt::Display) -> Error {
    ErrorKind::InternalServerError
        .with_message("Failed to build report archive")
        .with_context(error.to_string())
}

/// Builds the detection report routes.
pub fn routes() -> ApiRouter<ServiceState> {
    ApiRouter::new()
        .api_route(
            "/workspaces/{workspaceId}/detections/{detectionId}/entities",
            get_with(list_detection_entities, list_detection_entities_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/detections/{detectionId}/entities/{entityId}",
            get_with(get_detection_entity, get_detection_entity_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/detections/{detectionId}/report",
            get_with(download_detection_report, download_detection_report_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/detections/{detectionId}/intermediates",
            get_with(
                get_detection_intermediates,
                get_detection_intermediates_docs,
            ),
        )
        .with_path_items(|item| item.tag("Detections"))
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum_extra::headers::{ETag, IfNoneMatch};
    use elide_runtime::elide::audit::AuditDigest;
    use uuid::Uuid;

    use super::{Revalidation, entity_etag, report_etag};

    fn if_none_match(tag: &ETag) -> IfNoneMatch {
        IfNoneMatch::from(tag.clone())
    }

    #[test]
    fn an_entity_has_its_own_tag() {
        let digest = AuditDigest::from_bytes([7; 32]);
        let report = report_etag(&digest);
        let entity = entity_etag(&digest, Uuid::nil());
        assert_ne!(report, entity);
        assert_ne!(entity, entity_etag(&digest, Uuid::max()),);
    }

    #[test]
    fn only_the_current_tag_is_unchanged() {
        let digest = AuditDigest::from_bytes([7; 32]);
        let current = report_etag(&digest);
        let other = entity_etag(&digest, Uuid::nil());

        let Revalidation::Unchanged(response) =
            Revalidation::of(current.clone(), Some(&if_none_match(&current)))
        else {
            panic!("the current tag is unchanged");
        };
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert!(matches!(
            Revalidation::of(current.clone(), Some(&if_none_match(&other))),
            Revalidation::Changed(_),
        ));
        assert!(matches!(
            Revalidation::of(current, None),
            Revalidation::Changed(_),
        ));
    }
}
