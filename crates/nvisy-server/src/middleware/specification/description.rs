//! Rustdoc link syntax stripped from the descriptions of a schema.
//!
//! A derived `JsonSchema` takes each doc comment as its `description` word for
//! word, so the types the server publishes (its own, elide's, and the
//! runtime's) would carry rustdoc's links into the `OpenAPI` document.

use std::ops::Range;

use pulldown_cmark::{BrokenLink, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use serde_json::Value;

/// Strips rustdoc link syntax from every `description` string in `value`,
/// read as `CommonMark` as rustdoc reads it, keeping each link's text and
/// dropping its target:
///
/// - a link definition line (`[label]: target`) is removed;
/// - an inline link (`[text](target)`) becomes its `text`, and so does a
///   reference link (`[text][label]`, `[label][]`) to a definition or to a
///   Rust path;
/// - a shortcut link (``[`Item`]``, or `[label]` with a definition) becomes
///   its text, the code span kept.
///
/// Links to `http://` and `https://` targets are kept, with their
/// definitions, and so are autolinks and anything in code. Other brackets,
/// like `[0, 1]`, are left as written. A literal value (a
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
/// does, each link it held pushed onto `links` as written: its definitions
/// first, then its links.
pub(crate) fn strip(text: &str, links: &mut Vec<String>) -> String {
    let parser = Parser::new_with_broken_link_callback(text, Options::empty(), Some(rust_link));

    // Each definition's lines, and whether its target is on the web.
    let mut definitions: Vec<(Range<usize>, bool)> = parser
        .reference_definitions()
        .iter()
        .map(|(_, definition)| (lines(text, &definition.span), web(&definition.dest)))
        .collect();

    // Each link to strip, with the range of its text; and each top-level
    // block, outside which is only blank lines and definitions.
    let mut stripped: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let mut blocks: Vec<Range<usize>> = Vec::new();
    let mut open: Option<(Range<usize>, Option<Range<usize>>)> = None;
    let mut depth = 0usize;
    for (event, range) in parser.into_offset_iter() {
        if depth == 0 {
            blocks.push(range.clone());
        }
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        match (event, &mut open) {
            (
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }),
                None,
            ) if !matches!(link_type, LinkType::Autolink | LinkType::Email) && !web(&dest_url) => {
                // The parser's range for a collapsed link stops before its `[]`.
                let collapsed =
                    matches!(link_type, LinkType::Collapsed | LinkType::CollapsedUnknown)
                        && text[range.end..].starts_with("[]");
                open = Some((range.start..range.end + if collapsed { 2 } else { 0 }, None));
            }
            (Event::End(TagEnd::Link), Some(_)) => {
                let (link, kept) = open.take().expect("a link is open");
                let kept = kept.unwrap_or(link.start..link.start);
                stripped.push((link, kept));
            }
            (_, Some((_, kept))) => {
                *kept = Some(kept.as_ref().map_or(range.clone(), |kept| {
                    kept.start.min(range.start)..kept.end.max(range.end)
                }));
            }
            _ => {}
        }
    }

    // A definition whose label another already took is missing from the
    // parser's map, but is still a line outside every block.
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let range = at..at + line.len();
        at = range.end;
        let outside = blocks
            .iter()
            .all(|block| block.end <= range.start || range.end <= block.start);
        let known = definitions
            .iter()
            .any(|(lines, _)| lines.contains(&range.start));
        if outside
            && !known
            && let Some((_, definition)) = Parser::new(line).reference_definitions().iter().next()
        {
            definitions.push((range, web(&definition.dest)));
        }
    }
    definitions.retain(|(_, web)| !web);
    definitions.sort_by_key(|(range, _)| range.start);
    links.extend(
        definitions
            .iter()
            .map(|(range, _)| text[range.clone()].trim().to_owned()),
    );
    links.extend(
        stripped
            .iter()
            .map(|(link, _)| text[link.clone()].to_owned()),
    );

    let mut edits: Vec<(Range<usize>, Option<Range<usize>>)> = definitions
        .into_iter()
        .map(|(range, _)| (range, None))
        .chain(stripped.into_iter().map(|(link, kept)| (link, Some(kept))))
        .collect();
    edits.sort_by_key(|(range, _)| range.start);

    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, kept) in edits {
        if range.start < at {
            continue;
        }
        out.push_str(&text[at..range.start]);
        at = range.end;
        match kept {
            Some(kept) => out.push_str(&text[kept]),
            // A definition after a blank line takes the blank lines after it
            // too, so that the text reads as one blank line where it was.
            None if out.trim_end().is_empty() || out.ends_with("\n\n") => {
                while let Some(line) = text[at..].split_inclusive('\n').next()
                    && line.trim().is_empty()
                {
                    at += line.len();
                }
            }
            None => {}
        }
    }
    out.push_str(&text[at..]);
    out.truncate(out.trim_end().len());
    out
}

/// The range of the whole lines of `text` that `span` is on, with the line
/// ending after them.
fn lines(text: &str, span: &Range<usize>) -> Range<usize> {
    let start = text[..span.start].rfind('\n').map_or(0, |at| at + 1);
    let end = if text[..span.end].ends_with('\n') {
        span.end
    } else {
        text[span.end..]
            .find('\n')
            .map_or(text.len(), |at| span.end + at + 1)
    };
    start..end
}

/// Resolves a link with no definition that rustdoc would resolve to a Rust
/// item: a bracketed code span (``[`Item`]``), or a reference to a path
/// (`[text][Disposition::Resolve]`). Other brackets, like `[0, 1]`, are text.
fn rust_link(link: BrokenLink<'_>) -> Option<(CowStr<'_>, CowStr<'_>)> {
    let BrokenLink {
        link_type,
        reference: label,
        ..
    } = link;
    let item = match link_type {
        LinkType::Shortcut => {
            label.len() > 2
                && label.starts_with('`')
                && label.ends_with('`')
                && !label.trim_matches('`').contains('`')
        }
        _ => rust_item(&label),
    };
    item.then_some((label, CowStr::Borrowed("")))
}

/// Whether `target` is a web address, a link a reader can follow.
fn web(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://")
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
    fn a_definition_of_a_label_already_defined_is_dropped() {
        let text = "Its [`Location`] and [`location`].\n\n[`Location`]: Modality::Location\n[`location`]: Entity::location";
        assert_eq!(plain(text), "Its `Location` and `location`.");
    }

    #[test]
    fn a_web_link_definition_keeps_its_brackets() {
        let text = "Through [`Edit::Add`].\n\n[`Edit::Add`]: https://docs.rs/elide";
        assert_eq!(plain(text), text);
    }

    #[test]
    fn an_autolink_is_kept() {
        for text in ["Write to <team@example.com>.", "See <https://example.com>."] {
            assert_eq!(plain(text), text);
        }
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
