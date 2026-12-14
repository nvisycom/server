//! Redaction service outputs.

use std::collections::BTreeMap;
use std::fmt;

use elide_runtime::certificate::{
    CertificateActivity, CertificateApproval, CertificateStatus, DocumentCertificate,
};
use elide_runtime::elide::report::AppliedReport;
use jiff::Timestamp;
use nvisy_postgres::types::AccountRefRow;
use schemars::JsonSchema;
use serde::Serialize;

use crate::service::CertificateReference;

/// A redaction's applied report, with the accounts its reviewer events name.
pub struct RedactionReport {
    /// The applied report of what the redaction redacted.
    pub report: AppliedReport,
    /// The accounts the applied report's reviewer events name, sorted by id.
    pub accounts: Vec<AccountRefRow>,
}

/// A redaction's certificate, with its reference, its status, everything
/// that happened to its file, and the accounts it names.
pub struct RedactionCertificate {
    /// The certificate's public reference.
    pub reference: CertificateReference,
    /// Who issued it.
    pub issuer: String,
    /// Where it stands now, from its document's reviews and what it left
    /// visible.
    pub status: CertificateStatus,
    /// Where its redaction stands in its document's reviews, which `status`
    /// follows.
    pub approval: CertificateApproval,
    /// What the redaction withheld and why, the files it read and wrote, and
    /// the policies it ran under.
    pub certificate: DocumentCertificate,
    /// Everything that happened to the file, oldest first: the activity the
    /// certificate's PDF prints.
    pub activity: Vec<CertificateActivity<CertificateAction>>,
    /// The accounts the activity names, in the order it first names them.
    pub accounts: Vec<AccountRefRow>,
}

/// What an account did to a redaction's file that the certificate itself does
/// not record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CertificateAction {
    /// Uploaded the file.
    Uploaded,
    /// Ran the detection the redaction was made from.
    Detected,
    /// Approved the redaction in a review.
    Approved,
}

/// How the certificate's PDF words it, after the account's name.
impl fmt::Display for CertificateAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Uploaded => "uploaded the file",
            Self::Detected => "ran the detection",
            Self::Approved => "approved the redaction",
        })
    }
}

/// A redaction's certificate rendered as a PDF.
pub struct CertificatePdf {
    /// The PDF/A-2b document.
    pub bytes: Vec<u8>,
    /// The file name to offer it under.
    pub file_name: String,
}

/// What a certificate proves to a reader who holds only its reference: that it
/// was issued, when and by whom, for which redacted file, and how much it
/// withheld. It names no account, reason, policy, or document, and gives no
/// digest of the original: the certificate seals it with a salt the issuer
/// keeps, so it is no use to a reader who holds only the reference.
pub struct CertificateProof {
    /// The certificate's public reference.
    pub reference: CertificateReference,
    /// Who issued it.
    pub issuer: String,
    /// When it was issued.
    pub issued_at: Timestamp,
    /// Where it stands now, from its document's reviews and what it left
    /// visible.
    pub status: CertificateStatus,
    /// Where its redaction stands in its document's reviews, which `status`
    /// follows.
    pub approval: CertificateApproval,
    /// The SHA-256 of the redacted file, as 64 lowercase hex digits.
    pub output_sha256: String,
    /// How many findings were withheld, by label.
    pub withheld: BTreeMap<String, usize>,
    /// How many findings were left visible, by label.
    pub disclosed: BTreeMap<String, usize>,
}
