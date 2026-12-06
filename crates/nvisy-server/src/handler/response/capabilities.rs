//! Deployment capabilities response types.

use elide_runtime::RegisteredComponent;
use nvisy_core::net::EndpointPolicy;
use nvisy_file_service::provider::FileServiceProvider;
use nvisy_postgres::types::IdentityProvider;
use schemars::JsonSchema;
use serde::Serialize;

use crate::service::DocumentModality;

/// The engine's registered recognizers, grouped by kind.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecognizerCatalog {
    /// NER (named-entity recognition) recognizers.
    pub ner: Vec<RegisteredComponent>,
    /// LLM recognizers.
    pub llm: Vec<RegisteredComponent>,
}

/// What inference providers this deployment can connect to.
///
/// Inference providers carry their own credentials, so creating one is always
/// available. A local-only backend such as Ollama is different: it is reached at
/// a loopback URL, which only a self-hosted deployment's endpoint policy admits —
/// a cloud deployment rejects a loopback endpoint at connection time — so
/// `ollama` reports whether this deployment can use it at all.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InferenceCapabilities {
    /// Whether inference providers can be created. Currently always `true` — they
    /// carry their own credentials, so nothing gates them server-side.
    pub available: bool,
    /// Whether a local Ollama backend can be used, for both the `@assistant`
    /// reviewer and LLM-driven detection. `true` only on a self-hosted
    /// (`permissive`) deployment, whose endpoint policy admits a loopback URL;
    /// a cloud (`strict`) deployment reports `false`.
    pub ollama: bool,
}

impl InferenceCapabilities {
    /// Builds the inference availability report from the deployment's endpoint
    /// policy. Ollama lives at a loopback URL, which only a self-hosted
    /// (permissive) deployment's endpoint policy admits.
    pub(crate) fn from_policy(endpoint_policy: EndpointPolicy) -> Self {
        Self {
            available: true,
            ollama: matches!(endpoint_policy, EndpointPolicy::Permissive),
        }
    }
}

/// Which connector families and providers this deployment can create.
///
/// Lets a client render the connect UI without probing: a file-service provider
/// is only offered when the host has configured its OAuth app, whereas
/// object-store and inference connections carry their own credentials and are
/// always available.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorCapabilities {
    /// The OAuth file-service providers whose app the host configured, the
    /// only ones a client can connect: each is a `provider` the connect request
    /// takes.
    pub file_services: Vec<FileServiceProvider>,
    /// Whether object-store connections can be created. Currently always `true` —
    /// they carry their own credentials, so nothing gates them server-side — but
    /// clients should read the field rather than assume it.
    pub object_stores: bool,
    /// Which inference providers this deployment can connect to.
    pub inference: InferenceCapabilities,
}

/// One file format the engine can process.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SupportedFormat {
    /// The engine's format id (e.g. `elide.document.pdf`).
    pub id: String,
    /// The modality the format decodes to.
    pub modality: DocumentModality,
    /// The file extensions that resolve to this format, lowercased with no dot.
    pub extensions: Vec<String>,
    /// The MIME content types that resolve to this format.
    pub content_types: Vec<String>,
}

/// The file formats this deployment can process.
///
/// Uploads and imports of any other format are rejected, so a client builds its
/// file picker's accept list from this rather than a list of its own.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FormatCapabilities {
    /// The supported formats, in the engine's registration order.
    pub formats: Vec<SupportedFormat>,
}

/// The sign-in methods this deployment offers, and whether it accepts sign-ups.
///
/// Lets a client render the login screen without probing: one ordered list of
/// the identity providers a person can sign in with — `password`, plus exactly
/// the OIDC providers (`google`, `microsoft`, ...) whose apps are configured on
/// the server — and whether new accounts can be created. This is
/// pre-authentication reference data, so the endpoint is unauthenticated.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthCapabilities {
    /// The available sign-in methods, in the order a client should present them:
    /// `password` first, then each configured OIDC provider.
    pub methods: Vec<IdentityProvider>,
    /// Whether new accounts can be created, by password sign-up or by a first
    /// sign-in with an OIDC provider. When `false`, only existing accounts can
    /// sign in, so a client should hide its sign-up form.
    pub signup_enabled: bool,
    /// The public URL of the deployment's web console, such as
    /// `https://app.example.com`. Links someone else opens in a browser (a
    /// certificate's verification page, an invite, the desktop sign-in page)
    /// are built from it. Absent when the deployment does not set it; a client
    /// then needs the console's URL from elsewhere, and without one builds no
    /// such links. The API's own address is not the console's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub console_url: Option<String>,
}
