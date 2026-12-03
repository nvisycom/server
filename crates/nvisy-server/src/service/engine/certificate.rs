//! Redaction certificates: their public reference, and their PDF on the
//! deployment's letterhead.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use elide_runtime::certificate::{HistoryEvent, Letterhead};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// What a certificate's reference starts with.
const PREFIX: &str = "CERT-";

/// A certificate's public reference, `CERT-48210375`: its redaction's
/// certificate number, which a reader holding only the PDF looks it up by.
///
/// It is always written with `CERT-`, and read with or without it, so a
/// reference typed as its bare eight digits still resolves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertificateReference(i32);

impl CertificateReference {
    /// The reference of certificate number `number`.
    #[must_use]
    pub const fn new(number: i32) -> Self {
        Self(number)
    }

    /// The certificate number it names.
    #[must_use]
    pub const fn number(self) -> i32 {
        self.0
    }
}

impl fmt::Display for CertificateReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{}", self.0)
    }
}

/// The error reading a [`CertificateReference`] from text that is not eight
/// digits, optionally after `CERT-`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCertificateReference;

impl fmt::Display for InvalidCertificateReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a certificate reference is eight digits, optionally after `CERT-`")
    }
}

impl std::error::Error for InvalidCertificateReference {}

impl FromStr for CertificateReference {
    type Err = InvalidCertificateReference;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.strip_prefix(PREFIX).unwrap_or(text);
        if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidCertificateReference);
        }
        digits
            .parse()
            .map(Self)
            .map_err(|_| InvalidCertificateReference)
    }
}

impl Serialize for CertificateReference {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for CertificateReference {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for CertificateReference {
    fn schema_name() -> Cow<'static, str> {
        "CertificateReference".into()
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "pattern": "^(CERT-)?[0-9]{8}$",
            "description": "A certificate's public reference: `CERT-` and its eight-digit number. Read with or without `CERT-`; always written with it.",
            "examples": ["CERT-48210375"],
        })
    }
}

/// The deployment's side of every certificate it renders: who issues it, and
/// where a reader checks it.
#[derive(Debug, Clone)]
pub(super) struct CertificateIssuer {
    /// Who issues the certificates.
    pub(super) issuer: String,
    /// The verification link, with `{reference}` to fill in.
    pub(super) verify_url: Option<String>,
}

impl CertificateIssuer {
    /// The letterhead of the certificate `reference`: the issuer, the
    /// reference, its verification link, `history`, and the name each
    /// account in `names` prints as.
    pub(super) fn letterhead(
        &self,
        reference: CertificateReference,
        history: Vec<HistoryEvent>,
        names: HashMap<Uuid, String>,
    ) -> Letterhead {
        let reference = reference.to_string();
        let mut letterhead = names.into_iter().fold(
            Letterhead::new(self.issuer.clone()),
            |letterhead, (account, name)| letterhead.with_name(account.to_string(), name),
        );
        if let Some(template) = &self.verify_url {
            letterhead = letterhead.with_verify_url(template.replace("{reference}", &reference));
        }
        letterhead.reference = Some(reference);
        letterhead.history = history;
        letterhead
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_reads_back_as_written() {
        let reference = CertificateReference::new(48_210_375);
        assert_eq!(reference.to_string(), "CERT-48210375");
        assert_eq!("CERT-48210375".parse(), Ok(reference));
        assert_eq!("48210375".parse(), Ok(reference));
    }

    #[test]
    fn a_reference_is_eight_digits_after_an_optional_prefix() {
        for text in [
            "cert-48210375",
            "CERT-",
            "4821037",
            "CERT-4821037",
            "CERT-482103750",
            "CERT-+4821037",
            "CERT-4821037a",
        ] {
            assert_eq!(
                text.parse::<CertificateReference>(),
                Err(InvalidCertificateReference),
                "{text}"
            );
        }
    }

    #[test]
    fn the_verify_link_names_the_reference() {
        let issuer = CertificateIssuer {
            issuer: "nvisy.com".to_owned(),
            verify_url: Some("https://app.nvisy.com/verify/{reference}".to_owned()),
        };
        let letterhead = issuer.letterhead(
            CertificateReference::new(48_210_375),
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            letterhead.verify_url.as_deref(),
            Some("https://app.nvisy.com/verify/CERT-48210375")
        );
        assert_eq!(letterhead.reference.as_deref(), Some("CERT-48210375"));
    }

    #[test]
    fn no_template_means_no_link() {
        let issuer = CertificateIssuer {
            issuer: "nvisy.com".to_owned(),
            verify_url: None,
        };
        let letterhead = issuer.letterhead(
            CertificateReference::new(48_210_375),
            Vec::new(),
            HashMap::new(),
        );
        assert!(letterhead.verify_url.is_none());
    }
}
