//! Redaction handlers: list a detection's redactions, read a redaction's applied
//! report and its certificate, and verify a certificate by its reference.
//!
//! A redaction is produced by `POST /detections/{detectionId}/redactions/` (in
//! [`detections`]); these endpoints read them back.
//!
//! [`detections`]: super::detections

use aide::axum::ApiRouter;
use aide::axum::routing::get_with;
use aide::transform::TransformOperation;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue};
use nvisy_postgres::model::{Workspace, WorkspaceRedaction};
use nvisy_postgres::types::{CursorPage, WithAccountRef};

use crate::domain;
use crate::extract::{Authorized, Json, Path, Query, markers};
use crate::handler::ServiceState;
use crate::handler::request::{
    CertificatePathParams, CursorPagination, WorkspaceDetectionPathParams,
    WorkspaceRedactionPathParams, WorkspaceRedactionsQuery,
};
use crate::handler::response::{
    CertificateVerification, WorkspaceRedactionCertificate, WorkspaceRedactionReport,
    WorkspaceRedactionResult, WorkspaceRedactionsPage, WorkspaceRef,
};
use crate::handler::utility::DownloadDocs;
use crate::response::{ErrorResponse, Result, attachment_headers};

/// Tracing target for redaction operations.
const TRACING_TARGET: &str = "nvisy_server::handler::workspace_redactions";

/// Lists a detection's redactions, most recent first, cursor-paginated.
#[tracing::instrument(
    skip_all,
    fields(
        detection_id = %path_params.detection_id,
    )
)]
async fn list_detection_redactions(
    State(redactions): State<domain::WorkspaceRedactionService>,
    authz: Authorized<markers::ViewDetections>,
    Path(path_params): Path<WorkspaceDetectionPathParams>,
    Query(pagination): Query<CursorPagination>,
) -> Result<Json<WorkspaceRedactionsPage>> {
    tracing::debug!(target: TRACING_TARGET, "Listing detection redactions");

    let workspace = &authz.workspace;
    let page = redactions
        .list_for_detection(
            workspace.id,
            path_params.detection_id.as_uuid(),
            pagination.into_cursor(),
        )
        .await?;
    Ok(Json(redactions_page(workspace, page)))
}

fn list_detection_redactions_docs(op: TransformOperation) -> TransformOperation {
    op.summary("List detection redactions")
        .description(
            "Returns a detection's redactions, most recent first, cursor-paginated. Each \
             redaction is one redact pass with its own reviewer edits, output document, and \
             applied report.",
        )
        .response::<200, Json<WorkspaceRedactionsPage>>()
}

/// Lists all redactions across the workspace, most recent first, cursor-paginated.
///
/// Aggregates redactions from every detection in the workspace, with optional
/// detection and document filters — the document-scoped view a document's
/// redactions tab renders from, without fanning out one request per detection.
/// Requires `ViewDetections`.
#[tracing::instrument(skip_all)]
async fn list_workspace_redactions(
    State(redactions): State<domain::WorkspaceRedactionService>,
    authz: Authorized<markers::ViewDetections>,
    Query(pagination): Query<CursorPagination>,
    Query(query): Query<WorkspaceRedactionsQuery>,
) -> Result<Json<WorkspaceRedactionsPage>> {
    tracing::debug!(target: TRACING_TARGET, "Listing workspace redactions");

    let workspace = &authz.workspace;
    let page = redactions
        .list(workspace.id, pagination.into_cursor(), &query.into())
        .await?;
    Ok(Json(redactions_page(workspace, page)))
}

fn list_workspace_redactions_docs(op: TransformOperation) -> TransformOperation {
    op.summary("List workspace redactions")
        .description(
            "Returns all redactions across the workspace, most recent first, cursor-paginated, \
             with optional detection and document filters. Each redaction is one redact pass \
             with its own reviewer edits, output document, and applied report.",
        )
        .response::<200, Json<WorkspaceRedactionsPage>>()
}

/// Returns a redaction's applied report: what it redacted,
/// each entity's trail from detection to redaction, with the accounts its
/// reviewer events name.
#[tracing::instrument(
    skip_all,
    fields(
        redaction_id = %path_params.redaction_id,
    )
)]
async fn get_redaction_report(
    State(redactions): State<domain::WorkspaceRedactionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<WorkspaceRedactionPathParams>,
) -> Result<Json<WorkspaceRedactionReport>> {
    tracing::debug!(target: TRACING_TARGET, "Getting redaction applied report");

    let report = redactions
        .applied_report(authz.workspace.id, path_params.redaction_id.as_uuid())
        .await?;
    Ok(Json(WorkspaceRedactionReport::from_output(report)))
}

fn get_redaction_report_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Get redaction report")
        .description(
            "Returns the redaction's applied report: what it redacted, \
             each entity's trail running from detection through the reviewer decisions in force \
             at redact time to the redaction that ran on it. Unlike the detection's findings, it \
             is fixed once the redaction is made. Each reviewer event's `by` is the account id of the reviewer who made that \
             decision, and `accounts` resolves every one of them.",
        )
        .response::<200, Json<WorkspaceRedactionReport>>()
        .response::<409, Json<ErrorResponse>>()
}

/// Returns a redaction's certificate: what it withheld and why, with the
/// accounts it names.
#[tracing::instrument(
    skip_all,
    fields(
        redaction_id = %path_params.redaction_id,
    )
)]
async fn get_redaction_certificate(
    State(redactions): State<domain::WorkspaceRedactionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<WorkspaceRedactionPathParams>,
) -> Result<Json<WorkspaceRedactionCertificate>> {
    tracing::debug!(target: TRACING_TARGET, "Getting redaction certificate");

    let certificate = redactions
        .certificate(authz.workspace.id, path_params.redaction_id.as_uuid())
        .await?;
    Ok(Json(WorkspaceRedactionCertificate::from_output(
        certificate,
    )))
}

fn get_redaction_certificate_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Get redaction certificate")
        .description(
            "Returns the certificate the redaction was issued with: what it withheld and what it \
             left visible, and why; the files it read and wrote by digest; the policies it ran \
             under; and each reviewer decision behind it. Its `report` names the applied report \
             it was read from by `id` and `digest`, which matches the redaction's applied report. \
             `status` is where it stands now, as its PDF and its \
             verification show it: `superseded` once a review approved another redaction of the \
             document after this one was made, `complete` once a review approved this one, \
             `needs_review` while a review of the document is open or the workspace requires one, \
             and otherwise `needs_review` only if a finding was left visible because no rule \
             matched it (disclosed as `unchosen`). `approval` is the review state `status` follows (`approved`, `pending`, \
             `untracked`, or `superseded`), which tells an approved release from one nothing was \
             left to check. `activity` is everything that happened to the file, as the PDF prints \
             it: the upload and the detection, which the certificate does not record, each \
             reviewer's decisions, the redaction, and each approval of it by a review that reached \
             its quorum with it. `redacted_by`, each \
             decision's `by`, and each activity's `by` are account ids, which `accounts` \
             resolves. Text callers wrote, such as \
             `document.name` and each decision's `reason`, is carried as written and can hold a \
             withheld value: check it before handing the certificate over.",
        )
        .response::<200, Json<WorkspaceRedactionCertificate>>()
}

/// Downloads a redaction's certificate as a PDF/A-2b document, naming each
/// account by name and email.
#[tracing::instrument(
    skip_all,
    fields(
        redaction_id = %path_params.redaction_id,
    )
)]
async fn download_redaction_certificate(
    State(redactions): State<domain::WorkspaceRedactionService>,
    authz: Authorized<markers::DownloadReports>,
    Path(path_params): Path<WorkspaceRedactionPathParams>,
) -> Result<(HeaderMap, Body)> {
    tracing::debug!(target: TRACING_TARGET, "Downloading redaction certificate");

    let pdf = redactions
        .certificate_pdf(authz.workspace.id, path_params.redaction_id.as_uuid())
        .await?;
    let headers = attachment_headers(
        &pdf.file_name,
        HeaderValue::from_static("application/pdf"),
        u64::try_from(pdf.bytes.len()).unwrap_or(u64::MAX),
    );
    Ok((headers, Body::from(pdf.bytes)))
}

fn download_redaction_certificate_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Download redaction certificate")
        .description(
            "Downloads the redaction's certificate as a PDF/A-2b document to hand over with the \
             redacted file. It shows the certificate's status, summarizes what was withheld by \
             label, and names who uploaded the file, ran the detection, reviewed, redacted, and \
             approved it by name and email. The file name \
             and reviewers' reasons are printed as written and can hold a withheld value: check \
             them before handing it over.",
        )
        .download_response("The redaction's certificate.", &["application/pdf"])
}

/// Verifies a certificate by the reference printed on it, for anyone holding
/// it: no account is needed.
#[tracing::instrument(
    skip_all,
    fields(
        reference = %path_params.reference,
    )
)]
async fn verify_certificate(
    State(redactions): State<domain::WorkspaceRedactionService>,
    Path(path_params): Path<CertificatePathParams>,
) -> Result<Json<CertificateVerification>> {
    tracing::debug!(target: TRACING_TARGET, "Verifying certificate");

    let proof = redactions.verify_certificate(path_params.reference).await?;
    Ok(Json(CertificateVerification::from_output(proof)))
}

fn verify_certificate_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Verify certificate")
        .description(
            "Verifies a redaction certificate by the reference printed on it (`CERT-48210375`, \
             or its bare eight digits), with no account: when and by whom it was issued, where \
             it stands now (`status`, as its PDF shows it, and the review state it follows, \
             `approval`, which names no reviewer), the SHA-256 of the redacted file, and how \
             many findings were withheld and left visible, by label. A reader checks the file they were handed by comparing its `sha256sum` \
             against `outputSha256`. It names no account, reason, policy, or document, and gives \
             no digest of the original, which the certificate seals with a salt only the issuer \
             holds. A reference that is not eight digits, optionally after \
             `CERT-`, is a 400; one no certificate has, or one whose certificate has passed its \
             retention, is a 404. It needs no account, so a deployment \
             should rate limit it in front of the server.",
        )
        .response::<200, Json<CertificateVerification>>()
        .response::<400, Json<ErrorResponse>>()
        .response::<404, Json<ErrorResponse>>()
}

/// Maps a page of redactions, each with its requester, to the response.
fn redactions_page(
    workspace: &Workspace,
    page: CursorPage<WithAccountRef<WorkspaceRedaction>>,
) -> WorkspaceRedactionsPage {
    WorkspaceRedactionsPage::from_cursor_page(page, |row| {
        WorkspaceRedactionResult::from_model(
            &row.item,
            WorkspaceRef::from(workspace),
            row.account.into(),
        )
    })
}

/// Builds the redaction routes.
pub fn routes() -> ApiRouter<ServiceState> {
    ApiRouter::new()
        .api_route(
            "/workspaces/{workspaceId}/redactions",
            get_with(list_workspace_redactions, list_workspace_redactions_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/detections/{detectionId}/redactions",
            get_with(list_detection_redactions, list_detection_redactions_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/redactions/{redactionId}/report",
            get_with(get_redaction_report, get_redaction_report_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/redactions/{redactionId}/certificate",
            get_with(get_redaction_certificate, get_redaction_certificate_docs),
        )
        .api_route(
            "/workspaces/{workspaceId}/redactions/{redactionId}/certificate/pdf",
            get_with(
                download_redaction_certificate,
                download_redaction_certificate_docs,
            ),
        )
        .with_path_items(|item| item.tag("Redactions"))
}

/// Builds the public certificate routes: verification needs no account, only
/// the certificate's reference.
pub fn public_routes() -> ApiRouter<ServiceState> {
    ApiRouter::new()
        .api_route(
            "/certificates/{reference}",
            get_with(verify_certificate, verify_certificate_docs),
        )
        .with_path_items(|item| item.tag("Certificates"))
}
