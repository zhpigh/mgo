pub mod approval;
pub mod audit;
pub mod backend;
pub mod domain;
pub mod metrics;
pub mod peer;
pub mod readiness;
pub mod session;
pub mod verifier;

pub use approval::{
    ApprovalRequiredInfo, ApprovalToken, DEFAULT_APPROVAL_TTL_MS, HighRiskPolicy,
    MAX_APPROVAL_TTL_MS, PendingApproval, compute_approval_digest,
};
pub use audit::{
    AuditEntry, AuditGap, AuditJournal, AuditReport, AuditRotationConfig, DEFAULT_AUDIT_MAX_BYTES,
    DEFAULT_AUDIT_MAX_ROTATIONS, ENV_AUDIT_MAX_BYTES, ENV_AUDIT_MAX_ROTATIONS, MAX_AUDIT_MAX_BYTES,
    MAX_AUDIT_MAX_ROTATIONS, MIN_AUDIT_MAX_BYTES, MIN_AUDIT_MAX_ROTATIONS, rotated_audit_path,
};
pub use backend::{ActionExecResult, BackendError, CompositeBackend, ControlBackend, StreamHandle};
pub use domain::{
    Action, ActionOutcome, ConnectionState, DeviceCapabilities, DeviceDescriptor, EffectEvidence,
    EffectVerdict, ErrorCode, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker,
    MgoNodeInfo, ObserveSnapshot, Platform, RgbaFrame, TargetKind, UiNode, VideoCodecKind,
    hex_decode, hex_encode, now_ms, sha256_hex, validate_app_id,
};
pub use metrics::{
    AuditMetrics, DaemonMetrics, SESSION_LATENCY_WINDOW, SessionMetrics, SessionTelemetry,
    SessionTelemetrySnapshot,
};
pub use peer::{
    BEACON_MAX_CLOCK_SKEW_MS, DEFAULT_DISCOVERY_STALE_TTL_MS, DiscoveredPeer,
    LAN_DISCOVERY_MULTICAST_ADDR, LAN_DISCOVERY_PORT, NodeBeacon, PAIRING_TTL_MS,
    PEER_PROTOCOL_VERSION, PairConfirmOptions, PeerAccessScope, PeerChallenge, PeerPublicView,
    PeerRecord, PeerRegistry, PeerTrustState, derive_x25519_shared_key, generate_x25519_keypair,
    open_peer_envelope, random_bytes_32, seal_peer_envelope, sign_peer_request,
};
pub use readiness::{
    ACCOUNT_SLOT_EXPIRING_SOON_WINDOW_MS, AccountBindingRequest, AccountSlotStatus,
    AccountSlotsResponse, AiRemediation, AndroidHostProbeInput, AndroidOemProfile,
    AndroidReadinessInput, DEFAULT_MOBILE_SYNC_TTL_MS, DYNAMIC_READINESS_SCHEMA_VERSION,
    DesktopHostProbeInput, DeviceAccountSlot, DeviceReadinessReport, DeviceReadinessSummary,
    DynamicReadinessStep, FleetReadinessReport, HarmonyHostProbeInput, HarmonyOsReadinessInput,
    IosHostProbeInput, IosReadinessInput, IosSupervisorDiagnosis, MAX_MOBILE_SYNC_CHECKS,
    MAX_MOBILE_SYNC_PAYLOAD_BYTES, MacosDesktopReadinessInput, MobileCheckItem,
    MobileReadinessReport, MobileSyncResponse, NextActionableStep, OverallReadinessStatus,
    READINESS_SCHEMA_VERSION, ReadinessLight, ReadinessStage, ReadinessStep, StepActionHint,
    StepActor, StepStatus, classify_ios_supervisor_diagnostic, evaluate_android_dynamic_readiness,
    evaluate_android_readiness, evaluate_desktop_dynamic_readiness,
    evaluate_harmonyos_dynamic_readiness, evaluate_harmonyos_readiness,
    evaluate_ios_dynamic_readiness, evaluate_ios_dynamic_readiness_at, evaluate_ios_readiness,
    evaluate_macos_desktop_readiness, ios_account_isolation_key, parse_ios_major_version,
    validate_account_label, validate_readiness_device_id, validate_team_id,
};
pub use session::{ControlOwner, SessionError, SessionManager, SessionView, WS_HUMAN_INPUT_REASON};
pub use verifier::{
    EffectVerifyConfig, decode_png_to_rgba, encode_rgba_to_png, verify_frame_effect,
};
