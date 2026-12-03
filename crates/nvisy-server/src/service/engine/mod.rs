//! Redaction engine service.
//!
//! Wraps the runtime's [`Engine`] — the stateless detect/redact pipeline — as a
//! dependency-injectable service. The engine is configured once at startup with
//! the deployment's NER/LLM recognizer lineups and OCR/STT enricher backends;
//! each request then drives analyze / anonymize against it. Deduplication and
//! calibration are engine-owned solid defaults, not configured here.
//!
//! [`Engine`]: elide_runtime::Engine

mod certificate;
mod config;
mod error;
mod modality;
mod service;

pub use certificate::CertificateReference;
pub use config::EngineConfig;
pub use error::UnknownFormatToken;
pub use modality::{DocumentModality, format_modality};
pub use service::EngineService;
