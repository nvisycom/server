//! Detection job and detection-status event types, and the NATS enqueue and
//! status-broadcast primitives shared by the request-side [`DetectionQueue`] and
//! the background [`DetectionWorker`] and [`DetectionOutboxDrainer`].
//!
//! [`DetectionQueue`]: crate::service::DetectionQueue
//! [`DetectionWorker`]: super::DetectionWorker
//! [`DetectionOutboxDrainer`]: super::DetectionOutboxDrainer

use std::fmt::Display;

use elide_runtime::elide::content::HiddenContentPolicy;
use elide_runtime::provider::DocumentContext;
use nvisy_nats::stream::{BroadcastStream, BroadcastTopic};
use nvisy_postgres::types::{DetectionId, DetectionStatus};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::response::Result;
use crate::service::Infra;

/// The detection `JetStream` work-queue, carrying [`DetectionJob`] payloads.
pub type DetectionStream = nvisy_nats::stream::DetectionStream<DetectionJob>;

/// A queued request to run a detection.
///
/// Published to the `DetectionStream` work-queue by the create-detection handler
/// and consumed by the [`DetectionWorker`]. The worker re-loads the detection and
/// its input file; the caller-supplied per-request scope, hidden-content policy,
/// and the policy ids it runs against — none persisted on the detection — travel
/// on the job.
///
/// [`DetectionWorker`]: super::DetectionWorker
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectionJob {
    /// Workspace owning the detection.
    pub workspace_id: Uuid,
    /// The detection to analyze.
    pub detection_id: Uuid,
    /// Caller-supplied per-request scope override, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<DocumentContext>,
    /// What becomes of the document's hidden content.
    #[serde(default)]
    pub hidden_content: HiddenContentPolicy,
    /// The policy ids the detection runs against.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_ids: Vec<Uuid>,
}

/// A detection's status change, broadcast on the detection's status topic.
///
/// Fan-out to any watching SSE connections; the detection row in Postgres remains
/// the source of truth, so a missed broadcast is recoverable by re-reading it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DetectionStatusEvent {
    /// The detection whose status changed, in the same prefixed form as the
    /// paths.
    pub detection_id: DetectionId,
    /// The detection's new status.
    pub status: DetectionStatus,
}

/// The core-NATS topic a detection's status changes are broadcast on.
pub enum DetectionStatusTopic {}

impl BroadcastTopic for DetectionStatusTopic {
    type Event = DetectionStatusEvent;

    fn subject(detection_id: &dyn Display) -> String {
        format!("detections.{detection_id}.status")
    }
}

/// Publishes a detection job onto the `DetectionStream` work-queue for the worker
/// to pick up.
///
/// # Errors
///
/// A NATS error if publishing the job to the work-queue fails.
pub async fn enqueue(infra: &Infra, job: DetectionJob) -> Result<()> {
    let publisher = infra.nats.event_publisher::<DetectionStream>();
    publisher.publish(&job).await?;
    Ok(())
}

/// Broadcasts a detection's status change (best-effort; the detection row is
/// authoritative, so a dropped broadcast is recoverable).
pub async fn broadcast_status(infra: &Infra, detection_id: Uuid, status: DetectionStatus) {
    let event = DetectionStatusEvent {
        detection_id: DetectionId::from_uuid(detection_id),
        status,
    };
    infra
        .nats
        .broadcast::<DetectionStatusTopic>(detection_id, &event)
        .await;
}

/// Subscribes to a detection's status broadcasts, yielding each
/// [`DetectionStatusEvent`]. Used by the SSE endpoint to forward status changes to
/// a watching client.
///
/// # Errors
///
/// A NATS error if the broadcast subscription cannot be established.
pub async fn subscribe_status(
    infra: &Infra,
    detection_id: Uuid,
) -> Result<BroadcastStream<DetectionStatusEvent>> {
    Ok(infra
        .nats
        .subscribe_topic::<DetectionStatusTopic>(detection_id)
        .await?)
}
