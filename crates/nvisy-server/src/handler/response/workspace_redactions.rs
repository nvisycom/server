//! Redaction response types.

use std::collections::BTreeMap;

use elide_runtime::certificate::{
    Certificate, CertificateActivity, CertificateApproval, CertificateStatus,
};
use elide_runtime::elide::report::AppliedReport;
use jiff::Timestamp;
use nvisy_postgres::model::WorkspaceRedaction as RedactionModel;
use nvisy_postgres::types::{DetectionId, RedactionId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{AccountRef, Page, WorkspaceRef};
use crate::domain::output::{
    CertificateAction, CertificateProof, RedactionCertificate, RedactionReport,
};
use crate::service::CertificateReference;

/// Response type for a redaction.
///
/// A redaction is one redact pass over a detection, produced with a specific set
/// of reviewer edits. It owns the redacted output document (downloadable through
/// the normal file endpoints) and an applied report recording what was redacted and
/// why (fetched from the redaction's `report` endpoint).
///
/// Named `WorkspaceRedactionResult` rather than `Redaction` because the engine's audit
/// schema already carries a `Redaction` (an audit event), and the two must not
/// collide in the generated `OpenAPI`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRedactionResult {
    /// Opaque identifier of the redaction.
    pub id: RedactionId,
    /// The detection this redaction was produced from.
    pub detection_id: DetectionId,
    /// The workspace it belongs to.
    #[serde(flatten)]
    pub workspace: WorkspaceRef,
    /// Redacted output document this redaction produced. `None` only if the file
    /// was removed (e.g. by retention).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_document_id: Option<Uuid>,
    /// Account that requested the redaction.
    pub requested_by: AccountRef,
    /// When the redaction was created.
    pub created_at: Timestamp,
}

/// Paginated response for redactions.
pub type WorkspaceRedactionsPage = Page<WorkspaceRedactionResult>;

impl WorkspaceRedactionResult {
    /// Creates a redaction response from the database model, the owning workspace
    /// id and handle, and the requesting account.
    #[must_use]
    pub fn from_model(
        redaction: &RedactionModel,
        workspace: WorkspaceRef,
        requested_by: AccountRef,
    ) -> Self {
        Self {
            id: RedactionId::from_uuid(redaction.id),
            detection_id: DetectionId::from_uuid(redaction.detection_id),
            workspace,
            output_document_id: redaction.output_document_id,
            requested_by,
            created_at: redaction.created_at.into(),
        }
    }
}

/// Response type for a redaction's applied report.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRedactionReport {
    /// The applied report: every entity's trail, from detection through the
    /// reviewer decisions in force at redact time to the redaction that ran on
    /// it. Each reviewer event's `by` is the account id of the reviewer who made
    /// that decision.
    pub report: AppliedReport,
    /// The accounts the applied report's reviewer events name, resolved so a client can
    /// show who decided each one without a lookup. A reviewer who has since left
    /// the workspace still resolves.
    pub accounts: Vec<AccountRef>,
}

impl WorkspaceRedactionReport {
    /// Creates the response from the applied report and its resolved accounts.
    #[must_use]
    pub fn from_output(report: RedactionReport) -> Self {
        Self {
            report: report.report,
            accounts: report.accounts.into_iter().map(AccountRef::from).collect(),
        }
    }
}

/// Response type for a redaction's certificate.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRedactionCertificate {
    /// The certificate's public reference, printed on its PDF, by which anyone
    /// holding it can verify it.
    pub reference: CertificateReference,
    /// Who issued it, as its PDF prints it.
    pub issuer: String,
    /// Where it stands now, as its PDF and its verification show it.
    pub status: CertificateStatus,
    /// Where its redaction stands in its document's reviews, which `status`
    /// follows: it tells an approved release from one nothing was left to
    /// check, both `complete`.
    pub approval: CertificateApproval,
    /// What the redaction withheld and why: the files it read and wrote by
    /// digest, the report it applied, the policies it ran under, each finding
    /// withheld or left visible, the hidden content stripped by class, and
    /// each reviewer decision behind it. `redacted_by` and each decision's `by` are account ids.
    /// `document.name` and each decision's `reason` are carried as written,
    /// so can hold a withheld value.
    pub certificate: Certificate,
    /// Everything that happened to the file, oldest first, as the PDF's
    /// activity prints it: its upload, the detection, each reviewer's
    /// decisions, the redaction, and each approval of it by a review that
    /// reached its quorum with it. A document or
    /// detection since deleted leaves its entry out.
    pub activity: Vec<CertificateActivity<CertificateAction>>,
    /// The accounts the activity names, resolved so a client can show who did
    /// each without a lookup, in the order the activity first names them. An
    /// account since deleted still resolves.
    pub accounts: Vec<AccountRef>,
}

impl WorkspaceRedactionCertificate {
    /// Creates the response from the certificate and its resolved accounts.
    #[must_use]
    pub fn from_output(certificate: RedactionCertificate) -> Self {
        Self {
            reference: certificate.reference,
            issuer: certificate.issuer,
            status: certificate.status,
            approval: certificate.approval,
            certificate: certificate.certificate,
            activity: certificate.activity,
            accounts: certificate
                .accounts
                .into_iter()
                .map(AccountRef::from)
                .collect(),
        }
    }
}

/// Response type for verifying a certificate by its reference.
///
/// What anyone holding a certificate can check without an account: that it was
/// issued, when and by whom, where it stands now, for which redacted file, and
/// how much it withheld. It names no account, reason, policy, or document, and
/// gives no digest of the original.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CertificateVerification {
    /// The certificate's reference.
    pub reference: CertificateReference,
    /// Who issued it.
    pub issuer: String,
    /// When it was issued.
    pub issued_at: Timestamp,
    /// Where it stands now, as its PDF shows it.
    pub status: CertificateStatus,
    /// Where its redaction stands in its document's reviews, which `status`
    /// follows: it tells an approved release from one nothing was left to
    /// check, both `complete`. It names no reviewer.
    pub approval: CertificateApproval,
    /// The SHA-256 of the redacted file, as 64 lowercase hex digits: what
    /// `sha256sum` prints for the file handed over.
    pub output_sha256: String,
    /// How many findings were withheld, by label.
    pub withheld: BTreeMap<String, usize>,
    /// How many findings were left visible, by label.
    pub disclosed: BTreeMap<String, usize>,
}

impl CertificateVerification {
    /// Creates the response from what the certificate proves.
    #[must_use]
    pub fn from_output(proof: CertificateProof) -> Self {
        Self {
            reference: proof.reference,
            issuer: proof.issuer,
            issued_at: proof.issued_at,
            status: proof.status,
            approval: proof.approval,
            output_sha256: proof.output_sha256,
            withheld: proof.withheld,
            disclosed: proof.disclosed,
        }
    }
}
