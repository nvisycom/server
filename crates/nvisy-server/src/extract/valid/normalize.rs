//! Serde helpers that normalize request fields as they are parsed.
//!
//! Referenced from field attributes as
//! `#[serde(deserialize_with = "trimmed")]`, or
//! `#[serde(default, deserialize_with = "trimmed_opt")]` on an optional field
//! (a custom deserializer turns off serde's implicit `None` for a missing
//! field, so `default` restores it). Normalizing before validation means
//! `garde` checks the value that is stored.

use serde::{Deserialize, Deserializer};

/// Deserializes a string with leading and trailing whitespace removed.
///
/// Names are stored trimmed, and the database bounds their trimmed length, so
/// trimming on the way in makes a request's length rules check exactly what
/// the database will, and turns a whitespace-only value into an empty one that
/// a `length(min = 1)` rule rejects.
///
/// # Errors
///
/// The deserializer's error if the value is not a string.
pub fn trimmed<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(deserializer).map(trim)
}

/// The [`trimmed`] deserializer for an optional field. `null` stays `None`.
///
/// # Errors
///
/// The deserializer's error if the value is neither a string nor `null`.
pub fn trimmed_opt<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|value| value.map(trim))
}

/// Trims `value` in place, keeping its allocation.
fn trim(mut value: String) -> String {
    value.truncate(value.trim_end().len());
    let leading = value.len() - value.trim_start().len();
    value.drain(..leading);
    value
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::{trimmed, trimmed_opt};

    #[derive(Deserialize)]
    struct Fields {
        #[serde(deserialize_with = "trimmed")]
        name: String,
        #[serde(default, deserialize_with = "trimmed_opt")]
        rename: Option<String>,
    }

    fn parse(json: &str) -> Fields {
        serde_json::from_str(json).expect("valid fields")
    }

    #[test]
    fn trims_both_ends_and_keeps_inner_whitespace() {
        let fields = parse(r#"{"name": " \t a  b 　", "rename": "\n c "}"#);
        assert_eq!(fields.name, "a  b");
        assert_eq!(fields.rename.as_deref(), Some("c"));
    }

    #[test]
    fn a_blank_value_becomes_empty() {
        assert_eq!(parse(r#"{"name": "   "}"#).name, "");
    }

    #[test]
    fn an_absent_or_null_optional_stays_none() {
        assert_eq!(parse(r#"{"name": "a"}"#).rename, None);
        assert_eq!(parse(r#"{"name": "a", "rename": null}"#).rename, None);
    }
}
