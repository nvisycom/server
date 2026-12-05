//! Deployment engine configuration file.
//!
//! The operator-owned TOML file (pointed at by `ENGINE_CONFIG_FILEPATH`) that
//! configures the engine at startup: the NER/LLM recognizer lineups and the
//! OCR/STT enricher backends. Beside it, the letterhead redaction certificates
//! are issued on. These are uniform across the deployment; a
//! pipeline's definition carries detection intent, not this infrastructure
//! config.
//!
//! The file deserializes straight into the engine's own [`Deployment`], whose
//! `recognizers`/`enrichers` shape the file mirrors, so no server-side mirror
//! types are needed.

use std::path::{Path, PathBuf};

use elide_runtime::provider::deployment::Deployment;

use crate::{Error, Result};

/// Who issues redaction certificates when no issuer is configured.
const DEFAULT_CERTIFICATE_ISSUER: &str = "nvisy.com";

/// Deployment configuration for the redaction engine.
#[must_use]
#[derive(Debug, Clone)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct EngineConfig {
    /// Optional path to a TOML file with the deployment engine configuration.
    ///
    /// Carries the NER/LLM recognizer lineups and the OCR/STT enricher backends.
    /// Absent means no NER/LLM recognizers and no enrichment (pattern recognizers
    /// still run).
    #[cfg_attr(feature = "cli", arg(long, env = "ENGINE_CONFIG_FILEPATH"))]
    pub config_path: Option<PathBuf>,

    /// Who issues redaction certificates, named at the top of each
    /// certificate's PDF, in its footer, and in its metadata.
    #[cfg_attr(
        feature = "cli",
        arg(long, env = "CERTIFICATE_ISSUER", default_value = DEFAULT_CERTIFICATE_ISSUER)
    )]
    pub certificate_issuer: String,

    /// Where a reader of a certificate's PDF checks it, drawn as a QR code:
    /// `{reference}` is replaced with the certificate's reference, as in
    /// `https://app.nvisy.com/verify/{reference}`. Absent means the PDF has no
    /// link.
    #[cfg_attr(feature = "cli", arg(long, env = "CERTIFICATE_VERIFY_URL"))]
    pub certificate_verify_url: Option<String>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            config_path: None,
            certificate_issuer: DEFAULT_CERTIFICATE_ISSUER.to_owned(),
            certificate_verify_url: None,
        }
    }
}

/// Reads and parses the engine [`Deployment`] from a TOML file.
pub(super) async fn load(path: &Path) -> Result<Deployment> {
    let text = tokio::fs::read_to_string(path).await.map_err(|e| {
        Error::internal("engine", "Failed to read engine config file").with_source(e)
    })?;
    parse(&text)
}

/// Parses the engine [`Deployment`] from TOML text.
///
/// Uses [`Deployment::from_toml`], which validates the component lineups and
/// expands `${VAR}` references — the plain serde path skips that validation.
pub(super) fn parse(text: &str) -> Result<Deployment> {
    Deployment::from_toml(text)
        .map_err(|e| Error::internal("engine", "Failed to parse engine config file").with_source(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The committed example config must stay parseable as the documented shape.
    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../../../docker/engine.example.toml");
        let config = parse(text).expect("example engine config parses");
        assert_eq!(config.recognizers().ner.len(), 1);
        // The LLM entry ships commented out: it sends text off the network.
        assert!(config.recognizers().llm.is_empty());
        assert_eq!(config.enrichers().ocr.len(), 1);
        assert_eq!(config.enrichers().stt.len(), 1);
    }
}
