//! OAuth authorization flow for cloud file-service connections.
//!
//! A cloud file provider (Google Drive, ...) is connected over `OAuth2`, not with
//! static credentials, so it cannot be created through the ordinary
//! [`create_connection`] endpoint. Instead:
//!
//! 1. `POST .../connections/oauth/{provider}/start` — authorizes the caller,
//!    stashes the CSRF state and PKCE verifier (with the target workspace and the
//!    connection details) in a short-lived NATS KV entry, and returns the
//!    provider authorize URL to send the user to.
//! 2. `GET  .../connections/oauth/callback` — the provider redirects here with a
//!    `code` and the `state`. The stashed entry is consumed (single-use),
//!    the code is exchanged for tokens, and the connection is created in the
//!    stashed workspace.
//!
//! The PKCE verifier must stay server-side (putting it in the round-tripped
//! `state` would defeat PKCE), so the flow state is stored rather than encoded in
//! the redirect. It is ephemeral, single-use, and TTL-expired.
//!
//! [`create_connection`]: super::connections

use std::str::FromStr;
use std::time::Duration;

use aide::axum::ApiRouter;
use aide::axum::routing::post_with;
use aide::transform::TransformOperation;
use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use nvisy_file_service::FileService;
use nvisy_file_service::provider::{ConnectionSettings, FileServiceConfig, FileServiceProvider};
use nvisy_nats::NatsClient;
use nvisy_nats::kv::TokenKey;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::WorkspaceConnectionService;
use crate::extract::{Authorized, Json, Path, Query, SecurityContext, ValidateJson, markers};
use crate::handler::request::{OAuthCallbackQuery, OAuthStartPathParams, StartFileServiceOAuth};
use crate::handler::response::AuthorizeRedirect;
use crate::response::{ErrorKind, Result, connection_result_redirect};
use crate::service::{FileServiceRedirect, ServiceState, event};

/// The route an OAuth provider returns the browser to once a cloud file
/// service is connected, shared by every provider.
pub(crate) const CONNECTION_OAUTH_CALLBACK_PATH: &str = "/connections/oauth/callback";

/// Tracing target for connection OAuth operations.
const TRACING_TARGET: &str = "nvisy_server::handler::connection_oauth";

/// The stashed state of an in-flight OAuth authorization, held between `start`
/// and `callback` in the [`OAuthStateBucket`]. Keyed by the CSRF state token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OAuthFlowState {
    /// Workspace the connection will be created in.
    workspace_id: Uuid,
    /// The workspace's handle, carried so the post-auth redirect can name the
    /// workspace without a lookup in the callback.
    workspace_handle: String,
    /// Account that started the flow; the connection is attributed to it.
    account_id: Uuid,
    /// The provider being connected.
    provider: FileServiceProvider,
    /// Display name for the connection to create.
    display_name: String,
    /// Optional sync root (folder id or path) to scope the sync to.
    root: Option<String>,
    /// The PKCE verifier to present when exchanging the code.
    pkce_verifier: String,
}

nvisy_nats::kv_bucket! {
    /// In-flight OAuth authorization state (CSRF token and PKCE verifier), held
    /// between starting an authorization and its callback, keyed by the state
    /// token the provider echoes back. Short-lived: a user finishes the consent
    /// screen within minutes, and an abandoned flow's state should not linger.
    pub(crate) OAuthStateBucket: OAuthFlowState {
        name: "oauth_state",
        description: "In-flight OAuth authorization state",
        ttl: Duration::from_mins(10),
    }
}

/// Starts a cloud file-service OAuth authorization.
#[tracing::instrument(
    skip_all,
    fields(
        provider = ?path_params.provider,
    )
)]
async fn start_oauth(
    State(nats): State<NatsClient>,
    State(cloud): State<FileService>,
    authz: Authorized<markers::ManageConnections>,
    Path(path_params): Path<OAuthStartPathParams>,
    ValidateJson(request): ValidateJson<StartFileServiceOAuth>,
) -> Result<Json<AuthorizeRedirect>> {
    tracing::debug!(target: TRACING_TARGET, "Starting cloud file OAuth");

    let provider = path_params.provider;
    let authorization = cloud.oauth_client(provider)?.begin_authorization();

    let flow = OAuthFlowState {
        workspace_id: authz.workspace.id,
        workspace_handle: authz.workspace.handle.to_string(),
        account_id: authz.account_id,
        provider,
        display_name: request.display_name,
        root: request.root,
        pkce_verifier: authorization.pkce_verifier,
    };
    let store = nats.kv_store::<OAuthStateBucket>().await?;
    store
        .put(&authorization.csrf_state.parse::<TokenKey>()?, &flow)
        .await?;

    Ok(Json(AuthorizeRedirect {
        authorize_url: authorization.authorize_url,
    }))
}

fn start_oauth_docs(op: TransformOperation) -> TransformOperation {
    op.summary("Start cloud file OAuth")
        .description(
            "Begins the OAuth authorization for a cloud file-service connection and returns the \
             provider authorize URL to redirect the user to. On the user's consent, the provider \
             redirects to the callback, which creates the connection.",
        )
        .response::<200, Json<AuthorizeRedirect>>()
}

/// Completes a cloud file-service OAuth authorization: the provider redirects
/// here with the code and state.
#[tracing::instrument(skip_all)]
async fn oauth_callback(
    State(connections): State<WorkspaceConnectionService>,
    State(nats): State<NatsClient>,
    State(cloud): State<FileService>,
    State(redirect): State<FileServiceRedirect>,
    security: SecurityContext,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    tracing::debug!(target: TRACING_TARGET, "Completing cloud file OAuth");

    // The callback is a top-level browser navigation, so its outcome is conveyed
    // by a redirect back to the console rather than a response body. Once the
    // pending authorization is read, the redirect names its workspace, whether
    // the rest succeeds or not.
    let (outcome, workspace_handle) = match take_flow(&nats, &query.state).await {
        Ok(flow) => {
            let workspace_handle = flow.workspace_handle.clone();
            let outcome = complete_callback(&connections, &cloud, &security, flow, query).await;
            (outcome, Some(workspace_handle))
        }
        Err(err) => (Err(err), None),
    };
    let status = match outcome {
        Ok(connection_id) => {
            tracing::info!(
                target: TRACING_TARGET,
                %connection_id,
                "Cloud file connection created via OAuth",
            );
            "success"
        }
        Err(err) => {
            tracing::warn!(target: TRACING_TARGET, error = %err, "Cloud file OAuth failed");
            "error"
        }
    };
    connection_result_redirect(redirect.target(workspace_handle.as_deref()), status)
}

/// Consumes the pending authorization the callback's `state` names.
async fn take_flow(nats: &NatsClient, state: &str) -> Result<OAuthFlowState> {
    // Validate the state before touching the store so a malformed value maps to
    // a clean BadRequest rather than a KV error.
    let key = TokenKey::from_str(state)
        .map_err(|_| ErrorKind::BadRequest.with_message("Invalid authorization state"))?;

    // Consume the pending authorization atomically, so of two concurrent
    // replays only one gets the flow, and a denial still cleans up its state. A
    // missing entry means an unknown, expired, or already-used state.
    let store = nats.kv_store::<OAuthStateBucket>().await?;
    store
        .take(&key)
        .await?
        .ok_or_else(|| ErrorKind::BadRequest.with_message("Invalid or expired authorization"))
}

/// Finishes the authorization `flow`: exchanges the code and creates the
/// connection. Returns the new connection's id.
async fn complete_callback(
    connections: &WorkspaceConnectionService,
    cloud: &FileService,
    security: &SecurityContext,
    flow: OAuthFlowState,
    query: OAuthCallbackQuery,
) -> Result<Uuid> {
    // A denial (or any provider error) arrives with `error` and no `code`; the
    // state is consumed by now, so reject after cleanup.
    if let Some(error) = query.error {
        return Err(ErrorKind::BadRequest
            .with_message("Authorization was denied")
            .with_context(error));
    }
    let code = query
        .code
        .ok_or_else(|| ErrorKind::BadRequest.with_message("Authorization callback missing code"))?;

    let tokens = cloud
        .oauth_client(flow.provider)?
        .exchange_code(code, flow.pkce_verifier)
        .await?;

    let settings = ConnectionSettings {
        tokens,
        root: flow.root,
    };
    let origin = event::EventOrigin {
        workspace_id: flow.workspace_id,
        account_id: flow.account_id,
        security,
    };
    connections
        .create_authorized(
            origin,
            flow.display_name,
            FileServiceConfig::new(flow.provider, settings),
        )
        .await
}

/// Returns the authenticated cloud file OAuth routes: starting an
/// authorization is workspace-scoped and requires `ManageConnections`.
pub fn private_routes() -> ApiRouter<ServiceState> {
    ApiRouter::new()
        .api_route(
            "/workspaces/{workspaceId}/connections/oauth/{provider}/start",
            post_with(start_oauth, start_oauth_docs),
        )
        .with_path_items(|item| item.tag("Connections"))
}

/// Returns the public cloud file OAuth routes: the provider's browser redirect
/// lands on the callback with no `Authorization` header, so it must be
/// unauthenticated. Its security rests on the single-use, unguessable CSRF state
/// it consumes.
pub fn public_routes() -> ApiRouter<ServiceState> {
    // A plain axum `route` (not aide's `api_route`), so the callback is absent
    // from the OpenAPI spec entirely. It is a provider-driven browser redirect,
    // never a request an SDK/webapp client issues, so it has no place in the
    // generated client and no reason to appear in the API contract.
    ApiRouter::new().route(CONNECTION_OAUTH_CALLBACK_PATH, get(oauth_callback))
}
