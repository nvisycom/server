//! Redaction service outputs.

use std::collections::BTreeMap;

use elide_runtime::Certificate;
use elide_runtime::elide::report::AppliedReport;
use jiff::Timestamp;
use nvisy_postgres::types::AccountRefRow;

use crate::service::CertificateReference;

/// A redaction's review audit, with the accounts its reviewer events name.
pub struct ReviewAudit {
    /// The applied report of what the redaction redacted.
    pub report: AppliedReport,
    /// The accounts the audit's reviewer events name, sorted by id.
    pub accounts: Vec<AccountRefRow>,
}

/// A redaction's certificate, with its reference and the accounts it names.
pub struct RedactionCertificate {
    /// The certificate's public reference.
    pub reference: CertificateReference,
    /// What the redaction withheld and why, the files it read and wrote, and
    /// the policies it ran under.
    pub certificate: Certificate,
    /// The accounts the certificate names: who redacted, then each reviewer.
    pub accounts: Vec<AccountRefRow>,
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
    /// The SHA-256 of the redacted file, as 64 lowercase hex digits.
    pub output_sha256: String,
    /// How many findings were withheld, by label.
    pub withheld: BTreeMap<String, usize>,
    /// How many findings were left visible, by label.
    pub disclosed: BTreeMap<String, usize>,
}
