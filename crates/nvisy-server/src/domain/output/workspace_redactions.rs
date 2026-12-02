//! Redaction service outputs.

use elide_runtime::elide::report::AppliedReport;
use nvisy_postgres::types::AccountRefRow;

/// A redaction's review audit, with the accounts its reviewer events name.
pub struct ReviewAudit {
    /// The applied report of what the redaction redacted.
    pub report: AppliedReport,
    /// The accounts the audit's reviewer events name, sorted by id.
    pub accounts: Vec<AccountRefRow>,
}
