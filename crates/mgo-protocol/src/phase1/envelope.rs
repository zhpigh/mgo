use mgo_core::phase1::{
    action::{ActionEnvelope, CancelRequest, CancelResult},
    audit::{AuditHealth, AuditRecord},
    capability::CapabilityChange,
    human::{
        EmergencyFenceDecision, EmergencyFenceRequest, HumanActionGrant, HumanTakeoverDecision,
        HumanTakeoverRequest,
    },
    identity::{
        ClaimEpoch, ClaimId, CorrelationId, DeviceId, EventSequence, FenceEpoch, GrantId,
        IdempotencyKey, RequestId, SessionId, TimestampMs,
    },
    observation::{
        FrameCreditGrant, FrameStreamEvent, FrameSubscriptionKey, FrameSubscriptionRequest,
        TreeInvalidated, UiTreeCachePolicy, UiTreeSnapshot,
    },
    result::OperationResult,
    session::{DeviceSession, Lease, LeaseKey},
    target::{
        TargetActionEnvelope, TargetCancelRequest, TargetFenceRequest, TargetObservation,
        TargetOperationResult, TargetSession,
    },
    version::{CompatibilityWindow, ProtocolVersion, SchemaVersion},
};
use serde::{Deserialize, Serialize};

/// Versioned request envelope. The negotiated version must match exactly; no
/// silent major or minor fallback is permitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolEnvelope<T> {
    pub version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
    pub payload: T,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NegotiationRequest {
    pub client_version: ProtocolVersion,
    pub client_window: CompatibilityWindow,
}

/// Capability-filtered target discovery. A caller receives only descriptors it is
/// authorized to observe; raw platform identifiers are never part of this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryRequest {
    pub actor: mgo_core::phase1::human::ActorIdentity,
    pub include_unavailable: bool,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetDescriptor {
    pub authority_scope: mgo_core::phase1::AuthorityScope,
    pub display_name: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryReply {
    pub observed_at: TimestampMs,
    pub targets: Vec<TargetDescriptor>,
}

/// Read-only, privacy-preserving audit projection. It never contains raw action
/// input, credentials, peer proofs, frame bytes, clipboard, or UI-node text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryRequest {
    pub actor: mgo_core::phase1::human::ActorIdentity,
    pub operation_id: Option<mgo_core::phase1::identity::OperationId>,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryRecord {
    pub record: AuditRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryReply {
    pub records: Vec<AuditSummaryRecord>,
    pub health: AuditHealth,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcquireLeaseRequest {
    pub device_id: DeviceId,
    pub actor: mgo_core::phase1::human::ActorIdentity,
    pub requested_ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewLeaseRequest {
    pub lease: LeaseKey,
    pub requested_ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseLeaseRequest {
    pub lease: LeaseKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseHumanGrantRequest {
    pub grant_id: GrantId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotUiTreeRequest {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub cache_policy: UiTreeCachePolicy,
}

/// Closed client request taxonomy. Claim authority internals and raw platform
/// diagnostics are intentionally not wire operations.
// Public by-value wire requests retain complete typed payloads.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ClientRequest {
    Negotiate {
        request: NegotiationRequest,
    },
    DiscoverTargets {
        request: DiscoveryRequest,
    },
    GetAuditSummary {
        request: AuditSummaryRequest,
    },
    GetSession {
        device_id: DeviceId,
    },
    AcquireLease {
        request: AcquireLeaseRequest,
    },
    RenewLease {
        request: RenewLeaseRequest,
    },
    ReleaseLease {
        request: ReleaseLeaseRequest,
    },
    SubmitAction {
        action: ActionEnvelope,
    },
    SubmitHumanAction {
        grant_id: GrantId,
        action: ActionEnvelope,
    },
    Cancel {
        request: CancelRequest,
    },
    HumanTakeover {
        request: HumanTakeoverRequest,
    },
    EmergencyFence {
        request: EmergencyFenceRequest,
    },
    ReleaseHumanGrant {
        request: ReleaseHumanGrantRequest,
    },
    SubscribeFrames {
        request: FrameSubscriptionRequest,
    },
    GrantFrameCredits {
        grant: FrameCreditGrant,
    },
    CloseFrameSubscription {
        key: FrameSubscriptionKey,
    },
    SnapshotUiTree {
        request: SnapshotUiTreeRequest,
    },
    GetTargetSession {
        session: TargetSession,
    },
    SubmitTargetAction {
        action: TargetActionEnvelope,
    },
    ObserveTarget {
        observation: TargetObservation,
    },
    CancelTarget {
        request: TargetCancelRequest,
    },
    FenceTarget {
        request: TargetFenceRequest,
    },
    PeerBridge {
        request: mgo_core::peer_ports::PeerBridgeRequest,
    },
}

impl ClientRequest {
    pub fn schema_version(&self) -> SchemaVersion {
        match self {
            Self::Negotiate { .. }
            | Self::DiscoverTargets { .. }
            | Self::GetAuditSummary { .. }
            | Self::GetSession { .. }
            | Self::AcquireLease { .. }
            | Self::RenewLease { .. }
            | Self::ReleaseLease { .. }
            | Self::HumanTakeover { .. }
            | Self::EmergencyFence { .. }
            | Self::ReleaseHumanGrant { .. } => SchemaVersion::PROTOCOL_V1,
            Self::SubmitAction { .. } | Self::SubmitHumanAction { .. } | Self::Cancel { .. } => {
                SchemaVersion::ACTION_V1
            }
            Self::SubscribeFrames { .. }
            | Self::GrantFrameCredits { .. }
            | Self::CloseFrameSubscription { .. } => SchemaVersion::FRAME_V1,
            Self::SnapshotUiTree { .. } => SchemaVersion::UI_TREE_V1,
            Self::GetTargetSession { .. }
            | Self::SubmitTargetAction { .. }
            | Self::ObserveTarget { .. }
            | Self::CancelTarget { .. }
            | Self::FenceTarget { .. }
            | Self::PeerBridge { .. } => SchemaVersion::PROTOCOL_V1,
        }
    }
}

// Public by-value wire replies retain complete typed payloads.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "data",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ResponseData {
    Negotiated {
        version: ProtocolVersion,
        server_window: CompatibilityWindow,
    },
    Targets {
        discovery: DiscoveryReply,
    },
    AuditSummary {
        summary: AuditSummaryReply,
    },
    Session {
        session: DeviceSession,
    },
    Lease {
        lease: Lease,
    },
    Unit,
    Operation {
        result: OperationResult,
    },
    ActionAccepted {
        operation_id: mgo_core::phase1::identity::OperationId,
        idempotency_key: Option<IdempotencyKey>,
    },
    Cancel {
        result: CancelResult,
    },
    HumanTakeover {
        decision: HumanTakeoverDecision,
    },
    EmergencyFence {
        decision: EmergencyFenceDecision,
    },
    HumanGrantReleased {
        grant: HumanActionGrant,
    },
    FrameSubscribed {
        key: FrameSubscriptionKey,
        policy: mgo_core::phase1::observation::BackpressurePolicy,
        initial_credits: u32,
    },
    CreditsGranted {
        grant: FrameCreditGrant,
    },
    SubscriptionClosed {
        key: FrameSubscriptionKey,
    },
    UiTree {
        snapshot: UiTreeSnapshot,
    },
    TargetSession {
        session: TargetSession,
    },
    TargetOperation {
        result: TargetOperationResult,
    },
    TargetObservation {
        observation: TargetObservation,
    },
    TargetCancellation {
        cancellation: mgo_core::phase1::TargetCancellation,
    },
    PeerBridge {
        reply: mgo_core::peer_ports::PeerBridgeReply,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "response payloads are returned by value as the public wire contract; boxing would add indirection without changing serialized bytes"
)]
pub enum ResponseBody {
    Ok {
        data: ResponseData,
    },
    Err {
        error: mgo_core::phase1::error::ProtocolError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerResponse {
    pub version: ProtocolVersion,
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
    pub body: ResponseBody,
}

/// Closed server-event taxonomy. Events are hints/notifications; authoritative
/// state is re-read through the versioned request contract after reconnect.
// Public by-value wire events retain complete typed payloads.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "event",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ServerEvent {
    Discovery {
        event: mgo_core::phase1::identity::DiscoveryEvent,
    },
    SessionChanged {
        session: DeviceSession,
    },
    CapabilityChanged {
        change: CapabilityChange,
    },
    LeaseChanged {
        lease: Lease,
    },
    FenceChanged {
        device_id: DeviceId,
        session_id: SessionId,
        previous_fence_epoch: FenceEpoch,
        fence_epoch: FenceEpoch,
        trigger: mgo_core::phase1::audit::FenceTrigger,
    },
    OperationResult {
        result: OperationResult,
    },
    TargetSessionChanged {
        session: TargetSession,
    },
    TargetOperationResult {
        result: TargetOperationResult,
    },
    TargetObservation {
        observation: TargetObservation,
    },
    TargetCancellation {
        cancellation: mgo_core::phase1::TargetCancellation,
    },
    TargetFenced {
        request: TargetFenceRequest,
    },
    Audit {
        record: AuditRecord,
    },
    Frame {
        event: FrameStreamEvent,
    },
    TreeInvalidated {
        event: TreeInvalidated,
    },
    Health {
        health: AuditHealth,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventEnvelope {
    pub version: ProtocolVersion,
    pub event_id: mgo_core::phase1::identity::AuditEventId,
    pub sequence: EventSequence,
    pub occurred_at: TimestampMs,
    pub event: ServerEvent,
}
