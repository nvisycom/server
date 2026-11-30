//! Shared `garde` validators for request DTOs.
//!
//! [`NonBlank`] is a `garde` pattern matcher, referenced as
//! `#[garde(pattern(NonBlank))]`; `schemars` reads the same rule, so it also
//! sets the field's schema `pattern`. The rest are custom validators,
//! referenced as `#[garde(custom(..))]`, with the signature
//! `fn(&T, &Context) -> garde::Result`, where `T` is the field type and the
//! context is `()` for our DTOs. A returned [`garde::Error`] carries only a
//! message, never the submitted value, so a failure cannot leak request
//! contents.

use std::fmt;

use garde::rules::AsStr;
use garde::rules::pattern::Matcher;

/// The schema pattern [`NonBlank`] presents: one character outside Rust's
/// whitespace set, the set `str::trim` strips. The set is spelled out, not
/// written `\S`, because a regex engine's own whitespace class differs from
/// Rust's (ECMAScript counts U+FEFF and not U+0085), so the schema and the
/// server would disagree on a value made only of either.
pub const NON_BLANK_PATTERN: &str =
    r"[^\t\n\u000b\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]";

/// Rejects a value that is empty once trimmed, matching the database's
/// non-empty-trimmed constraints on names and comment bodies.
///
/// A `length(min = 1)` rule counts characters, so a whitespace-only value passes
/// it; this rule rejects such a value up front with a clean `400` rather than
/// letting it reach the database's `trim()` constraint (a late failure).
///
/// The server checks with `str::trim`, not a regex; the pattern text
/// ([`NON_BLANK_PATTERN`]) is what the error message and the schema show, and
/// it accepts exactly the values the check does. An absent optional value is
/// nothing to check.
#[derive(Debug, Clone, Copy)]
pub struct NonBlank;

impl Matcher for NonBlank {
    fn is_match(&self, haystack: &str) -> bool {
        !haystack.trim().is_empty()
    }
}

impl AsStr for NonBlank {
    fn as_str(&self) -> &str {
        NON_BLANK_PATTERN
    }
}

impl fmt::Display for NonBlank {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(NON_BLANK_PATTERN)
    }
}

/// Restricts a display name to letters, digits, whitespace, hyphens, and
/// apostrophes.
///
/// Takes an `Option` because garde passes a custom validator the field value
/// as-is — it does not unwrap `Option` the way the built-in rules do — and this
/// validator is applied to optional name fields; an absent name is nothing to
/// check.
///
/// # Errors
///
/// A [`garde::Error`] if a present name contains a character other than a letter,
/// digit, whitespace, hyphen, or apostrophe.
pub fn validate_display_name_format(name: &Option<String>, _: &()) -> garde::Result {
    let Some(name) = name else {
        return Ok(());
    };
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c.is_whitespace() || c == '-' || c == '\'')
    {
        return Err(garde::Error::new(
            "may contain only letters, digits, spaces, hyphens, and apostrophes",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::NON_BLANK_PATTERN;

    /// Reads one character of a character class, decoding its escape.
    fn read(rest: &mut &str) -> char {
        let (c, len) = if let Some(code) = rest.strip_prefix(r"\u") {
            let code = u32::from_str_radix(&code[..4], 16).expect("a \\u escape");
            (char::from_u32(code).expect("a scalar value"), 6)
        } else if let Some(escaped) = rest.strip_prefix('\\') {
            let c = match escaped.chars().next().expect("an escaped character") {
                't' => '\t',
                'n' => '\n',
                'f' => '\u{c}',
                'r' => '\r',
                other => panic!("unexpected escape `\\{other}`"),
            };
            (c, 2)
        } else {
            let c = rest.chars().next().expect("a character");
            (c, c.len_utf8())
        };
        *rest = &rest[len..];
        c
    }

    /// The characters the pattern's negated class lists.
    fn excluded() -> Vec<char> {
        let mut rest = NON_BLANK_PATTERN
            .strip_prefix("[^")
            .and_then(|rest| rest.strip_suffix(']'))
            .expect("a negated character class");
        let mut chars = Vec::new();
        while !rest.is_empty() {
            let start = read(&mut rest);
            if let Some(tail) = rest.strip_prefix('-') {
                rest = tail;
                chars.extend(start..=read(&mut rest));
            } else {
                chars.push(start);
            }
        }
        chars
    }

    #[test]
    fn the_pattern_excludes_exactly_rusts_whitespace() {
        let excluded = excluded();
        for c in (0..=0x0010_FFFF).filter_map(char::from_u32) {
            assert_eq!(
                excluded.contains(&c),
                c.is_whitespace(),
                "U+{:04X} is classified differently",
                u32::from(c),
            );
        }
    }
}
