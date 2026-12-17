//! Policy service inputs.

use elide_runtime::elide::entity::{LabelRef, builtins};
use elide_runtime::governance::policy::{LabelScope, Policy, PolicyRule, TemplateOrigin};
use elide_runtime::governance::redaction::Fallback;
use elide_runtime::template::PolicyTemplate;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// A hand-authored policy body: the parts of a definition a caller sets, without
/// the server-owned `id` and `template` origin.
#[derive(Clone)]
pub struct PolicyDraftInput {
    /// Human-readable name.
    pub name: String,
    /// Optional description for reviewers.
    pub description: Option<String>,
    /// What this policy detects: named, attributed label sets.
    pub scopes: Vec<LabelScope>,
    /// Ordered rules. First match wins within this policy.
    pub rules: Vec<PolicyRule>,
    /// What happens, in every modality, to what the policy scopes and no rule
    /// claimed.
    pub fallback: Fallback,
}

impl PolicyDraftInput {
    /// Builds a full engine [`Policy`], stamping a fresh `id` and the given
    /// `template` origin (`None` for a hand-authored body).
    pub fn into_definition(self, template: Option<TemplateOrigin>) -> Policy {
        Policy {
            id: Uuid::now_v7(),
            name: self.name.into(),
            description: self.description.map(Into::into),
            template,
            scopes: self.scopes,
            rules: self.rules,
            fallback: self.fallback,
        }
    }
}

/// Where a new policy's body comes from: exactly one source.
#[derive(Clone)]
pub enum PolicyBodyInput {
    /// Seed the body from a built-in policy template.
    Template {
        /// The built-in policy template to seed from.
        template: PolicyTemplate,
    },
    /// An inline structured policy body consumed by the engine.
    Inline {
        /// The client-authored policy body.
        definition: Box<PolicyDraftInput>,
    },
}

impl PolicyBodyInput {
    /// Resolves the body source into a concrete policy definition with a fresh
    /// `id`. An inline body carries no template origin; a template body keeps the
    /// template's own origin.
    #[must_use]
    pub fn into_definition(self) -> Policy {
        match self {
            PolicyBodyInput::Inline { definition } => definition.into_definition(None),
            PolicyBodyInput::Template { template } => Policy {
                id: Uuid::now_v7(),
                ..template.build().policy
            },
        }
    }
}

/// A derived policy: a bare list of built-in labels, each removed in every
/// modality, plus `unresolved`, the label a reviewer's addition carries until
/// it is given another. Minted (or reused) when a detection runs over labels
/// rather than named policies.
#[derive(Clone)]
pub struct DerivedPolicyInput {
    /// The built-in labels to detect and remove.
    pub labels: Vec<String>,
}

impl DerivedPolicyInput {
    /// The content-address hash of the definition these labels derive.
    ///
    /// It is SHA-256 over the definition's JSON, without the `id` and name a
    /// minted policy is given. Labels are sorted and deduplicated first, so the
    /// same set hashes equally in any order and an identical derived policy is
    /// reused rather than duplicated. A change to what a derived policy does
    /// changes the hash, so a policy derived before it is never reused for one
    /// derived after.
    ///
    /// # Panics
    ///
    /// If the definition does not serialize to JSON, which a policy always does.
    #[must_use]
    pub fn content_hash(&self) -> Vec<u8> {
        let definition = self.definition(Uuid::nil(), "");
        let json = serde_json::to_vec(&definition).expect("a policy serializes to JSON");
        Sha256::digest(json).to_vec()
    }

    /// Builds the definition a derived policy holds, one scope over the labels,
    /// each removed, under `name`, with a fresh `id`.
    #[must_use]
    pub fn into_definition(self, name: &str) -> Policy {
        self.definition(Uuid::now_v7(), name)
    }

    /// The definition these labels derive, as `id` named `name`.
    fn definition(&self, id: Uuid, name: &str) -> Policy {
        let unresolved = LabelRef::from(&*builtins::UNRESOLVED);
        let mut labels: Vec<&str> = self.labels.iter().map(String::as_str).collect();
        labels.push(unresolved.as_str());
        labels.sort_unstable();
        labels.dedup();
        Policy {
            id,
            name: name.to_owned().into(),
            description: None,
            template: None,
            scopes: vec![LabelScope::new(
                name.to_owned(),
                labels.into_iter().map(LabelRef::new),
            )],
            rules: Vec::new(),
            fallback: Fallback::default(),
        }
    }
}

/// Input for creating an authored policy: the body plus optional identity
/// overrides.
pub struct CreatePolicyInput {
    /// Optional display name override.
    pub display_name: Option<String>,
    /// Optional description override.
    pub description: Option<String>,
    /// The source of the policy body.
    pub body: PolicyBodyInput,
}

/// Input for updating an authored policy. Replacing the definition replaces the
/// whole body; the template origin is server-owned and preserved.
pub struct UpdatePolicyInput {
    /// New display name.
    pub display_name: Option<String>,
    /// New description (outer `Some` sets it, inner `None` clears it).
    pub description: Option<Option<String>>,
    /// New policy body, replacing the stored definition.
    pub definition: Option<PolicyDraftInput>,
}

#[cfg(test)]
mod tests {
    use elide_runtime::governance::redaction::TextRedaction;

    use super::*;

    #[test]
    fn derived_policy_removes_the_picked_labels_in_every_modality() {
        let body = DerivedPolicyInput {
            labels: vec![
                "person_name".to_owned(),
                "email_address".to_owned(),
                "person_name".to_owned(),
            ],
        };

        let definition = body.into_definition("d-abc123");
        assert_eq!(&*definition.name, "d-abc123");
        assert!(definition.rules.is_empty());
        assert_eq!(definition.scopes.len(), 1);
        let labels: Vec<&str> = definition.scopes[0]
            .labels
            .iter()
            .map(LabelRef::as_str)
            .collect();
        assert_eq!(labels, vec!["email_address", "person_name", "unresolved"]);
        assert_eq!(definition.fallback, Fallback::default());
    }

    #[test]
    fn derived_hash_is_order_insensitive() {
        let a = DerivedPolicyInput {
            labels: vec!["person_name".to_owned(), "email_address".to_owned()],
        };
        let b = DerivedPolicyInput {
            labels: vec!["email_address".to_owned(), "person_name".to_owned()],
        };
        assert_eq!(a.content_hash(), b.content_hash());

        let different = DerivedPolicyInput {
            labels: vec!["ip_address".to_owned()],
        };
        assert_ne!(a.content_hash(), different.content_hash());
    }

    /// The hash covers the action, so a policy derived when labels were
    /// removed only from text and cells is not reused for these labels now.
    #[test]
    fn derived_hash_covers_the_action() {
        let body = DerivedPolicyInput {
            labels: vec!["email_address".to_owned()],
        };
        let text_only = Policy {
            fallback: Fallback::keep().with_text_and_cells(TextRedaction::Remove),
            ..body.definition(Uuid::nil(), "")
        };
        let text_only = serde_json::to_vec(&text_only).expect("a policy serializes");
        assert_ne!(body.content_hash(), Sha256::digest(text_only).to_vec());
    }
}
