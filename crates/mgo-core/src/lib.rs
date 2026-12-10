pub mod approval;
pub mod audit;
pub mod backend;
pub mod domain;
pub mod peer;
pub mod session;
pub mod verifier;

pub use approval::{
    ApprovalToken, DEFAULT_APPROVAL_TTL_MS, HighRiskPolicy, MAX_APPROVAL_TTL_MS, PendingApproval,
    compute_approval_digest,
};
pub use audit::{AuditEntry, AuditGap, AuditJournal, AuditReport};
pub use backend::{ActionExecResult, BackendError, CompositeBackend, ControlBackend, StreamHandle};
pub use domain::{
    Action, ActionOutcome, ConnectionState, DeviceCapabilities, DeviceDescriptor, EffectEvidence,
    EffectVerdict, ErrorCode, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker,
    MgoNodeInfo, ObserveSnapshot, Platform, RgbaFrame, TargetKind, UiNode, VideoCodecKind,
    hex_decode, hex_encode, now_ms, sha256_hex, validate_app_id,
};
pub use peer::{
    PeerChallenge, PeerPublicView, PeerRecord, PeerRegistry, PeerTrustState, open_peer_envelope,
    seal_peer_envelope, sign_peer_request,
};
pub use session::{ControlOwner, SessionError, SessionManager, SessionView};
pub use verifier::{
    EffectVerifyConfig, decode_png_to_rgba, encode_rgba_to_png, verify_frame_effect,
};
