//! Parsers for configuration values.
//!
//! Each config flag that takes a typed value names one of these as its
//! `value_parser`, so a malformed value fails at startup with an error naming
//! the flag, and a parsed config is valid as it stands.

use std::time::Duration;

use jiff::{Span, SpanRelativeTo};
use url::Url;

use crate::Secret;

/// Parses a duration written like `500ms`, `30s`, `1h 30m`, `30d`, or ISO 8601
/// `PT1H`.
///
/// Days and weeks are fixed lengths (24 hours and 7 days), so a value never
/// depends on a calendar. Months and years have no fixed length and are
/// rejected, as are negative durations.
///
/// # Errors
///
/// Returns a message when `input` is not a duration in jiff's friendly or ISO
/// 8601 format, uses months or years, or is negative.
pub fn parse_duration(input: &str) -> Result<Duration, String> {
    let span: Span = input.parse().map_err(|err: jiff::Error| err.to_string())?;
    let signed = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|err| err.to_string())?;
    Duration::try_from(signed).map_err(|_| format!("duration must not be negative: {input}"))
}

/// Parses a value that must not be blank, trimmed.
///
/// # Errors
///
/// Returns a message when `input` is empty or only whitespace.
pub fn parse_non_empty(input: &str) -> Result<String, String> {
    let value = input.trim();
    if value.is_empty() {
        return Err("must not be empty".to_owned());
    }
    Ok(value.to_owned())
}

/// Parses a secret that must not be blank, trimmed.
///
/// # Errors
///
/// Returns a message when `input` is empty or only whitespace.
pub fn parse_secret(input: &str) -> Result<Secret<String>, String> {
    parse_non_empty(input).map(Secret::new)
}

/// Parses an absolute `http` or `https` URL, kept as written (trimmed), so a
/// value compared against one registered elsewhere is not reshaped.
///
/// # Errors
///
/// Returns a message when `input` is not an absolute URL, or its scheme is
/// neither `http` nor `https`.
pub fn parse_http_url(input: &str) -> Result<String, String> {
    let value = parse_non_empty(input)?;
    let url = Url::parse(&value).map_err(|err| format!("not an absolute URL: {err}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "must be an http or https URL, not {}",
            url.scheme()
        ));
    }
    Ok(value)
}

/// Parses a web origin, canonicalized to `scheme://host[:port]`: lowercase,
/// with a default port and any path dropped, so `https://App.Example.com:443/`
/// reads as `https://app.example.com`.
///
/// # Errors
///
/// Returns a message when `input` is not an `http` or `https` URL.
pub fn parse_origin(input: &str) -> Result<String, String> {
    let url = Url::parse(&parse_http_url(input)?).map_err(|err| err.to_string())?;
    Ok(url.origin().ascii_serialization().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_friendly_units() {
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("1h 30m"), Ok(Duration::from_mins(90)));
    }

    #[test]
    fn days_and_weeks_are_fixed_length() {
        assert_eq!(parse_duration("30d"), Ok(Duration::from_hours(30 * 24)));
        assert_eq!(parse_duration("1w"), Ok(Duration::from_hours(7 * 24)));
    }

    #[test]
    fn parses_iso_8601() {
        assert_eq!(parse_duration("PT1H"), Ok(Duration::from_hours(1)));
    }

    #[test]
    fn rejects_calendar_units_negatives_and_garbage() {
        assert!(parse_duration("1mo").is_err());
        assert!(parse_duration("-5s").is_err());
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn a_blank_value_is_refused() {
        assert_eq!(parse_non_empty("  nvisy "), Ok("nvisy".to_owned()));
        assert!(parse_non_empty("").is_err());
        assert!(parse_non_empty("   ").is_err());
        assert!(parse_secret("").is_err());
    }

    #[test]
    fn an_http_url_is_kept_as_written() {
        assert_eq!(
            parse_http_url(" https://app.example.com/ "),
            Ok("https://app.example.com/".to_owned())
        );
        assert!(parse_http_url("app.example.com").is_err());
        assert!(parse_http_url("ftp://app.example.com").is_err());
        assert!(parse_http_url("").is_err());
    }

    #[test]
    fn an_origin_is_canonicalized() {
        assert_eq!(
            parse_origin("https://App.Example.com:443/console"),
            Ok("https://app.example.com".to_owned())
        );
        assert_eq!(
            parse_origin("http://localhost:3000"),
            Ok("http://localhost:3000".to_owned())
        );
        assert!(parse_origin("nvisy://auth").is_err());
    }
}
