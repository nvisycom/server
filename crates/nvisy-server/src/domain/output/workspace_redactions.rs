//! Redaction service outputs.

use elide_pipeline::Audit;
use nvisy_postgres::types::AccountRefRow;

/// A redaction's review audit, with the accounts its reviewer events name.
pub struct ReviewAudit {
    /// The review audit.
    pub audit: Audit,
    /// The accounts the audit's reviewer events name, in first-seen order.
    pub accounts: Vec<AccountRefRow>,
}
