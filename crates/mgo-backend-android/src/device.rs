//! Android-specific platform boundary layered onto the existing `Backend`.
//!
//! Transport implementations exchange device-domain operations only. They never
//! inspect or synthesize host pointer/keyboard input.

use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
use crate::AndroidError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AndroidCapability {
    Discovery,
    VideoObservation,
    UiTree,
    Touch,
    KeyInput,
    TextInput,
    ClipboardRead,
    ClipboardWrite,
    PowerControl,
    WindowControl,
    HumanTakeover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Implemented,
    Blocked,
    NotRealDeviceVerified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidCapabilityRecord {
    pub capability: AndroidCapability,
    pub state: CapabilityState,
    pub evidence: &'static str,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    UsbAdb,
    LanAdb,
    Mock,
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
pub struct AndroidDeviceDescriptor {
    /// Stable opaque daemon identifier; never an ADB serial or account identifier.
    pub device_id: String,
    pub transport: TransportKind,
    pub online: bool,
    pub trust: TrustState,
    pub protocol_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidConnectRequest {
    pub device_id: String,
    pub transport: TransportKind,
    /// LAN endpoint only; credentials/pairing codes are never accepted here.
    pub endpoint: Option<String>,
    pub expected_protocol_version: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidFrame {
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    pub encoding: String,
    pub captured_at_ms: u64,
    /// Bounded opaque media payload. Consumers must not log or audit its bytes.
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for AndroidFrame {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AndroidFrame")
            .field("sequence", &self.sequence)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("encoding", &self.encoding)
            .field("captured_at_ms", &self.captured_at_ms)
            .field("bytes", &"[redacted]")
            .finish()
    }
}

impl AndroidFrame {
    pub fn validate(&self) -> Result<(), AndroidError> {
        if self.width == 0
            || self.height == 0
            || self.bytes.is_empty()
            || self.bytes.len() > MAX_FRAME_BYTES
            || self.encoding.len() > 32
        {
            return Err(AndroidError::InvalidData);
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNode {
    pub node_id: String,
    pub role: String,
    pub bounds: [u32; 4],
    pub text: Option<String>,
    pub clickable: bool,
    pub enabled: bool,
}

impl std::fmt::Debug for UiNode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UiNode")
            .field("node_id", &self.node_id)
            .field("role", &self.role)
            .field("bounds", &self.bounds)
            .field("text", &self.text.as_ref().map(|_| "[redacted]"))
            .field("clickable", &self.clickable)
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidUiTree {
    pub revision: u64,
    pub captured_at_ms: u64,
    pub nodes: Vec<UiNode>,
}

impl std::fmt::Debug for AndroidUiTree {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AndroidUiTree")
            .field("revision", &self.revision)
            .field("captured_at_ms", &self.captured_at_ms)
            .field("node_count", &self.nodes.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerCommand {
    Toggle,
    ScreenOn,
    ScreenOff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowCommand {
    Home,
    Back,
    Recents,
}

pub trait AndroidAdapter: Send + Sync {
    fn capability_matrix(&self) -> Vec<AndroidCapabilityRecord>;
    /// Opaque identity of the currently selected device, if any. Human grants
    /// are bound to this identity and cannot be issued before device selection.
    fn connected_device_id(&self) -> Option<String> {
        None
    }
    fn discover_devices(&self) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError>;
    fn connect_device(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError>;
    fn pair_device(
        &self,
        _endpoint: &str,
        _pairing_code: &str,
        _timeout: Duration,
    ) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }
    fn observe_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError>;
    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError>;
    fn clipboard_get(&self, timeout: Duration) -> Result<Option<String>, AndroidError>;
    fn clipboard_set(&self, text: &str, timeout: Duration) -> Result<(), AndroidError>;
    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError>;
    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError>;
    fn shutdown(&self) -> Result<(), AndroidError>;
}

/// Low-level command boundary. Implementations must enforce both a deadline and
/// a maximum output size before returning data to the daemon.
pub trait AndroidTransport: Send + Sync {
    fn kind(&self) -> TransportKind;
    fn discover(&self, timeout: Duration) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError>;
    fn connect(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError>;
    fn capture_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError>;
    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError>;
    fn execute_device_input(
        &self,
        action: &mgo_core::Action,
        timeout: Duration,
    ) -> Result<(), AndroidError>;
    fn clipboard_get(&self, _timeout: Duration) -> Result<Option<String>, AndroidError> {
        Err(AndroidError::Unsupported)
    }
    fn clipboard_set(&self, _text: &str, _timeout: Duration) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }
    fn power(&self, _command: PowerCommand, _timeout: Duration) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }
    fn window(&self, _command: WindowCommand, _timeout: Duration) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }
    fn shutdown(&self) -> Result<(), AndroidError>;
}
