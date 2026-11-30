//! Domain input types: the payloads domain service methods accept, free of
//! transport concerns (no validation, schema, or serde).

mod workspace_connections;
mod workspace_detections;
mod workspace_documents;
mod workspace_invites;
mod workspace_policies;
mod workspace_providers;
mod workspace_webhooks;

pub use workspace_connections::*;
pub use workspace_detections::*;
pub use workspace_documents::*;
pub use workspace_invites::*;
pub use workspace_policies::*;
pub use workspace_providers::*;
pub use workspace_webhooks::*;
