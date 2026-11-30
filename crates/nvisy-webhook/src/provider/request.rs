//! Webhook delivery request and payload types.

use std::collections::HashMap;
use std::time::Duration;

use jiff::Timestamp;
use nvisy_core::Secret;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::WebhookContext;

/// The event a test delivery carries.
const TEST_EVENT: &str = "webhook:test";

/// A webhook delivery request: the [`WebhookPayload`] to send, and where and how
/// to send it.
///
/// This is the input to the delivery client, assembled at delivery time from a
/// webhook's current configuration. It is never serialized onto NATS (the queued
/// job is a slim identifier), so the signing secret lives here in plaintext
/// without ever crossing — or resting in — the message stream.
#[derive(Debug, Clone)]
pub struct WebhookRequest {
    /// The webhook endpoint URL.
    pub url: Url,
    /// The payload sent as the JSON body, signed when a secret is set.
    pub payload: WebhookPayload,
    /// Custom headers to include in the request.
    pub headers: HashMap<String, String>,
    /// Optional request timeout (uses client default if not set).
    pub timeout: Option<Duration>,
    /// HMAC-SHA256 signing secret for request authentication.
    pub secret: Option<Secret<String>>,
}

impl WebhookRequest {
    /// Creates a request delivering `payload` to `url`, with no custom headers,
    /// the client's default timeout, and no signature.
    #[must_use]
    pub fn new(url: Url, payload: WebhookPayload) -> Self {
        Self {
            url,
            payload,
            headers: HashMap::new(),
            timeout: None,
            secret: None,
        }
    }

    /// Sets the request timeout.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Adds a custom header to the request.
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Sets multiple custom headers.
    #[must_use]
    pub fn with_headers(mut self, headers: HashMap<String, String>) -> Self {
        self.headers.extend(headers);
        self
    }

    /// Sets the signing secret for HMAC-SHA256 authentication.
    #[must_use]
    pub fn with_secret(mut self, secret: impl Into<String>) -> Self {
        self.secret = Some(Secret::new(secret.into()));
        self
    }
}

/// The webhook payload sent to an endpoint as the JSON body.
///
/// This payload is signed with HMAC-SHA256 when a webhook secret is configured,
/// so every field, the delivery id included, is covered by the signature.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookPayload {
    /// Identifies the delivery: the same on every attempt, so a receiver can
    /// drop a retried duplicate. Also sent as the `X-Webhook-Delivery-Id`
    /// header.
    pub delivery_id: Uuid,

    /// The event type that triggered this webhook delivery.
    pub event: String,

    /// Additional context about the event.
    pub context: WebhookContext,

    /// Timestamp when the payload was created.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub timestamp: Timestamp,
}

impl WebhookPayload {
    /// Creates the payload of delivery `delivery_id` for `event`, timestamped now.
    #[must_use]
    pub fn new(delivery_id: Uuid, event: impl Into<String>, context: WebhookContext) -> Self {
        Self {
            delivery_id,
            event: event.into(),
            context,
            timestamp: Timestamp::now(),
        }
    }

    /// Creates a test delivery's payload: the `webhook:test` event with `context`,
    /// as a delivery of its own.
    #[must_use]
    pub fn test(context: WebhookContext) -> Self {
        Self::new(Uuid::now_v7(), TEST_EVENT, context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_carries_its_payload() {
        let webhook_id = Uuid::now_v7();
        let workspace_id = Uuid::now_v7();
        let resource_id = Uuid::now_v7();
        let delivery_id = Uuid::now_v7();
        let url = Url::parse("https://example.com/webhook").unwrap();

        let context = WebhookContext::new(webhook_id, workspace_id, resource_id);
        let payload = WebhookPayload::new(delivery_id, "file:created", context);
        let request = WebhookRequest::new(url.clone(), payload);

        assert_eq!(request.url, url);
        assert_eq!(request.payload.delivery_id, delivery_id);
        assert_eq!(request.payload.event, "file:created");
        assert_eq!(request.payload.context.webhook_id, webhook_id);
        assert!(request.timeout.is_none());
    }

    #[test]
    fn a_test_payload_is_its_own_delivery() {
        let webhook_id = Uuid::now_v7();
        let workspace_id = Uuid::now_v7();

        let first = WebhookPayload::test(WebhookContext::test(webhook_id, workspace_id));
        let second = WebhookPayload::test(WebhookContext::test(webhook_id, workspace_id));

        assert_eq!(first.event, "webhook:test");
        assert_eq!(first.context.workspace_id, workspace_id);
        assert_ne!(first.delivery_id, second.delivery_id);
    }
}
