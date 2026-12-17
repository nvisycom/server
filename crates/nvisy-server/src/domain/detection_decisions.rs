//! A detection's reviewer edits as attributed decisions.
//!
//! An [`EditSet`] is stored one decision per row, each keyed by what it is about,
//! so a rewrite can tell which decisions changed and credit only those to the
//! writer. [`split`] turns a set into keyed decisions, [`merge`] joins decisions
//! back into one set, and [`apply`] lands them on a report under each decision's
//! author, so every audit event names the reviewer who made that decision.
//!
//! Keys follow elide's own channels: a retag is split into its relabel and its
//! relocation, so two reviewers correcting one entity's label and span are each
//! credited with their own correction. An added entity has no id until it is
//! applied, so it is keyed by its content: identical adds redact the same span,
//! so they are one decision.

use std::collections::HashSet;

use elide_runtime::elide::entity::LabelRef;
use elide_runtime::elide::modality::Modality;
use elide_runtime::elide::modality::audio::Audio;
use elide_runtime::elide::modality::image::Image;
use elide_runtime::elide::modality::tabular::Tabular;
use elide_runtime::elide::modality::text::Text;
use elide_runtime::elide::report::{Parts, Report};
use elide_runtime::governance::policy::Policy;
use elide_runtime::review::{Edit, EditBucket, EditSet, HiddenChoices, HiddenContentEdits, Retag};
use nvisy_postgres::model::WorkspaceDetectionEdit;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::response::{ErrorKind, Result};

/// One reviewer decision: an [`EditSet`] holding exactly one edit, and the key
/// naming what it is about.
#[derive(Debug, Clone)]
pub(crate) struct Decision {
    /// What the decision is about: its modality, channel, and target.
    pub key: String,
    /// The decision itself.
    pub edits: EditSet,
}

/// Splits `edits` into one [`Decision`] per question it answers.
///
/// A retag setting both a label and a location becomes two decisions. A
/// decision repeated within the set collapses into one, the last one kept; for
/// an added entity, a repeat is an identical add, which redacts the same span.
///
/// # Errors
///
/// - `InternalServerError` if an edit cannot be encoded for its key.
pub(crate) fn split(edits: &EditSet) -> Result<Vec<Decision>> {
    let mut decisions = Decisions::default();
    split_bucket::<Text>(edits, &mut decisions)?;
    split_bucket::<Tabular>(edits, &mut decisions)?;
    split_bucket::<Image>(edits, &mut decisions)?;
    split_bucket::<Audio>(edits, &mut decisions)?;
    split_hidden(&edits.hidden, &mut decisions);
    Ok(decisions.into_vec())
}

/// Checks that every label `edits` gives an entity, by adding it or by
/// relabelling it, is one `policies` scope.
///
/// A policy acts only on the labels it scopes, so an entity under any other
/// label would reach no rule or fallback, and redaction refuses it.
///
/// # Errors
///
/// - `BadRequest` naming each label no policy scopes.
pub(crate) fn check_labels_scoped(edits: &EditSet, policies: &[Policy]) -> Result<()> {
    let scoped: HashSet<LabelRef> = policies.iter().flat_map(Policy::label_scope).collect();
    let mut unscoped: Vec<LabelRef> = Vec::new();
    labels_given::<Text>(edits, &mut unscoped);
    labels_given::<Tabular>(edits, &mut unscoped);
    labels_given::<Image>(edits, &mut unscoped);
    labels_given::<Audio>(edits, &mut unscoped);
    unscoped.retain(|label| !scoped.contains(label));
    unscoped.sort();
    unscoped.dedup();
    if unscoped.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = unscoped.iter().map(LabelRef::as_str).collect();
    Err(ErrorKind::BadRequest.with_message(format!(
        "No policy of this detection scopes the label{} {}, so nothing could redact it",
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    )))
}

/// Pushes onto `labels` each label one modality's `edits` give an entity.
fn labels_given<M: EditBucket>(edits: &EditSet, labels: &mut Vec<LabelRef>) {
    for edit in M::bucket(edits) {
        match edit {
            Edit::Add(add) => labels.push(add.label.clone()),
            Edit::Retag(retag) => labels.extend(retag.label.clone()),
            Edit::Suppress(_) => {}
        }
    }
}

/// Joins decisions back into one [`EditSet`].
///
/// # Errors
///
/// - `BadRequest` if a decision to remove all hidden content is joined with an
///   item-by-item one: the two answer the same question differently.
pub(crate) fn merge<'a>(decisions: impl IntoIterator<Item = &'a EditSet>) -> Result<EditSet> {
    let mut merged = EditSet::default();
    let mut choices = HiddenChoices::default();
    let mut remove_all = None;
    for set in decisions {
        merged.text.extend(set.text.iter().cloned());
        merged.tabular.extend(set.tabular.iter().cloned());
        merged.image.extend(set.image.iter().cloned());
        merged.audio.extend(set.audio.iter().cloned());
        match &set.hidden {
            HiddenContentEdits::Choose(chosen) => {
                choices.remove.extend(chosen.remove.iter().cloned());
                choices.keep.extend(chosen.keep.iter().cloned());
            }
            HiddenContentEdits::RemoveAll(all) => remove_all = Some(all.clone()),
        }
    }
    merged.hidden = match remove_all {
        None => HiddenContentEdits::Choose(choices),
        Some(all) if choices.remove.is_empty() && choices.keep.is_empty() => {
            HiddenContentEdits::RemoveAll(all)
        }
        Some(_) => {
            return Err(ErrorKind::BadRequest.with_message(
                "Removing all hidden content contradicts an item-by-item hidden-content decision",
            ));
        }
    };
    Ok(merged)
}

/// Lands attributed decisions on `report`, each under its author.
///
/// Every decision is checked together first, so decisions by different authors
/// that contradict each other are rejected before anything lands. Each author's
/// decisions are then applied as one review in the order the authors first
/// appear, naming that author as the reviewer.
///
/// # Errors
///
/// - `BadRequest` if the decisions do not apply to the report, or contradict
///   each other.
pub(crate) fn apply(report: &mut Report, decisions: &[(Uuid, EditSet)]) -> Result<()> {
    merge(decisions.iter().map(|(_, edits)| edits))?.validate(report)?;

    let mut authors: Vec<Uuid> = Vec::new();
    for (author, _) in decisions {
        if !authors.contains(author) {
            authors.push(*author);
        }
    }
    for author in authors {
        let own = merge(
            decisions
                .iter()
                .filter(|(by, _)| *by == author)
                .map(|(_, edits)| edits),
        )?;
        own.apply(report, &author.to_string())?;
    }
    Ok(())
}

/// How many findings in `report` stand: entities redaction would act on,
/// those neither detection nor a reviewer dropped, or that a reviewer
/// confirmed since.
pub(crate) fn finding_count(report: &Report) -> i32 {
    let count = report
        .parts()
        .entities()
        .filter(|part| !part.entity().is_suppressed())
        .count();
    i32::try_from(count).unwrap_or(i32::MAX)
}

/// The accounts the reviewer events in a report's parts name, sorted by id.
///
/// Every decision this server lands names its author by account id, so each
/// reviewer an entity's trail names is an account. A name that is not an account id is
/// skipped.
pub(crate) fn reviewers(parts: Parts<'_>) -> Vec<Uuid> {
    parts
        .reviewers()
        .into_iter()
        .filter_map(|by| by.parse().ok())
        .collect()
}

/// Decodes stored decisions into `(author, decision)` pairs, in stored order.
///
/// # Errors
///
/// - `InternalServerError` if a stored decision no longer decodes: redacting
///   without it would silently drop a reviewer's decision.
pub(crate) fn decode(
    rows: impl IntoIterator<Item = WorkspaceDetectionEdit>,
) -> Result<Vec<(Uuid, EditSet)>> {
    rows.into_iter()
        .map(|row| {
            let edits = serde_json::from_value(row.edit.as_value().clone()).map_err(|err| {
                ErrorKind::InternalServerError
                    .with_message("A stored reviewer edit is malformed")
                    .with_context(format!("decision `{}`: {err}", row.decision_key))
            })?;
            Ok((row.account_id, edits))
        })
        .collect()
}

/// Decisions in first-seen order, a repeated key replacing the earlier one.
#[derive(Default)]
struct Decisions(Vec<Decision>);

impl Decisions {
    fn insert(&mut self, key: String, edits: EditSet) {
        match self.0.iter_mut().find(|decision| decision.key == key) {
            Some(decision) => decision.edits = edits,
            None => self.0.push(Decision { key, edits }),
        }
    }

    fn into_vec(self) -> Vec<Decision> {
        self.0
    }
}

/// Splits one modality's edits into decisions.
fn split_bucket<M>(edits: &EditSet, decisions: &mut Decisions) -> Result<()>
where
    M: EditBucket,
    Edit<M>: Serialize,
{
    let name = <M as Modality>::NAME;
    for edit in M::bucket(edits) {
        match edit {
            Edit::Add(_) => {
                let digest = content_digest(edit)?;
                decisions.insert(format!("{name}:add:{digest}"), single::<M>(edit.clone()));
            }
            Edit::Retag(retag) => {
                let mut split_any = false;
                if retag.label.is_some() {
                    let relabel = Retag {
                        location: None,
                        ..retag.clone()
                    };
                    decisions.insert(
                        format!("{name}:relabel:{}", retag.id),
                        single::<M>(Edit::Retag(relabel)),
                    );
                    split_any = true;
                }
                if retag.location.is_some() {
                    let relocate = Retag {
                        label: None,
                        ..retag.clone()
                    };
                    decisions.insert(
                        format!("{name}:relocate:{}", retag.id),
                        single::<M>(Edit::Retag(relocate)),
                    );
                    split_any = true;
                }
                if !split_any {
                    // A retag changing nothing still reaches validation as given.
                    decisions.insert(
                        format!("{name}:retag:{}", retag.id),
                        single::<M>(edit.clone()),
                    );
                }
            }
            Edit::Suppress(suppress) => {
                decisions.insert(
                    format!("{name}:suppress:{}", suppress.id),
                    single::<M>(edit.clone()),
                );
            }
        }
    }
    Ok(())
}

/// Splits the hidden-content decisions: one per item, or the single decision to
/// remove them all.
fn split_hidden(hidden: &HiddenContentEdits, decisions: &mut Decisions) {
    match hidden {
        HiddenContentEdits::Choose(choices) => {
            for choice in &choices.remove {
                let chosen = HiddenChoices::default().remove(choice.clone());
                decisions.insert(format!("hidden:{}", choice.id), hidden_set(chosen.into()));
            }
            for choice in &choices.keep {
                let chosen = HiddenChoices::default().keep(choice.clone());
                decisions.insert(format!("hidden:{}", choice.id), hidden_set(chosen.into()));
            }
        }
        HiddenContentEdits::RemoveAll(all) => {
            decisions.insert("hidden:all".to_owned(), hidden_set(all.clone().into()));
        }
    }
}

/// An edit set holding only `edit`.
fn single<M: EditBucket>(edit: Edit<M>) -> EditSet {
    let mut set = EditSet::default();
    set.edit(edit);
    set
}

/// An edit set holding only `hidden`.
fn hidden_set(hidden: HiddenContentEdits) -> EditSet {
    EditSet {
        hidden,
        ..EditSet::default()
    }
}

/// A hex SHA-256 of an edit's encoding. The edit is typed, so its fields encode
/// in declaration order and the digest is stable for equal edits.
fn content_digest<M>(edit: &Edit<M>) -> Result<String>
where
    M: EditBucket,
    Edit<M>: Serialize,
{
    let bytes = serde_json::to_vec(edit).map_err(|err| {
        ErrorKind::InternalServerError
            .with_message("Failed to encode a reviewer edit")
            .with_context(err.to_string())
    })?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use elide_runtime::elide::entity::LabelRef;
    use elide_runtime::elide::modality::text::TextLocation;
    use elide_runtime::review::{Add, HiddenChoice, RemoveAll, Suppress};

    use super::*;

    fn retag(id: Uuid, label: Option<&str>, location: Option<TextLocation>) -> Edit<Text> {
        Edit::Retag(Retag {
            id,
            label: label.map(LabelRef::new),
            location,
            reason: None,
        })
    }

    fn add(at: (usize, usize)) -> Edit<Text> {
        Edit::Add(Add {
            label: LabelRef::new("phone_number"),
            location: TextLocation::inline(at.0..at.1),
            part: Vec::new(),
            reason: None,
        })
    }

    fn set(edits: impl IntoIterator<Item = Edit<Text>>) -> EditSet {
        let mut set = EditSet::default();
        for edit in edits {
            set.edit(edit);
        }
        set
    }

    fn keys(decisions: &[Decision]) -> Vec<&str> {
        decisions.iter().map(|d| d.key.as_str()).collect()
    }

    #[test]
    fn a_retag_splits_into_its_relabel_and_its_relocation() -> Result<()> {
        let id = Uuid::now_v7();
        let decisions = split(&set([retag(
            id,
            Some("person_name"),
            Some(TextLocation::inline(0..4)),
        )]))?;
        assert_eq!(
            keys(&decisions),
            [format!("text:relabel:{id}"), format!("text:relocate:{id}"),]
        );
        assert!(decisions.iter().all(|d| d.edits.len() == 1));
        Ok(())
    }

    #[test]
    fn repeated_decisions_collapse_into_one() -> Result<()> {
        let id = Uuid::now_v7();
        let suppress = || Edit::Suppress(Suppress { id, reason: None });
        let decisions = split(&set([
            suppress(),
            suppress(),
            add((10, 22)),
            add((10, 22)),
            add((30, 40)),
        ]))?;
        let keys = keys(&decisions);
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert_eq!(keys[0], format!("text:suppress:{id}"));
        assert!(keys[1].starts_with("text:add:") && keys[2].starts_with("text:add:"));
        assert_ne!(
            keys[1], keys[2],
            "adds at different spans are different decisions"
        );
        Ok(())
    }

    #[test]
    fn hidden_choices_are_keyed_by_item() -> Result<()> {
        let (kept, removed) = (Uuid::now_v7(), Uuid::now_v7());
        let edits = EditSet {
            hidden: HiddenChoices::default()
                .remove(HiddenChoice::new(removed))
                .keep(HiddenChoice::new(kept))
                .into(),
            ..EditSet::default()
        };
        let decisions = split(&edits)?;
        assert_eq!(
            keys(&decisions),
            [format!("hidden:{removed}"), format!("hidden:{kept}")]
        );

        let all = EditSet {
            hidden: RemoveAll::default().into(),
            ..EditSet::default()
        };
        assert_eq!(keys(&split(&all)?), ["hidden:all"]);
        Ok(())
    }

    #[test]
    fn merging_split_decisions_restores_every_edit() -> Result<()> {
        let id = Uuid::now_v7();
        let edits = set([
            retag(id, Some("person_name"), Some(TextLocation::inline(0..4))),
            add((10, 22)),
        ]);
        let decisions = split(&edits)?;
        let merged = merge(decisions.iter().map(|d| &d.edits))?;
        // The retag comes back as its two halves, which elide treats as one.
        assert_eq!(merged.text.len(), 3);
        Ok(())
    }

    #[test]
    fn removing_all_hidden_content_cannot_merge_with_a_choice() {
        let all = EditSet {
            hidden: RemoveAll::default().into(),
            ..EditSet::default()
        };
        let choice = EditSet {
            hidden: HiddenChoices::default()
                .keep(HiddenChoice::new(Uuid::now_v7()))
                .into(),
            ..EditSet::default()
        };
        let err = merge([&all, &choice]).expect_err("the two answer one question differently");
        assert_eq!(err.kind(), ErrorKind::BadRequest);
    }
}
