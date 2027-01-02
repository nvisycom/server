//! Workspace policy domain logic: create (authored), find-or-create (derived),
//! read, list, update, promote (derived → authored), and delete.
//!
//! Holds the policy rules — derived content-addressing, the authored/derived
//! split, and derived-policy immutability — in one place, factored out of the handler
//! so they can be reasoned about (and tested) independently of the HTTP flow.

use elide_runtime::governance::compile_catalog;
use elide_runtime::governance::policy::Policy;
use nvisy_postgres::model::{NewWorkspacePolicy, WorkspacePolicy, WorkspacePolicyVersion};
use nvisy_postgres::query::{
    DerivedPolicy, PolicyWithVersion, WorkspacePolicyRepository, WorkspacePolicyVersionRepository,
};
use nvisy_postgres::types::{CursorPage, CursorPagination, PolicyKind, TimeCursor, WithAccountRef};
use nvisy_postgres::{AsyncConnection, PgClient, PgConn, model};
use uuid::Uuid;

use crate::domain::input::{CreatePolicyInput, DerivedPolicyInput, UpdatePolicyInput};
use crate::domain::json::{encode, parse_policy_definition};
use crate::response::{Error, ErrorKind, Resource, Result};
use crate::service::event;
use crate::service::event::EventEmitter;

/// Tracing target for policy domain operations.
const TRACING_TARGET: &str = "nvisy_server::domain::policy";

/// Creates, reads, updates, and deletes workspace policies.
///
/// Holds the Postgres client and acquires its own connection per call, so each
/// method is a self-contained transaction. Resolved per request from
/// [`ServiceState`].
///
/// [`ServiceState`]: crate::service::ServiceState
#[derive(Clone)]
pub struct WorkspacePolicyService {
    postgres: PgClient,
}

impl WorkspacePolicyService {
    /// Creates a [`WorkspacePolicyService`] over the given connection pool.
    #[must_use]
    pub fn new(postgres: PgClient) -> Self {
        Self { postgres }
    }

    /// Creates an authored (template or inline) policy: a new editable row the
    /// caller names, with its first version and a creation event, in one
    /// transaction.
    ///
    /// # Errors
    ///
    /// - `BadRequest` if the engine would refuse to run the policy.
    /// - `InternalServerError` if the policy definition cannot be serialized.
    /// - A database error if the query fails.
    pub async fn create(
        &self,
        origin: event::EventOrigin<'_>,
        input: CreatePolicyInput,
    ) -> Result<PolicyWithVersion> {
        let mut conn = self.postgres.get_connection().await?;
        let definition = input.body.into_definition();
        check_runnable(&definition)?;
        let display_name = input
            .display_name
            .unwrap_or_else(|| definition.name.to_string());
        let description = input
            .description
            .or_else(|| definition.description.clone().map(Into::into));
        let body = encode(&definition, "policy definition")?;

        let new_policy = NewWorkspacePolicy {
            workspace_id: origin.workspace_id,
            account_id: origin.account_id,
            display_name,
            description,
            kind: PolicyKind::Authored,
            content_hash: None,
            metadata: None,
        };

        let created = conn
            .transaction(async |conn| {
                let created = conn.create_workspace_policy(new_policy, body, None).await?;
                conn.emit_event(
                    origin,
                    event::PolicyCreated {
                        policy_id: created.policy.id,
                    },
                )
                .await?;
                Ok::<_, Error>(created)
            })
            .await?;

        tracing::info!(target: TRACING_TARGET, policy_id = %created.policy.id, "Policy created");
        Ok(created)
    }

    /// Lists a workspace's policies, newest first. `kind` narrows to a single
    /// policy kind; `None` returns every kind.
    ///
    /// # Errors
    ///
    /// A database error if the query fails.
    pub async fn list(
        &self,
        workspace_id: Uuid,
        pagination: CursorPagination<TimeCursor>,
        kind: Option<PolicyKind>,
    ) -> Result<CursorPage<WithAccountRef<WorkspacePolicy>>> {
        let mut conn = self.postgres.get_connection().await?;
        Ok(conn
            .cursor_list_workspace_policies(workspace_id, pagination, kind)
            .await?)
    }

    /// Finds a policy by id with its creator and current version, or a `NotFound`.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the policy does not exist in the workspace or has no current
    ///   version.
    /// - A database error if the query fails.
    pub async fn find(
        &self,
        workspace_id: Uuid,
        policy_id: Uuid,
    ) -> Result<(WithAccountRef<WorkspacePolicy>, WorkspacePolicyVersion)> {
        let mut conn = self.postgres.get_connection().await?;
        let found = find_policy(&mut conn, workspace_id, policy_id).await?;
        let version = current_version(&mut conn, workspace_id, &found.item).await?;
        Ok((found, version))
    }

    /// Updates an authored policy, returning it with its current version and
    /// creator.
    ///
    /// A definition change mints a new version; a label-only change mutates the
    /// logical row in place. The write and its event commit together. A derived policy
    /// policy is immutable — content-addressed and reused by identity — so any edit
    /// to one is rejected; to change it, create a new policy.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the policy does not exist in the workspace or has no current
    ///   version.
    /// - `BadRequest` if the policy is a derived policy (immutable), or the
    ///   engine would refuse to run the new definition.
    /// - `InternalServerError` if the stored definition is malformed or the new
    ///   definition cannot be serialized.
    /// - A database error if the query fails.
    pub async fn update(
        &self,
        origin: event::EventOrigin<'_>,
        policy_id: Uuid,
        input: UpdatePolicyInput,
    ) -> Result<(WithAccountRef<WorkspacePolicy>, WorkspacePolicyVersion)> {
        let mut conn = self.postgres.get_connection().await?;
        let existing = find_policy(&mut conn, origin.workspace_id, policy_id)
            .await?
            .item;

        if existing.kind == PolicyKind::Derived {
            return Err(ErrorKind::BadRequest.with_message(
                "Derived policies are immutable; promote it or create a new policy instead",
            ));
        }

        let current = current_version(&mut conn, origin.workspace_id, &existing).await?;

        // A replaced body keeps the policy's server-owned template origin: the
        // caller authored new rules, but where the policy came from is provenance
        // the client cannot set or clear. Carry the current version's origin forward.
        let new_definition = match input.definition {
            Some(draft) => {
                let template = parse_policy_definition(current.id, current.definition)?.template;
                let definition = draft.into_definition(template);
                check_runnable(&definition)?;
                Some(encode(&definition, "policy definition")?)
            }
            None => None,
        };

        let account_id = origin.account_id;
        let workspace_id = origin.workspace_id;
        conn.transaction(async |conn| {
            if let Some(definition) = new_definition {
                conn.create_policy_version(workspace_id, policy_id, account_id, definition, None)
                    .await?;
            }
            // Only touch the logical row when there is a label field to change:
            // a definition-only edit mints a version but leaves the row's own
            // columns alone, so an empty changeset is never issued.
            if input.display_name.is_some() || input.description.is_some() {
                conn.update_workspace_policy(
                    policy_id,
                    model::UpdateWorkspacePolicy {
                        display_name: input.display_name,
                        description: input.description,
                        ..Default::default()
                    },
                )
                .await?;
            }
            conn.emit_event(origin, event::PolicyUpdated { policy_id })
                .await?;
            Ok::<(), Error>(())
        })
        .await?;

        tracing::info!(target: TRACING_TARGET, "Policy updated");
        self.find(workspace_id, policy_id).await
    }

    /// Promotes a derived policy to an authored one, returning it with its current
    /// version and creator.
    ///
    /// A derived (ad-hoc) policy is immutable and content-addressed. Promotion
    /// clears its content hash and flips its kind to authored, after which it edits
    /// and is selectable for detections like any authored policy. The policy keeps
    /// its id and current definition version.
    ///
    /// A derived policy's stored name is a neutral hash token, so promotion
    /// **requires** a caller-supplied `display_name` — the title a human will see.
    /// The server never synthesizes a name (that would bake unlocalizable prose into
    /// stored data, and the UI, in the user's language, is the right place to name
    /// it). The required title also replaces the hash name, so a later ad-hoc redact
    /// for the same labels can mint a fresh derived policy with that hash name without
    /// colliding on the display-name unique index. Promotion is rejected when nothing
    /// would change: an already-authored policy returns `BadRequest`. The write and
    /// its event commit together.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the policy does not exist in the workspace or has no current
    ///   version.
    /// - `BadRequest` if the policy is already authored.
    /// - A database error if the query fails.
    pub async fn promote(
        &self,
        origin: event::EventOrigin<'_>,
        policy_id: Uuid,
        display_name: String,
    ) -> Result<(WithAccountRef<WorkspacePolicy>, WorkspacePolicyVersion)> {
        let mut conn = self.postgres.get_connection().await?;
        let existing = find_policy(&mut conn, origin.workspace_id, policy_id)
            .await?
            .item;

        if existing.kind == PolicyKind::Authored {
            return Err(ErrorKind::BadRequest.with_message("Only a derived policy can be promoted"));
        }

        let workspace_id = origin.workspace_id;
        conn.transaction(async |conn| {
            // Flip to authored and clear the dedup hash together: the
            // `(kind = 'derived') = (content_hash IS NOT NULL)` check constraint
            // requires an authored row to carry no hash. The caller's title replaces
            // the neutral hash name, freeing it for a future derived policy.
            conn.update_workspace_policy(
                policy_id,
                model::UpdateWorkspacePolicy {
                    kind: Some(PolicyKind::Authored),
                    content_hash: Some(None),
                    display_name: Some(display_name),
                    ..Default::default()
                },
            )
            .await?;
            conn.emit_event(origin, event::PolicyUpdated { policy_id })
                .await?;
            Ok::<(), Error>(())
        })
        .await?;

        tracing::info!(target: TRACING_TARGET, policy_id = %policy_id, "Policy promoted");
        self.find(workspace_id, policy_id).await
    }

    /// Soft-deletes a policy from its workspace, recording the event atomically.
    ///
    /// # Errors
    ///
    /// - `NotFound` if the policy does not exist in the workspace.
    /// - A database error if the query fails.
    pub async fn delete(&self, origin: event::EventOrigin<'_>, policy_id: Uuid) -> Result<()> {
        let mut conn = self.postgres.get_connection().await?;
        // Confirm the policy exists in the workspace before deleting.
        find_policy(&mut conn, origin.workspace_id, policy_id).await?;

        conn.transaction(async |conn| {
            conn.delete_workspace_policy(policy_id).await?;
            conn.emit_event(origin, event::PolicyDeleted { policy_id })
                .await?;
            Ok::<(), Error>(())
        })
        .await?;

        tracing::info!(target: TRACING_TARGET, "Policy deleted");
        Ok(())
    }
}

/// Finds a policy within a workspace by id, with its creator, or a `NotFound`.
async fn find_policy(
    conn: &mut PgConn,
    workspace_id: Uuid,
    policy_id: Uuid,
) -> Result<WithAccountRef<WorkspacePolicy>> {
    conn.find_policy_in_workspace_with_creator(workspace_id, policy_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::Policy))
}

/// Loads a policy's current version (the one whose definition the engine
/// consumes). A live policy always has a current version.
async fn current_version(
    conn: &mut PgConn,
    workspace_id: Uuid,
    policy: &WorkspacePolicy,
) -> Result<WorkspacePolicyVersion> {
    let version_id = policy
        .current_version_id
        .ok_or_else(|| Error::not_found(Resource::PolicyVersion))?;
    conn.find_policy_version(workspace_id, version_id)
        .await?
        .ok_or_else(|| Error::not_found(Resource::PolicyVersion))
}

/// Checks that the engine would run `definition`, as a detection compiles it.
///
/// A policy the engine refuses, one scoping no labels or naming a label it does
/// not know, is refused here with the engine's reason, rather than stored to
/// fail every detection that runs it.
fn check_runnable(definition: &Policy) -> Result<()> {
    compile_catalog(std::slice::from_ref(definition), &[])
        .map(drop)
        .map_err(|err| ErrorKind::BadRequest.with_message(format!("The policy cannot run: {err}")))
}

/// The stored name for a derived policy, e.g. `1f0a3c8b9d2e4a5b6c7d8e9f`.
///
/// A derived policy is identified by its label set, not a human-authored title, so
/// its name is a neutral, locale-free token taken from the content hash (distinct
/// hashes give distinct names). This satisfies the non-empty, per-workspace-unique
/// `display_name` invariant without putting any translatable prose in the database:
/// a client renders a human, localized label for a derived policy from its `kind`
/// and the label set carried in the response, and a policy gets a real title only
/// when it is promoted (or edited after promotion).
///
/// The name's uniqueness is incidental — identical derived policies are already
/// collapsed by the content-hash dedup index before a name could collide — so the
/// hex prefix exists only to satisfy the shared name index; it is taken long enough
/// that distinct label sets never collide in practice.
fn derived_display_name(content_hash: &[u8]) -> String {
    hex_prefix(content_hash, 12)
}

/// Lowercase hex of the first `bytes` bytes of `content_hash`.
fn hex_prefix(content_hash: &[u8], bytes: usize) -> String {
    use std::fmt::Write;

    content_hash
        .iter()
        .take(bytes)
        .fold(String::with_capacity(bytes * 2), |mut acc, b| {
            let _ = write!(acc, "{b:02x}");
            acc
        })
}

/// Finds or creates the derived policy for a label set on `conn`, content-addressed
/// by the labels: an identical live derived policy is reused (`created` is false)
/// rather than duplicated, and a fresh one is created with a neutral hash-based
/// name plus a creation event, in one transaction (a savepoint when `conn` is
/// already in one, so a caller can commit it with its own writes).
///
/// # Errors
///
/// - `InternalServerError` if the policy definition cannot be serialized.
/// - A database error if the query fails.
pub(crate) async fn resolve_derived_policy(
    conn: &mut PgConn,
    origin: event::EventOrigin<'_>,
    input: DerivedPolicyInput,
) -> Result<DerivedPolicy> {
    let content_hash = input.content_hash();
    let display_name = derived_display_name(&content_hash);

    let definition = input.into_definition(&display_name);
    let definition_json = encode(&definition, "policy definition")?;

    let new_policy = NewWorkspacePolicy {
        workspace_id: origin.workspace_id,
        account_id: origin.account_id,
        display_name,
        description: None,
        kind: PolicyKind::Derived,
        content_hash: Some(content_hash.clone()),
        metadata: None,
    };

    let resolved = conn
        .transaction(async |conn| {
            let resolved = conn
                .find_or_create_derived_policy(new_policy, content_hash, definition_json, None)
                .await?;
            if resolved.created {
                conn.emit_event(
                    origin,
                    event::PolicyCreated {
                        policy_id: resolved.policy.policy.id,
                    },
                )
                .await?;
            }
            Ok::<_, Error>(resolved)
        })
        .await?;

    if resolved.created {
        tracing::info!(target: TRACING_TARGET, policy_id = %resolved.policy.policy.id, "Derived policy created");
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use elide_runtime::elide::entity::LabelRef;
    use elide_runtime::governance::policy::LabelScope;
    use elide_runtime::governance::redaction::Fallback;
    use nvisy_postgres::test_util::TestDatabase;

    use super::*;
    use crate::domain::input::{PolicyBodyInput, PolicyDraftInput};
    use crate::extract::SecurityContext;

    fn security() -> SecurityContext {
        SecurityContext::default()
    }

    fn authored_request(name: &str) -> CreatePolicyInput {
        CreatePolicyInput {
            display_name: None,
            description: None,
            body: PolicyBodyInput::Inline {
                definition: Box::new(PolicyDraftInput {
                    name: name.to_owned(),
                    description: None,
                    scopes: vec![LabelScope::new(
                        "contacts",
                        [LabelRef::new("email_address")],
                    )],
                    rules: Vec::new(),
                    fallback: Fallback::default(),
                }),
            },
        }
    }

    fn derived_request(labels: &[&str]) -> DerivedPolicyInput {
        DerivedPolicyInput {
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        }
    }

    /// Finds or creates the derived policy for `labels`, as a detection does.
    async fn derive(
        db: &TestDatabase,
        origin: event::EventOrigin<'_>,
        labels: &[&str],
    ) -> anyhow::Result<DerivedPolicy> {
        let mut conn = db.client.get_connection().await?;
        Ok(resolve_derived_policy(&mut conn, origin, derived_request(labels)).await?)
    }

    #[tokio::test]
    async fn creates_an_authored_policy() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let service = WorkspacePolicyService::new(db.client.clone());
        let origin = event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security(),
        };

        let resolved = service
            .create(origin, authored_request("audit-policy"))
            .await?;
        assert_eq!(resolved.policy.kind, PolicyKind::Authored);
        assert!(resolved.policy.content_hash.is_none());
        assert_eq!(resolved.version.version_number, 1);
        Ok(())
    }

    #[tokio::test]
    async fn derived_dedups_identical_content() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let security = security();
        let origin = || event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security,
        };

        let first = derive(&db, origin(), &["person_name"]).await?;
        assert!(first.created);
        assert_eq!(first.policy.policy.kind, PolicyKind::Derived);

        // The same labels reuse the row rather than minting a second one.
        let second = derive(&db, origin(), &["person_name"]).await?;
        assert!(!second.created);
        assert_eq!(second.policy.policy.id, first.policy.policy.id);
        assert_eq!(second.policy.version.id, first.policy.version.id);
        Ok(())
    }

    #[tokio::test]
    async fn editing_a_derived_policy_is_rejected() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let service = WorkspacePolicyService::new(db.client.clone());
        let security = security();
        let origin = || event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security,
        };

        let derived = derive(&db, origin(), &["person_name"]).await?;
        let policy_id = derived.policy.policy.id;

        // A label-only edit is rejected: a derived policy is immutable.
        let label_edit = UpdatePolicyInput {
            display_name: Some("Renamed".to_owned()),
            description: None,
            definition: None,
        };
        let err = service
            .update(origin(), policy_id, label_edit)
            .await
            .expect_err("a derived policy rejects a label edit");
        assert_eq!(err.kind(), ErrorKind::BadRequest);

        // A definition edit is rejected too.
        let definition_edit = UpdatePolicyInput {
            display_name: None,
            description: None,
            definition: Some(PolicyDraftInput {
                name: "Edited".to_owned(),
                description: None,
                scopes: vec![LabelScope::new(
                    "contacts",
                    [LabelRef::new("email_address")],
                )],
                rules: Vec::new(),
                fallback: Fallback::default(),
            }),
        };
        let err = service
            .update(origin(), policy_id, definition_edit)
            .await
            .expect_err("a derived policy rejects a definition edit");
        assert_eq!(err.kind(), ErrorKind::BadRequest);

        // The derived policy is unchanged.
        let (found, _) = service.find(seeded.workspace_id, policy_id).await?;
        assert_eq!(found.item.kind, PolicyKind::Derived);
        assert!(found.item.content_hash.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn editing_an_authored_policy_mints_a_version() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let service = WorkspacePolicyService::new(db.client.clone());
        let security = security();
        let origin = || event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security,
        };

        let created = service
            .create(origin(), authored_request("editable"))
            .await?;

        let request = UpdatePolicyInput {
            display_name: None,
            description: None,
            definition: Some(PolicyDraftInput {
                name: "Edited".to_owned(),
                description: None,
                scopes: vec![LabelScope::new(
                    "contacts",
                    [LabelRef::new("email_address")],
                )],
                rules: Vec::new(),
                fallback: Fallback::default(),
            }),
        };
        let (updated, version) = service.update(origin(), created.policy.id, request).await?;
        assert_eq!(updated.item.kind, PolicyKind::Authored);
        assert_eq!(version.version_number, 2);
        Ok(())
    }

    #[tokio::test]
    async fn promoting_a_derived_policy_makes_it_authored_and_editable() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let service = WorkspacePolicyService::new(db.client.clone());
        let security = security();
        let origin = || event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security,
        };

        let derived = derive(&db, origin(), &["person_name"]).await?;
        let policy_id = derived.policy.policy.id;
        assert_eq!(derived.policy.policy.kind, PolicyKind::Derived);
        assert!(derived.policy.policy.content_hash.is_some());

        // Promotion flips the kind to authored, clears the dedup hash, and applies
        // the required title, keeping the id and current version.
        let (promoted, version) = service
            .promote(origin(), policy_id, "Audit redaction".to_owned())
            .await?;
        assert_eq!(promoted.item.id, policy_id);
        assert_eq!(promoted.item.kind, PolicyKind::Authored);
        assert!(promoted.item.content_hash.is_none());
        assert_eq!(promoted.item.display_name, "Audit redaction");
        assert_eq!(version.version_number, 1);

        // Once authored, it edits like any authored policy.
        let edit = UpdatePolicyInput {
            display_name: Some("Promoted policy".to_owned()),
            description: None,
            definition: None,
        };
        let (edited, _) = service.update(origin(), policy_id, edit).await?;
        assert_eq!(edited.item.display_name, "Promoted policy");

        // Promoting an already-authored policy is rejected.
        let err = service
            .promote(origin(), policy_id, "Again".to_owned())
            .await
            .expect_err("an authored policy cannot be promoted");
        assert_eq!(err.kind(), ErrorKind::BadRequest);
        Ok(())
    }

    #[tokio::test]
    async fn promoting_frees_the_derived_name_for_the_same_labels() -> anyhow::Result<()> {
        let db = TestDatabase::start().await;
        let seeded = db.seed_account_and_workspace().await;
        let service = WorkspacePolicyService::new(db.client.clone());
        let security = security();
        let origin = || event::EventOrigin {
            workspace_id: seeded.workspace_id,
            account_id: seeded.account_id,
            security: &security,
        };

        // A derived policy for a label set carries a neutral hash name.
        let derived = derive(&db, origin(), &["person_name"]).await?;
        let first_id = derived.policy.policy.id;
        let hash_name = derived.policy.policy.display_name.clone();

        // Promotion requires a title, which replaces the hash name and frees the slot.
        let (promoted, _) = service
            .promote(origin(), first_id, "Audit redaction".to_owned())
            .await?;
        assert_eq!(promoted.item.kind, PolicyKind::Authored);
        assert_eq!(promoted.item.display_name, "Audit redaction");
        assert_ne!(promoted.item.display_name, hash_name);

        // Re-creating a derived policy for the same labels succeeds (mints a fresh
        // row reclaiming the vacated hash name), not a unique-index deadlock.
        let recreated = derive(&db, origin(), &["person_name"]).await?;
        assert!(recreated.created, "a fresh derived policy is minted");
        assert_ne!(recreated.policy.policy.id, first_id);
        assert_eq!(recreated.policy.policy.kind, PolicyKind::Derived);
        assert_eq!(recreated.policy.policy.display_name, hash_name);

        // That recreated policy promotes too, with its own distinct required title.
        let (second_promoted, _) = service
            .promote(
                origin(),
                recreated.policy.policy.id,
                "Court filing".to_owned(),
            )
            .await?;
        assert_eq!(second_promoted.item.kind, PolicyKind::Authored);
        assert_eq!(second_promoted.item.display_name, "Court filing");
        Ok(())
    }
}
