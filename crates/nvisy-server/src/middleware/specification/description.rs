//! Rustdoc link syntax stripped from the descriptions of a schema.
//!
//! A derived `JsonSchema` takes each doc comment as its `description` word for
//! word, so the types the server publishes (its own, elide's, and the
//! runtime's) would carry rustdoc's links into the `OpenAPI` document.

use std::collections::HashSet;

use serde_json::Value;

/// Strips rustdoc link syntax from every `description` string in `value`,
/// keeping each link's text and dropping its target:
///
/// - a link definition line (`[label]: target`) is removed;
/// - an inline link (`[text](target)`) or a reference link
///   (`[text][label]`) becomes its `text`;
/// - a shortcut link (``[`Item`]``, or `[label]` with a definition) becomes
///   its text, the code span kept.
///
/// Links to `http://` and `https://` targets are kept, and so is anything
/// inside a code span. Other brackets, like `[0, 1]`, are left as written.
pub(crate) fn plain_descriptions(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                match value {
                    Value::String(text) if key == "description" => {
                        *text = strip(text, &mut Vec::new());
                    }
                    value => plain_descriptions(value),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(plain_descriptions),
        _ => {}
    }
}

/// `text` with its rustdoc link syntax stripped, as [`plain_descriptions`]
/// does, each link it held pushed onto `links` as written.
pub(crate) fn strip(text: &str, links: &mut Vec<String>) -> String {
    let mut labels = HashSet::new();
    let mut kept = Vec::new();
    for line in text.lines() {
        match definition(line) {
            Some(label) => {
                labels.insert(label.to_lowercase());
                links.push(line.trim().to_owned());
            }
            None => kept.push(line),
        }
    }

    let mut prose: Vec<&str> = Vec::with_capacity(kept.len());
    for line in kept {
        let blank = line.trim().is_empty();
        if !(blank && prose.last().is_none_or(|last| last.trim().is_empty())) {
            prose.push(line);
        }
    }
    while prose.last().is_some_and(|last| last.trim().is_empty()) {
        prose.pop();
    }

    unlink(&prose.join("\n"), &labels, links)
}

/// The label `line` defines, when it is a link definition (`[label]: target`).
fn definition(line: &str) -> Option<&str> {
    let (label, target) = line.trim_start().strip_prefix('[')?.split_once("]:")?;
    let target = target.trim();
    let plain = !label.is_empty() && !label.contains(['[', ']']);
    (plain && !target.is_empty() && !target.contains(char::is_whitespace)).then_some(label)
}

/// `text` with each link replaced by its text, code spans copied as written,
/// and each link pushed onto `links`.
fn unlink(text: &str, labels: &HashSet<String>, links: &mut Vec<String>) -> String {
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
/// consumes, or `None` when `[inner]` is not a link to strip.
fn link<'a>(inner: &'a str, after: &str, labels: &HashSet<String>) -> Option<(&'a str, usize)> {
    if let Some(target) = after.strip_prefix('(') {
        let end = target.find(')')?;
        let target = &target[..end];
        let web = target.starts_with("http://") || target.starts_with("https://");
        return (!web).then_some((inner, end + 2));
    }
    if after.starts_with('[')
        && let Some((label, _)) = bracketed(after)
    {
        return Some((inner, label.len() + 2));
    }
    let code = inner.len() > 1
        && inner.starts_with('`')
        && inner.ends_with('`')
        && code_span(inner) == inner.len();
    (code || labels.contains(&inner.to_lowercase())).then_some((inner, 0))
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
    }
}
