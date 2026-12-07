//! Rust left in the descriptions of a published document.
//!
//! Rustdoc is written for Rust readers. Where a type's doc comment does not
//! read for an API client, the crate that owns the type overrides it with
//! `#[schemars(description = "...")]`; this check finds where an override is
//! still needed.

use std::collections::HashSet;
use std::fmt;

use serde_json::Value;

use super::description::{Keys, code_span, fenced_lines, strip};

/// Reports the Rust left in the descriptions of a JSON document.
///
/// Walks every `description` string in `document`: a JSON Schema with its
/// `$defs`, or a whole `OpenAPI` document. Each finding names where the
/// description sits, what [kind](RustSyntax) of Rust it holds, and the text
/// that holds it. Link syntax is reported as [`RustSyntax::Link`], which the
/// server strips from the documents it publishes; the rest is found in the
/// text left once links are stripped, so it is reported the same either way.
///
/// Pass the root document, not one of its subschemas: a code span naming a
/// type (`` `Standard` ``) is reported when no schema in the document is
/// named by it, or ends with it as a generic type's instances do
/// (`TextAuditLog` for `AuditLog`), and no property or value is spelled so.
/// The names are read from its `$defs`, `definitions`, `components.schemas`,
/// `title`s, property names, and string `const` and `enum` values.
#[must_use]
pub fn rust_in_descriptions(document: &Value) -> Vec<DescriptionFinding> {
    let mut names = HashSet::new();
    for key in ["$defs", "definitions"] {
        if let Some(Value::Object(defs)) = document.get(key) {
            names.extend(defs.keys().cloned());
        }
    }
    if let Some(Value::Object(schemas)) = document.pointer("/components/schemas") {
        names.extend(schemas.keys().cloned());
    }
    known_names(document, &mut names);

    let mut findings = Vec::new();
    walk(
        document,
        Keys::Keywords,
        &mut String::new(),
        &names,
        &mut findings,
    );
    findings
}

/// One piece of Rust in a description, as [`rust_in_descriptions`] finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DescriptionFinding {
    /// The JSON pointer of the `description` that holds it.
    pub path: String,
    /// What kind of Rust it is.
    pub kind: RustSyntax,
    /// The text that holds it, as written.
    pub text: String,
}

impl fmt::Display for DescriptionFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}: {}", self.path, self.kind, self.text)
    }
}

/// The kind of Rust a [`DescriptionFinding`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RustSyntax {
    /// Rustdoc link syntax: a definition line, a link to a path, or a
    /// bracketed item (``[`Item`]``). The server strips it from the
    /// documents it publishes.
    Link,
    /// A Rust path, such as `crate::audit`, `Self::digest`, or
    /// `Entity::fuse`.
    Path,
    /// A Rust type, such as `Option<String>`, `Box`, `impl Trait`, or `u32`.
    Type,
    /// A Rust value, such as `None` or `Some(..)`.
    Value,
    /// `Self`, which names the Rust type the doc comment is on.
    SelfType,
    /// A method, called (`` `digest()` ``) or named (`` `is_empty` ``).
    Method,
    /// A Rust attribute, such as `#[serde(default)]`.
    Attribute,
    /// A Rust word in prose, such as serde or newtype.
    Term,
    /// A type name in a code span that no schema in the document has.
    UnknownName,
    /// A fenced code block, a Rust example.
    Example,
}

impl RustSyntax {
    /// Why this kind does not belong in a published description.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Link => "rustdoc link syntax",
            Self::Path => "a Rust path",
            Self::Type => "a Rust type, not the JSON shape",
            Self::Value => "a Rust value, not the JSON value",
            Self::SelfType => "`Self`, the Rust type the docs are on",
            Self::Method => "a Rust method",
            Self::Attribute => "a Rust attribute",
            Self::Term => "a Rust term",
            Self::UnknownName => "a name no schema in the document has",
            Self::Example => "a Rust code example",
        }
    }
}

impl fmt::Display for RustSyntax {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

/// Every name a client meets in `value`, added to `names`: each `title`,
/// property name, and string `const` or `enum` value.
fn known_names(value: &Value, names: &mut HashSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(title)) = map.get("title") {
                names.insert(title.clone());
            }
            if let Some(Value::Object(properties)) = map.get("properties") {
                names.extend(properties.keys().cloned());
            }
            if let Some(Value::String(value)) = map.get("const") {
                names.insert(value.clone());
            }
            if let Some(Value::Array(values)) = map.get("enum") {
                names.extend(values.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            map.values().for_each(|value| known_names(value, names));
        }
        Value::Array(items) => items.iter().for_each(|value| known_names(value, names)),
        _ => {}
    }
}

/// The findings in every `description` under `value`, whose keys are `keys`
/// and whose JSON pointer is `path`. A literal value's are skipped, as the
/// server publishes them as written.
fn walk(
    value: &Value,
    keys: Keys,
    path: &mut String,
    names: &HashSet<String>,
    findings: &mut Vec<DescriptionFinding>,
) {
    let len = path.len();
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                path.push('/');
                path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                if keys == Keys::Keywords
                    && key == "description"
                    && let Value::String(text) = value
                {
                    describe(text, path, names, findings);
                } else if let Some(keys) = keys.under(key, value) {
                    walk(value, keys, path, names, findings);
                }
                path.truncate(len);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                path.push('/');
                path.push_str(&index.to_string());
                walk(value, Keys::Keywords, path, names, findings);
                path.truncate(len);
            }
        }
        _ => {}
    }
}

/// The findings in one description, `text`, at `path`.
fn describe(
    text: &str,
    path: &str,
    names: &HashSet<String>,
    findings: &mut Vec<DescriptionFinding>,
) {
    let mut push = |kind, text: &str| {
        findings.push(DescriptionFinding {
            path: path.to_owned(),
            kind,
            text: text.to_owned(),
        });
    };

    let mut links = Vec::new();
    let plain = strip(text, &mut links);
    for link in &links {
        push(RustSyntax::Link, link);
    }
    // An example is found whole; what it holds is not reported again.
    let (blocks, plain) = fenced_blocks(&plain);
    for block in &blocks {
        push(RustSyntax::Example, block);
    }
    for attribute in attributes(&plain) {
        push(RustSyntax::Attribute, attribute);
    }
    let mut rest = plain.as_str();
    while let Some(at) = rest.find('`') {
        prose(&rest[..at], &mut push);
        rest = &rest[at..];
        let span = code_span(rest);
        let run = rest.len() - rest.trim_start_matches('`').len();
        if span == run {
            rest = &rest[run..];
            continue;
        }
        let code = &rest[..span];
        if run >= 3 {
            push(RustSyntax::Example, code);
        } else if let Some(kind) = classify(code[run..span - run].trim(), names) {
            push(kind, code);
        }
        rest = &rest[span..];
    }
    prose(rest, &mut push);
}

/// The fenced code blocks in `text`, each with its fences, and the text
/// around them.
fn fenced_blocks(text: &str) -> (Vec<String>, String) {
    let lines = fenced_lines(text);
    let mut blocks = Vec::new();
    let mut rest = Vec::new();
    for run in lines.chunk_by(|(a, _), (b, _)| a == b) {
        let text = run
            .iter()
            .map(|(_, line)| *line)
            .collect::<Vec<_>>()
            .join("\n");
        if run[0].0.is_some() {
            blocks.push(text.trim_end().to_owned());
        } else {
            rest.push(text);
        }
    }
    (blocks, rest.join("\n"))
}

/// Every attribute (`#[...]`) in `text`, through its closing bracket.
fn attributes(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("#[").filter_map(|(at, _)| {
        let mut depth = 0usize;
        for (offset, c) in text[at + 1..].char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&text[at..at + 2 + offset]);
                    }
                }
                _ => {}
            }
        }
        None
    })
}

/// The Rust paths, `Self`s, and Rust terms in `text`, prose outside any code
/// span.
fn prose(text: &str, push: &mut impl FnMut(RustSyntax, &str)) {
    const TERMS: [&str; 5] = [
        "serde",
        "deserialize",
        "deserialized",
        "deserializer",
        "newtype",
    ];
    for word in text.split_whitespace() {
        let word = word.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'));
        let word = word.trim_end_matches(':');
        if word.contains("::") {
            push(RustSyntax::Path, word);
        } else if word == "Self" {
            push(RustSyntax::SelfType, word);
        } else if TERMS.iter().any(|term| word.eq_ignore_ascii_case(term)) {
            push(RustSyntax::Term, word);
        }
    }
}

/// The kind of Rust a code span's `code` is, if any.
fn classify(code: &str, names: &HashSet<String>) -> Option<RustSyntax> {
    const TYPES: [&str; 23] = [
        "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize",
        "f32", "f64", "bool", "char", "str", "String", "Box", "Arc", "Rc", "HashMap", "BTreeMap",
    ];
    const METHODS: [&str; 6] = ["is_empty", "new", "default", "build", "len", "validate"];
    const METHOD_PREFIXES: [&str; 4] = ["into_", "as_", "with_", "to_"];

    let snake = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_lowercase())
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
    };
    let call = |prefix: &str| {
        code.strip_prefix(prefix)
            .is_some_and(|rest| rest.ends_with(')'))
    };
    let generic = code.contains('>')
        && code.match_indices('<').any(|(at, _)| {
            let name = code[..at]
                .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next();
            code[at + 1..].starts_with(char::is_uppercase)
                || name.is_some_and(|name| name.starts_with(char::is_uppercase))
        });

    if code.contains("::") {
        Some(RustSyntax::Path)
    } else if code
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|w| w == "Self")
    {
        Some(RustSyntax::SelfType)
    } else if code == "None" || call("Some(") || call("Ok(") || call("Err(") {
        Some(RustSyntax::Value)
    } else if TYPES.contains(&code.trim_start_matches('&'))
        || code.starts_with("impl ")
        || code.starts_with("dyn ")
        || generic
    {
        Some(RustSyntax::Type)
    } else if code
        .split_once('(')
        .is_some_and(|(name, _)| snake(name) && code.ends_with(')'))
        || METHODS.contains(&code)
        || METHOD_PREFIXES
            .iter()
            .any(|prefix| code.strip_prefix(prefix).is_some_and(snake))
    {
        Some(RustSyntax::Method)
    } else if code.chars().all(char::is_alphanumeric)
        && code.starts_with(char::is_uppercase)
        && code.contains(char::is_lowercase)
        && !names.is_empty()
        && !names.iter().any(|name| name.ends_with(code))
    {
        Some(RustSyntax::UnknownName)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{RustSyntax, rust_in_descriptions};

    /// The kind and text of each finding in a document whose one description is
    /// `text`, beside a schema named `Label`.
    fn found(text: &str) -> Vec<(RustSyntax, String)> {
        let document = json!({
            "description": text,
            "$defs": { "Label": { "type": "string" } },
        });
        rust_in_descriptions(&document)
            .into_iter()
            .map(|finding| (finding.kind, finding.text))
            .collect()
    }

    #[test]
    fn each_link_is_found_as_written() {
        let text = "A [`Label`], its [id](Self::id).\n\n[`Label`]: crate::Label";
        let links: Vec<_> = found(text)
            .into_iter()
            .filter(|(kind, _)| *kind == RustSyntax::Link)
            .map(|(_, text)| text)
            .collect();
        assert_eq!(
            links,
            ["[`Label`]: crate::Label", "[`Label`]", "[id](Self::id)"]
        );
    }

    #[test]
    fn rust_left_after_the_links_is_found_by_kind() {
        for (text, kind, fragment) in [
            (
                "Read by `AuditLog::verify`.",
                RustSyntax::Path,
                "`AuditLog::verify`",
            ),
            (
                "See crate::audit for more.",
                RustSyntax::Path,
                "crate::audit",
            ),
            (
                "An `Option<String>` field.",
                RustSyntax::Type,
                "`Option<String>`",
            ),
            ("A `u32` count.", RustSyntax::Type, "`u32`"),
            ("`None` when absent.", RustSyntax::Value, "`None`"),
            ("`Some(..)` when present.", RustSyntax::Value, "`Some(..)`"),
            ("Self is the scope.", RustSyntax::SelfType, "Self"),
            (
                "Clients send `Standard`.",
                RustSyntax::UnknownName,
                "`Standard`",
            ),
            ("A `Box` of it.", RustSyntax::Type, "`Box`"),
            ("An `impl Read`.", RustSyntax::Type, "`impl Read`"),
            ("A `&[Vec<u8>]` buffer.", RustSyntax::Type, "`&[Vec<u8>]`"),
            ("Read by `digest()`.", RustSyntax::Method, "`digest()`"),
            ("Unless `is_empty`.", RustSyntax::Method, "`is_empty`"),
            ("Built by `with_scope`.", RustSyntax::Method, "`with_scope`"),
            (
                "Marked `#[serde(default)]`.",
                RustSyntax::Attribute,
                "#[serde(default)]",
            ),
            ("Read by Serde.", RustSyntax::Term, "Serde"),
            ("A newtype over it.", RustSyntax::Term, "newtype"),
            (
                "An example:\n\n```\nlet x = 1;\n```",
                RustSyntax::Example,
                "```\nlet x = 1;\n```",
            ),
            (
                "An example:\n\n~~~\nlet x: Option<u32> = None;\n~~~",
                RustSyntax::Example,
                "~~~\nlet x: Option<u32> = None;\n~~~",
            ),
            (
                "An example:\n\n```\n#[derive(Debug)]\nstruct Tag;\n```",
                RustSyntax::Example,
                "```\n#[derive(Debug)]\nstruct Tag;\n```",
            ),
        ] {
            assert_eq!(found(text), [(kind, fragment.to_owned())], "{text}");
        }
    }

    #[test]
    fn a_tilde_inside_a_backtick_example_is_not_a_fence() {
        assert_eq!(
            found("Written as:\n\n```text\n~~~\n```\nIts `u32` count."),
            [
                (RustSyntax::Example, "```text\n~~~\n```".to_owned()),
                (RustSyntax::Type, "`u32`".to_owned()),
            ]
        );
    }

    #[test]
    fn a_fence_closes_on_as_many_of_its_own_marker() {
        assert_eq!(
            found("Written as:\n\n````text\n```\n````\n~~~\nlet x = 1;\n~~~"),
            [
                (RustSyntax::Example, "````text\n```\n````".to_owned()),
                (RustSyntax::Example, "~~~\nlet x = 1;\n~~~".to_owned()),
            ]
        );
    }

    #[test]
    fn wire_words_and_schema_names_are_not_found() {
        for text in [
            "A `snake_case` key, like `gdpr-request`.",
            "The `\"text\"` modality, scored in `[0, 1]`.",
            "Its country, like `DE`, or `GENESIS`.",
            "A charset, like `Shift_JIS`.",
            "Self-hosted BentoML, or a hosted API.",
            "Each `entity_type`, enumerated, with its `display_name`.",
            "A `Label` by id.",
            "See [the spec](https://example.com/spec).",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_finding_names_where_its_description_is() {
        let document = json!({
            "$defs": { "Scope": { "properties": { "tags": { "description": "A `Vec<String>`." } } } },
        });
        let findings = rust_in_descriptions(&document);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].path, "/$defs/Scope/properties/tags/description");
        assert_eq!(
            findings[0].to_string(),
            "/$defs/Scope/properties/tags/description: a Rust type, not the JSON shape: `Vec<String>`",
        );
    }

    #[test]
    fn names_come_from_an_openapi_document_too() {
        let document = json!({
            "components": { "schemas": {
                "Policy": { "description": "Holds a `Rule`." },
                "Rule": { "type": "object" },
            } },
        });
        assert_eq!(rust_in_descriptions(&document), []);
    }

    #[test]
    fn a_generic_type_is_known_by_its_instances() {
        let document = json!({
            "description": "Its `AuditLog`.",
            "$defs": { "TextAuditLog": { "type": "array" } },
        });
        assert_eq!(rust_in_descriptions(&document), []);
    }

    #[test]
    fn a_property_or_value_spelled_in_pascal_case_is_known() {
        let document = json!({
            "description": "Either `Explicit` text, or `Pending`.",
            "$defs": { "Bucket": { "properties": { "Explicit": { "type": "string" } } },
                       "State": { "enum": ["Pending", "done"] } },
        });
        assert_eq!(rust_in_descriptions(&document), []);
    }
}
