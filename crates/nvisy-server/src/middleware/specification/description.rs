//! Rustdoc link syntax stripped from the descriptions of a schema.
//!
//! A derived `JsonSchema` takes each doc comment as its `description` word for
//! word, so the types the server publishes (its own, elide's, and the
//! runtime's) would carry rustdoc's links into the `OpenAPI` document.

use std::collections::HashMap;

use serde_json::Value;

/// Strips rustdoc link syntax from every `description` string in `value`,
/// keeping each link's text and dropping its target:
///
/// - a link definition line (`[label]: target`) is removed;
/// - an inline link (`[text](target)`) or a reference link
///   (`[text][label]`, `[label][]`) to a definition becomes its `text`;
/// - a shortcut link (``[`Item`]``, or `[label]` with a definition) becomes
///   its text, the code span kept.
///
/// Links to `http://` and `https://` targets are kept, with their
/// definitions, and so is anything inside a code span or a fenced code block.
/// Other brackets, like `[0, 1]`, are left as written. A literal value (a
/// `const`, `enum`, `default` or example) is data, not documentation, so a
/// `description` inside one is left as written.
pub(crate) fn plain_descriptions(value: &mut Value) {
    walk(value, Keys::Keywords);
}

/// What the keys of a JSON object in a schema or `OpenAPI` document are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keys {
    /// Keywords, such as `type`, `description` or `properties`.
    Keywords,
    /// Names, each mapped to an object whose keys are keywords: a schema's
    /// properties, or a document's responses.
    Names,
    /// Names, each mapped to an object whose keys are names: the maps under
    /// `components`.
    NamedMaps,
}

impl Keys {
    /// What the keys of `value`, under `key`, are, in an object whose keys are
    /// `self`, or `None` when `value` is literal data (a `const`, `enum`,
    /// `default` or example), whose `description` is data too.
    ///
    /// `examples` is both: a schema's is an array of literal values, while an
    /// `OpenAPI` media type's or parameter's maps names to Example Objects,
    /// each with a `description` to strip and a literal `value`.
    pub(crate) fn under(self, key: &str, value: &Value) -> Option<Self> {
        /// Keywords whose value is literal data.
        const LITERALS: [&str; 5] = ["const", "enum", "default", "example", "value"];
        /// Keywords whose value maps names to objects of keywords.
        const NAMED: [&str; 13] = [
            "properties",
            "patternProperties",
            "dependentSchemas",
            "$defs",
            "definitions",
            "paths",
            "responses",
            "content",
            "headers",
            "encoding",
            "links",
            "callbacks",
            "variables",
        ];

        match self {
            Self::NamedMaps => Some(Self::Names),
            Self::Keywords if LITERALS.contains(&key) => None,
            Self::Keywords if key == "examples" => value.is_object().then_some(Self::Names),
            Self::Keywords if key == "components" => Some(Self::NamedMaps),
            Self::Keywords if NAMED.contains(&key) => Some(Self::Names),
            Self::Names | Self::Keywords => Some(Self::Keywords),
        }
    }
}

/// [`plain_descriptions`] over `value`, whose keys are `keys`.
fn walk(value: &mut Value, keys: Keys) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                match value {
                    Value::String(text) if keys == Keys::Keywords && key == "description" => {
                        *text = strip(text, &mut Vec::new());
                    }
                    value => {
                        if let Some(keys) = keys.under(key, value) {
                            walk(value, keys);
                        }
                    }
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| walk(item, Keys::Keywords)),
        _ => {}
    }
}

/// `text` with its rustdoc link syntax stripped, as [`plain_descriptions`]
/// does, each link it held pushed onto `links` as written.
pub(crate) fn strip(text: &str, links: &mut Vec<String>) -> String {
    // Each defined label, and whether its links are stripped: a link to the
    // web is kept. Each line, and whether it is in a fenced code block, whose
    // lines are kept as written.
    let mut labels = HashMap::new();
    let mut rows: Vec<(bool, &str)> = Vec::new();
    for (block, line) in fenced_lines(text) {
        let code = block.is_some();
        if !code && let Some((label, target)) = definition(line) {
            labels.insert(label.to_lowercase(), !web(target));
            if !web(target) {
                links.push(line.trim().to_owned());
                continue;
            }
        }
        // A run of blank prose lines, as a removed definition leaves, reads as one.
        let blank = !code && line.trim().is_empty();
        let after_blank = rows
            .last()
            .is_none_or(|(code, last)| !code && last.trim().is_empty());
        if !(blank && after_blank) {
            rows.push((code, line));
        }
    }
    while rows
        .last()
        .is_some_and(|(code, last)| !code && last.trim().is_empty())
    {
        rows.pop();
    }

    // Prose is unlinked a run at a time; code is copied as written.
    rows.chunk_by(|(a, _), (b, _)| a == b)
        .map(|run| {
            let text = run
                .iter()
                .map(|(_, line)| *line)
                .collect::<Vec<_>>()
                .join("\n");
            if run[0].0 {
                text
            } else {
                unlink(&text, &labels, links)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Each line of `text`, with the number of the fenced code block it is in,
/// fences included, or `None` for prose.
///
/// A block opens with three or more backticks or tildes, and closes on a line
/// of only the same character, at least as many of it.
pub(crate) fn fenced_lines(text: &str) -> Vec<(Option<usize>, &str)> {
    let mut open: Option<(char, usize)> = None;
    let mut blocks = 0;
    text.lines()
        .map(|line| {
            let block = match (open, fence(line)) {
                (None, None) => None,
                (None, Some((marker, len, _))) => {
                    open = Some((marker, len));
                    Some(blocks)
                }
                (Some((marker, len)), Some((closing, run, "")))
                    if closing == marker && run >= len =>
                {
                    open = None;
                    let block = blocks;
                    blocks += 1;
                    Some(block)
                }
                (Some(_), _) => Some(blocks),
            };
            (block, line)
        })
        .collect()
}

/// The marker, its length and the info string of a fence line.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let line = line.trim_start();
    let marker = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = line.trim_start_matches(marker);
    let len = line.len() - rest.len();
    // A backtick line whose info string holds a backtick is a code span.
    let info = rest.trim();
    (len >= 3 && !(marker == '`' && info.contains('`'))).then_some((marker, len, info))
}

/// The label `line` defines and its target, when it is a link definition
/// (`[label]: target`).
fn definition(line: &str) -> Option<(&str, &str)> {
    let (label, target) = line.trim_start().strip_prefix('[')?.split_once("]:")?;
    let target = target.trim();
    let plain = !label.is_empty() && !label.contains(['[', ']']);
    (plain && !target.is_empty() && !target.contains(char::is_whitespace))
        .then_some((label, target))
}

/// Whether `target` is a web address, a link a reader can follow.
fn web(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
}

/// `text` with each link replaced by its text, code spans copied as written,
/// and each link pushed onto `links`. `labels` maps each defined label to
/// whether its links are stripped.
fn unlink(text: &str, labels: &HashMap<String, bool>, links: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['`', '[', '\\']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('\\') {
            let escaped = rest.chars().nth(1).map_or(1, |c| 1 + c.len_utf8());
            out.push_str(&rest[..escaped]);
            rest = &rest[escaped..];
        } else if rest.starts_with('`') {
            let span = code_span(rest);
            out.push_str(&rest[..span]);
            rest = &rest[span..];
        } else if let Some((inner, after)) = bracketed(rest)
            && let Some((kept, consumed)) = link(inner, after, labels)
        {
            let end = inner.len() + 2 + consumed;
            links.push(rest[..end].to_owned());
            out.push_str(&unlink(kept, labels, &mut Vec::new()));
            rest = &rest[end..];
        } else {
            out.push('[');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// The text a link starting `[inner]` keeps, and how much of `after` it
/// consumes, or `None` when `[inner]` is not a link to strip. A reference
/// link is one when its label has a definition or names a Rust item, as
/// rustdoc resolves `[text][Self::digest]` with no definition.
fn link<'a>(
    inner: &'a str,
    after: &str,
    labels: &HashMap<String, bool>,
) -> Option<(&'a str, usize)> {
    if let Some(target) = after.strip_prefix('(') {
        let end = target.find(')')?;
        return (!web(&target[..end])).then_some((inner, end + 2));
    }
    if after.starts_with('[')
        && let Some((written, _)) = bracketed(after)
    {
        let label = if written.is_empty() { inner } else { written };
        let linked = labels
            .get(&label.to_lowercase())
            .copied()
            .unwrap_or_else(|| rust_item(label));
        return linked.then_some((inner, written.len() + 2));
    }
    let code = inner.len() > 1
        && inner.starts_with('`')
        && inner.ends_with('`')
        && code_span(inner) == inner.len();
    let defined = labels.get(&inner.to_lowercase()) == Some(&true);
    (code || defined).then_some((inner, 0))
}

/// Whether `label` names a Rust item: a code span, or a path such as
/// `Disposition::Resolve`, rather than text like `1`.
fn rust_item(label: &str) -> bool {
    let item = label.trim_matches('`');
    item.starts_with(|c: char| c.is_ascii_alphabetic())
        && item
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':'))
}

/// The bytes of the code span `text` starts with: its opening backtick run
/// through the matching closing run, or the run alone when it is not closed.
pub(crate) fn code_span(text: &str) -> usize {
    let run = text.len() - text.trim_start_matches('`').len();
    let fence = &text[..run];
    let mut from = run;
    while let Some(at) = text[from..].find(fence) {
        let end = from + at + run;
        if !text[end..].starts_with('`') {
            return end;
        }
        from = end + text[end..].len() - text[end..].trim_start_matches('`').len();
    }
    run
}

/// The text between the `[` `text` starts with and its matching `]`, and what
/// follows that `]`. Code spans inside are skipped, nested brackets matched.
fn bracketed(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        match rest.as_bytes()[0] {
            b'`' => at += code_span(rest),
            b'\\' => at += 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            b'[' => {
                depth += 1;
                at += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&text[1..at], &text[at + 1..]));
                }
                at += 1;
            }
            b'\n' if rest[1..].starts_with('\n') => return None,
            _ => at += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{plain_descriptions, strip};

    /// `text` with its link syntax stripped.
    fn plain(text: &str) -> String {
        strip(text, &mut Vec::new())
    }

    #[test]
    fn a_link_definition_line_is_dropped() {
        let text = "Built by [`certificate`].\n\n[`certificate`]: crate::report::AppliedReport::certificate";
        assert_eq!(plain(text), "Built by `certificate`.");
    }

    #[test]
    fn an_inline_link_to_a_path_keeps_its_text() {
        assert_eq!(
            plain("The [digest](Self::digest) of it."),
            "The digest of it."
        );
        assert_eq!(plain("See [`Keep`](super::Keep)."), "See `Keep`.");
    }

    #[test]
    fn a_web_link_is_kept() {
        let text = "See [the spec](https://example.com/spec).";
        assert_eq!(plain(text), text);
    }

    #[test]
    fn a_web_reference_link_keeps_its_definition() {
        let text = "Read [the spec][spec].\n\n[spec]: https://example.com/spec";
        assert_eq!(plain(text), text);
    }

    #[test]
    fn brackets_without_a_definition_are_not_a_link() {
        assert_eq!(plain("Element [0][1]."), "Element [0][1].");
        assert_eq!(
            plain("Its [decisions][].\n\n[decisions]: Self::decisions"),
            "Its decisions."
        );
    }

    #[test]
    fn a_reference_to_a_rust_item_needs_no_definition() {
        assert_eq!(
            plain("Wins a [`Resolve`][Disposition::Resolve]."),
            "Wins a `Resolve`."
        );
    }

    #[test]
    fn a_fenced_example_keeps_its_lines() {
        for fence in ["```", "~~~"] {
            let text = format!("Written as:\n\n{fence}\n[label]: literal\n\n\n[`Item`]\n{fence}");
            assert_eq!(plain(&text), text);
        }
    }

    #[test]
    fn a_fence_closes_on_as_many_of_its_own_marker() {
        let text = "Written as:\n\n````\n```\n[`Item`]\n~~~~~\n````\nA [`Tag`].";
        assert_eq!(
            plain(text),
            "Written as:\n\n````\n```\n[`Item`]\n~~~~~\n````\nA `Tag`."
        );
    }

    #[test]
    fn a_shortcut_link_keeps_its_text() {
        assert_eq!(plain("A [`Label`] by id."), "A `Label` by id.");
        assert_eq!(
            plain("Its [decisions].\n\n[decisions]: Self::decisions"),
            "Its decisions."
        );
    }

    #[test]
    fn a_reference_link_keeps_its_text() {
        let text = "Read [the line][line].\n\n[line]: AuditLog::line";
        assert_eq!(plain(text), "Read the line.");
    }

    #[test]
    fn brackets_that_are_not_links_are_left_as_written() {
        for text in [
            "Clamped to `[0, 1]`.",
            "A template like `[{label}]`.",
            "A range [0, 1] of scores.",
            "An array: `{\"entities\": [...]}`.",
            "Its [`Label`]: the id names it.",
        ] {
            let expected = text.replace("[`Label`]", "`Label`");
            assert_eq!(plain(text), expected);
        }
    }

    #[test]
    fn a_definition_in_the_middle_leaves_no_double_blank() {
        let text = "One [`A`].\n\n[`A`]: crate::A\n\nTwo.";
        assert_eq!(plain(text), "One `A`.\n\nTwo.");
    }

    #[test]
    fn a_prose_line_starting_with_a_link_is_not_a_definition() {
        let text = "Plain.\n[`GeneralizeDate`] only reasons about dates, so it is a [`TryOperator`]: a\nvalue that does not parse is declined.";
        assert_eq!(
            plain(text),
            "Plain.\n`GeneralizeDate` only reasons about dates, so it is a `TryOperator`: a\nvalue that does not parse is declined.",
        );
    }

    #[test]
    fn every_description_in_a_document_is_stripped() {
        let mut document = json!({
            "description": "A [`Label`].",
            "properties": {
                "id": { "description": "Its [id](Self::id).\n\n[`Label`]: crate::Label" },
                "description": { "type": "string" },
            },
            "responses": [{ "description": "A [`Tag`]." }],
            "const": { "description": "[`Label`]" },
            "$defs": { "default": { "description": "A [`Tag`]." } },
            "paths": { "/tags": { "get": { "responses": {
                "default": { "description": "A [`Tag`]." },
                "200": { "content": { "application/json": { "examples": {
                    "sample": {
                        "description": "A [`Tag`].",
                        "value": { "description": "[`Tag`]" },
                    },
                } } } },
            } } } },
            "examples": [{ "description": "[`Tag`]" }],
        });
        plain_descriptions(&mut document);
        assert_eq!(document["description"], "A `Label`.");
        assert_eq!(
            document.pointer("/properties/id/description"),
            Some(&json!("Its id."))
        );
        assert_eq!(
            document.pointer("/properties/description"),
            Some(&json!({ "type": "string" })),
        );
        assert_eq!(
            document.pointer("/responses/0/description"),
            Some(&json!("A `Tag`."))
        );
        // A literal value is data; a schema named like a keyword is a schema.
        assert_eq!(
            document.pointer("/const/description"),
            Some(&json!("[`Label`]"))
        );
        assert_eq!(
            document.pointer("/$defs/default/description"),
            Some(&json!("A `Tag`."))
        );
        assert_eq!(
            document.pointer("/paths/~1tags/get/responses/default/description"),
            Some(&json!("A `Tag`."))
        );
        // An Example Object is documented; its value and a schema's examples
        // are data.
        let example = "/paths/~1tags/get/responses/200/content/application~1json/examples/sample";
        assert_eq!(
            document.pointer(&format!("{example}/description")),
            Some(&json!("A `Tag`."))
        );
        assert_eq!(
            document.pointer(&format!("{example}/value/description")),
            Some(&json!("[`Tag`]"))
        );
        assert_eq!(
            document.pointer("/examples/0/description"),
            Some(&json!("[`Tag`]"))
        );
    }
}
