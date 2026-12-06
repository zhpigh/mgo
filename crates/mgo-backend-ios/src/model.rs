use std::fmt;

use mgo_core::Action;
use serde::{Deserialize, Serialize};

use crate::error::IosError;

pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_UI_NODES: usize = 4096;
pub const MAX_UI_TREE_BYTES: usize = 1024 * 1024;
pub const MAX_TIMEOUT_MS: u64 = 30_000;
pub const MAX_INPUT_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_KEY_BYTES: usize = 64;
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Result<Self, IosError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > MAX_CLIPBOARD_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(IosError::InvalidRequest);
        }
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}

impl Serialize for SecretString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IosCapability {
    Discovery,
    TrustedLocalPairing,
    ScreenObservation,
    UiTree,
    TouchInput,
    KeyInput,
    TextInput,
    ClipboardRead,
    ClipboardWrite,
    HumanTakeover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Implemented,
    Blocked,
    NotRealDeviceVerified,
}

/// Evidence provenance is independent of whether a capability is implemented.
/// A passing mock test can never promote a record to `RealDeviceVerified`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    MockOnly,
    NotRealDeviceVerified,
    RealDeviceVerified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRecord {
    pub capability: IosCapability,
    pub state: CapabilityState,
    #[serde(default = "default_verification")]
    pub verification: VerificationState,
    pub evidence: String,
    pub reason: String,
}

fn default_verification() -> VerificationState {
    VerificationState::NotRealDeviceVerified
}

impl CapabilityRecord {
    pub(crate) fn mock(capability: IosCapability) -> Self {
        Self {
            capability,
            state: CapabilityState::Implemented,
            verification: VerificationState::MockOnly,
            evidence: "L1 deterministic mock only".into(),
            reason: "Mock contract implementation; not real-device or real-transport evidence."
                .into(),
        }
    }

    pub(crate) fn platform_blocked(capability: IosCapability, reason: &str) -> Self {
        Self {
            capability,
            state: CapabilityState::Blocked,
            verification: VerificationState::NotRealDeviceVerified,
            evidence: "Apple public-API boundary review; no device evidence".into(),
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    Mock,
    PublicPlatformBoundary,
    /// usbmux plus the lockdown handshake and a WDA HTTP session.
    Usbmux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustState {
    Unknown,
    PairingRequired,
    Trusted,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosDeviceDescriptor {
    pub device_id: String,
    pub display_name: String,
    pub transport: TransportKind,
    pub online: bool,
    pub trust: TrustState,
    pub protocol_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosVersionWindow {
    pub major: u16,
    pub min_minor: u16,
    pub max_minor: u16,
}

impl Default for IosVersionWindow {
    fn default() -> Self {
        Self {
            major: 1,
            min_minor: 0,
            max_minor: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingRequest {
    pub device_id: String,
    pub pairing_code: SecretString,
    #[serde(default)]
    pub version: IosVersionWindow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingChallenge {
    pub pairing_id: String,
    pub expires_at_ms: u64,
    pub negotiated_version: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosSession {
    pub device_id: String,
    pub session_id: u64,
    pub generation: u64,
    pub protocol_version: String,
    pub connected: bool,
    pub screen_permission: PermissionState,
    pub accessibility_permission: PermissionState,
    pub input_permission: PermissionState,
    pub clipboard_permission: PermissionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    ScreenRecording,
    Accessibility,
    DeviceInput,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Grant,
    Deny,
    Revoke,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    NotRequested,
    Granted,
    Denied,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseBinding {
    pub device_id: String,
    pub session_id: u64,
    pub lease_id: u64,
    pub fence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RequestContext {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub correlation_id: String,
    #[serde(default)]
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationKind {
    Frame,
    UiTree,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub encoding: String,
    pub captured_at_ms: u64,
    pub bytes: Vec<u8>,
}

impl fmt::Debug for IosFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IosFrame")
            .field("sequence", &self.sequence)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("encoding", &self.encoding)
            .field("captured_at_ms", &self.captured_at_ms)
            .field(
                "bytes",
                &format_args!("[REDACTED; {} bytes]", self.bytes.len()),
            )
            .finish()
    }
}

impl IosFrame {
    pub fn validate(&self) -> Result<(), IosError> {
        if self.width == 0
            || self.height == 0
            || self.bytes.is_empty()
            || self.bytes.len() > MAX_FRAME_BYTES
            || self.encoding.is_empty()
            || self.encoding.len() > 32
        {
            return Err(IosError::InvalidData);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNode {
    pub node_id: String,
    pub role: String,
    pub bounds: [u32; 4],
    pub text: Option<String>,
    pub actionable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IosUiTree {
    pub revision: u64,
    pub captured_at_ms: u64,
    pub nodes: Vec<UiNode>,
}

impl IosUiTree {
    pub fn validate(&self) -> Result<(), IosError> {
        if self.nodes.len() > MAX_UI_NODES
            || serde_json::to_vec(self)
                .map_err(|_| IosError::InvalidData)?
                .len()
                > MAX_UI_TREE_BYTES
        {
            return Err(IosError::InvalidData);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanCredential {
    pub credential_id: String,
    pub proof: SecretString,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanActionGrant {
    pub grant_id: String,
    pub device_id: String,
    pub session_id: u64,
    pub fence: u64,
    pub credential_id: String,
    pub expires_at_ms: u64,
    pub allowed_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAuthority {
    AiLease(LeaseBinding),
    HumanGrant {
        device_id: String,
        session_id: u64,
        grant_id: String,
        fence: u64,
    },
}

#[derive(Clone)]
pub struct DeviceInputRequest {
    pub authority: InputAuthority,
    pub action: Action,
    pub timeout_ms: u64,
    pub request_id: String,
    pub correlation_id: String,
}

impl fmt::Debug for DeviceInputRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceInputRequest")
            .field("authority", &self.authority)
            .field("action_kind", &self.action.kind())
            .field("timeout_ms", &self.timeout_ms)
            .field("request_id", &self.request_id)
            .field("correlation_id", &self.correlation_id)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum IosCommand {
    Discover {
        timeout_ms: u64,
    },
    Pair {
        request: PairingRequest,
        timeout_ms: u64,
    },
    ConfirmPairing {
        device_id: String,
        pairing_id: String,
        timeout_ms: u64,
    },
    Connect {
        device_id: String,
        pairing_id: String,
        version: IosVersionWindow,
        timeout_ms: u64,
    },
    Acquire {
        device_id: String,
        actor_id: String,
        ttl_ms: u64,
    },
    Permission {
        device_id: String,
        session_id: u64,
        permission: Permission,
        decision: PermissionDecision,
        timeout_ms: u64,
    },
    Observe {
        binding: LeaseBinding,
        kind: ObservationKind,
        context: RequestContext,
        timeout_ms: u64,
    },
    Input {
        binding: LeaseBinding,
        action: Action,
        context: RequestContext,
        timeout_ms: u64,
    },
    ClipboardRead {
        binding: LeaseBinding,
        context: RequestContext,
        timeout_ms: u64,
    },
    ClipboardWrite {
        binding: LeaseBinding,
        content: SecretString,
        context: RequestContext,
        timeout_ms: u64,
    },
    Takeover {
        device_id: String,
        session_id: u64,
        credential: HumanCredential,
        context: RequestContext,
        timeout_ms: u64,
    },
    HumanInput {
        device_id: String,
        session_id: u64,
        grant_id: String,
        action: Action,
        context: RequestContext,
        timeout_ms: u64,
    },
    ReleaseHuman {
        device_id: String,
        session_id: u64,
        grant_id: String,
        context: RequestContext,
        timeout_ms: u64,
    },
    Release {
        binding: LeaseBinding,
        context: RequestContext,
    },
    Reconnect {
        device_id: String,
        pairing_id: String,
        version: IosVersionWindow,
        timeout_ms: u64,
    },
    Recover {
        device_id: String,
        timeout_ms: u64,
    },
    Status {
        device_id: String,
    },
    Capabilities {
        device_id: String,
    },
    Shutdown {
        timeout_ms: u64,
    },
}

impl fmt::Debug for IosCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Commands can contain typed text, clipboard contents, and credentials.
        // Keep diagnostics useful without ever rendering those payloads.
        let variant = match self {
            Self::Discover { .. } => "Discover",
            Self::Pair { .. } => "Pair",
            Self::ConfirmPairing { .. } => "ConfirmPairing",
            Self::Connect { .. } => "Connect",
            Self::Acquire { .. } => "Acquire",
            Self::Permission { .. } => "Permission",
            Self::Observe { .. } => "Observe",
            Self::Input { .. } => "Input",
            Self::ClipboardRead { .. } => "ClipboardRead",
            Self::ClipboardWrite { .. } => "ClipboardWrite",
            Self::Takeover { .. } => "Takeover",
            Self::HumanInput { .. } => "HumanInput",
            Self::ReleaseHuman { .. } => "ReleaseHuman",
            Self::Release { .. } => "Release",
            Self::Reconnect { .. } => "Reconnect",
            Self::Recover { .. } => "Recover",
            Self::Status { .. } => "Status",
            Self::Capabilities { .. } => "Capabilities",
            Self::Shutdown { .. } => "Shutdown",
        };
        f.write_str("IosCommand::")?;
        f.write_str(variant)
    }
}

/// Validate bounded device-input payloads before any adapter is called.
/// Text, keys, and clipboard content are never copied into diagnostics.
pub(crate) fn validate_device_input(action: &Action) -> Result<(), IosError> {
    match action {
        Action::Tap { .. } | Action::Swipe { .. } => Ok(()),
        Action::InputText { text } => {
            if text.is_empty()
                || text.len() > MAX_INPUT_TEXT_BYTES
                || text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t')
            {
                Err(IosError::InvalidRequest)
            } else {
                Ok(())
            }
        }
        Action::PressKey { key } => {
            if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
                Err(IosError::InvalidRequest)
            } else {
                Ok(())
            }
        }
    }
}

impl IosCommand {
    pub fn context(&self) -> Option<&RequestContext> {
        match self {
            Self::Observe { context, .. }
            | Self::Input { context, .. }
            | Self::ClipboardRead { context, .. }
            | Self::ClipboardWrite { context, .. }
            | Self::Takeover { context, .. }
            | Self::HumanInput { context, .. }
            | Self::ReleaseHuman { context, .. }
            | Self::Release { context, .. } => Some(context),
            _ => None,
        }
    }
}

pub(crate) fn checked_timeout(ms: u64) -> Result<std::time::Duration, IosError> {
    if ms == 0 || ms > MAX_TIMEOUT_MS {
        return Err(IosError::InvalidRequest);
    }
    Ok(std::time::Duration::from_millis(ms))
}
