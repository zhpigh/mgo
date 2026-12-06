use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::phase1::{
    capability::EvidenceReference,
    error::ContractError,
    identity::{
        BootId, DeviceId, MonotonicMillis, NodeId, SessionId, StreamId, SubscriptionId,
        SurfaceTokenId, TimestampMs, TransformGeneration, TreeId, UiGeneration, UiRevision,
    },
    version::SchemaVersion,
};

/// Read-only frame stream identity. It is independent from control leases and
/// from screenshot/state-read capabilities.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameSubscriptionKey {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub stream_id: StreamId,
    pub subscription_id: SubscriptionId,
}

impl FrameSubscriptionKey {
    pub fn validate(&self) -> Result<(), ContractError> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum BackpressurePolicy {
    /// Interactive preview: keep the newest complete frame and count drops.
    NewestFramePreferred,
    /// Continuity consumer: deliver only while bounded credits remain.
    CreditBased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FrameDropReason {
    SlowConsumer,
    CreditExhausted,
    QueueFull,
    StaleFrame,
    StreamClosed,
    SessionFenced,
    BackendGenerationChanged,
    PolicyLimitExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDrop {
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub count: u64,
    pub reason: FrameDropReason,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ScreenRotation {
    Degrees0,
    Degrees90,
    Degrees180,
    Degrees270,
}

/// Backend-supplied transform from presentation coordinates to device-domain
/// coordinates. Consumers must reject a stale transform generation rather than
/// guessing from host-window geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayTransform {
    pub generation: TransformGeneration,
    pub rotation: ScreenRotation,
    pub device_width: u32,
    pub device_height: u32,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameMetadata {
    pub sequence: u64,
    pub capture_clock_id: BootId,
    pub captured_at: MonotonicMillis,
    pub width: u32,
    pub height: u32,
    pub pixel_format: String,
    pub codec_format: String,
    pub orientation: ScreenRotation,
    pub display_transform: DisplayTransform,
    pub keyframe: bool,
    pub discontinuity: bool,
    pub byte_len: u64,
    pub evidence: EvidenceReference,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameSubscriptionRequest {
    pub key: FrameSubscriptionKey,
    pub policy: BackpressurePolicy,
    pub initial_credits: u32,
    pub max_queued_frames: u32,
    pub max_queued_bytes: u64,
    pub max_frame_age_ms: u64,
    pub surface_token_id: SurfaceTokenId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameCreditGrant {
    pub key: FrameSubscriptionKey,
    pub credit_generation: u64,
    pub credits: u32,
    pub expires_at: TimestampMs,
}

/// Bounded ownership token for one frame delivery. Pixel/codec bytes are owned
/// by the media pipeline and never appear in audit or control events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDeliveryToken {
    pub key: FrameSubscriptionKey,
    pub sequence: u64,
    /// Credit generation that authorized this delivery. A token from an older
    /// generation must never be revived by a later credit grant.
    pub credit_generation: u64,
    pub byte_len: u64,
    pub surface_token_id: SurfaceTokenId,
    pub expires_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum FrameStreamEvent {
    Subscribed {
        key: FrameSubscriptionKey,
        policy: BackpressurePolicy,
        initial_credits: u32,
    },
    FrameReady {
        token: FrameDeliveryToken,
        metadata: Box<FrameMetadata>,
    },
    CreditsGranted {
        key: FrameSubscriptionKey,
        credit_generation: u64,
        credits: u32,
    },
    FramesDropped {
        key: FrameSubscriptionKey,
        drops: Vec<FrameDrop>,
    },
    Closed {
        key: FrameSubscriptionKey,
        reason: FrameDropReason,
    },
}

pub fn validate_frame_subscription(
    request: &FrameSubscriptionRequest,
) -> Result<(), ContractError> {
    if request.initial_credits == 0
        || request.max_queued_frames == 0
        || request.max_queued_bytes == 0
        || request.max_frame_age_ms == 0
    {
        return Err(ContractError::InvalidFrameCredit);
    }
    Ok(())
}

pub fn validate_credit_grant(grant: &FrameCreditGrant) -> Result<(), ContractError> {
    if grant.credits == 0 {
        return Err(ContractError::InvalidFrameCredit);
    }
    Ok(())
}

pub fn validate_frame_metadata(metadata: &FrameMetadata) -> Result<(), ContractError> {
    if metadata.width == 0
        || metadata.height == 0
        || metadata.byte_len == 0
        || metadata.display_transform.device_width == 0
        || metadata.display_transform.device_height == 0
        || metadata.display_transform.viewport_width == 0
        || metadata.display_transform.viewport_height == 0
    {
        return Err(ContractError::InvalidRequest);
    }
    Ok(())
}

/// Validate frame-stream control events without possessing pixel data. Drop
/// ranges must be exact, ordered, and non-overlapping so loss accounting cannot
/// be silently reset or double-counted.
pub fn validate_frame_stream_event(event: &FrameStreamEvent) -> Result<(), ContractError> {
    match event {
        FrameStreamEvent::Subscribed {
            initial_credits, ..
        } => {
            if *initial_credits == 0 {
                return Err(ContractError::InvalidFrameCredit);
            }
        }
        FrameStreamEvent::FrameReady { token, metadata } => {
            validate_frame_metadata(metadata)?;
            if token.sequence != metadata.sequence || token.byte_len != metadata.byte_len {
                return Err(ContractError::InvalidRequest);
            }
        }
        FrameStreamEvent::CreditsGranted { credits, .. } => {
            if *credits == 0 {
                return Err(ContractError::InvalidFrameCredit);
            }
        }
        FrameStreamEvent::FramesDropped { drops, .. } => {
            if drops.is_empty() {
                return Err(ContractError::InvalidRequest);
            }
            let mut previous_last: Option<u64> = None;
            for drop in drops {
                if drop.count == 0
                    || drop.first_sequence.checked_add(drop.count - 1) != Some(drop.last_sequence)
                    || previous_last.is_some_and(|last| drop.first_sequence <= last)
                {
                    return Err(ContractError::InvalidRequest);
                }
                previous_last = Some(drop.last_sequence);
            }
        }
        FrameStreamEvent::Closed { .. } => {}
    }
    Ok(())
}

/// Device-domain bounds. No host-window coordinate is accepted implicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Redacted UI-node summary. Raw node text, labels and content descriptions are
/// intentionally absent from the shared contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNodeSummary {
    pub node_id: NodeId,
    pub parent_id: Option<NodeId>,
    pub bounds: Option<DeviceBounds>,
    pub role: String,
    pub enabled: bool,
    pub visible: bool,
    pub focused: bool,
    pub text_redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTreeSnapshot {
    pub schema_version: SchemaVersion,
    pub tree_id: TreeId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub ui_generation: UiGeneration,
    pub revision: UiRevision,
    pub captured_at: TimestampMs,
    pub transform_generation: TransformGeneration,
    pub nodes: Vec<UiNodeSummary>,
}

/// Opaque semantic reference scoped to exactly the architecture tuple plus
/// expiry. It is neither a screen coordinate nor stable across snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNodeReference {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub tree_id: TreeId,
    pub revision: UiRevision,
    pub node_id: NodeId,
    pub expires_at: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TreeInvalidationReason {
    Navigation,
    Input,
    Rotation,
    AppSwitch,
    SessionGeneration,
    BackendGeneration,
    SnapshotExpired,
    ExplicitRefresh,
    DeviceRemoved,
    Fenced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeInvalidated {
    pub tree_id: TreeId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub invalidated_revision: UiRevision,
    pub reason: TreeInvalidationReason,
    pub invalidated_at: TimestampMs,
    pub replacement_revision: Option<UiRevision>,
}

pub fn validate_tree_invalidation(event: &TreeInvalidated) -> Result<(), ContractError> {
    if event
        .replacement_revision
        .is_some_and(|replacement| replacement <= event.invalidated_revision)
    {
        Err(ContractError::StaleReference)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTreeCachePolicy {
    pub maximum_ttl_ms: u64,
    pub maximum_snapshots: u32,
    pub persist_node_text: bool,
}

impl Default for UiTreeCachePolicy {
    fn default() -> Self {
        Self {
            maximum_ttl_ms: 30_000,
            maximum_snapshots: 4,
            persist_node_text: false,
        }
    }
}

pub fn validate_ui_tree_cache_policy(policy: &UiTreeCachePolicy) -> Result<(), ContractError> {
    if policy.maximum_ttl_ms == 0 || policy.maximum_snapshots == 0 || policy.persist_node_text {
        Err(ContractError::InvalidRequest)
    } else {
        Ok(())
    }
}

pub fn validate_ui_tree(snapshot: &UiTreeSnapshot) -> Result<(), ContractError> {
    crate::phase1::bounds::collection(
        snapshot.nodes.len(),
        crate::phase1::bounds::MAX_OBSERVATION_NODES,
    )?;
    if snapshot.schema_version != SchemaVersion::UI_TREE_V1 {
        return Err(ContractError::InvalidRequest);
    }
    let mut seen = BTreeSet::new();
    for node in &snapshot.nodes {
        if !seen.insert(node.node_id.clone()) || !node.text_redacted {
            return Err(ContractError::InvalidRequest);
        }
        if node.parent_id.as_ref() == Some(&node.node_id) {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(bounds) = node.bounds
            && (bounds.width == 0 || bounds.height == 0)
        {
            return Err(ContractError::InvalidRequest);
        }
    }
    if snapshot.nodes.iter().any(|node| {
        node.parent_id
            .as_ref()
            .is_some_and(|parent| !seen.contains(parent))
    }) {
        return Err(ContractError::InvalidRequest);
    }
    Ok(())
}

/// Validate a semantic reference against the exact immutable snapshot and current
/// monotonic/wall-clock policy. Any generation/scope mismatch is stale.
pub fn validate_ui_reference(
    reference: &UiNodeReference,
    snapshot: &UiTreeSnapshot,
    now: TimestampMs,
) -> Result<(), ContractError> {
    validate_ui_reference_with_expected(reference, reference.revision, snapshot, now)
}

/// Validate a semantic action's explicit expected revision as well as the
/// reference's exact snapshot scope. A correct reference with a stale expected
/// revision is still rejected.
pub fn validate_ui_reference_with_expected(
    reference: &UiNodeReference,
    expected_revision: UiRevision,
    snapshot: &UiTreeSnapshot,
    now: TimestampMs,
) -> Result<(), ContractError> {
    validate_ui_tree(snapshot)?;
    if expected_revision != snapshot.revision
        || reference.device_id != snapshot.device_id
        || reference.session_id != snapshot.session_id
        || reference.tree_id != snapshot.tree_id
        || reference.revision != snapshot.revision
        || now >= reference.expires_at
        || now < snapshot.captured_at
        || !snapshot
            .nodes
            .iter()
            .any(|node| node.node_id == reference.node_id)
    {
        return Err(ContractError::StaleReference);
    }
    Ok(())
}
