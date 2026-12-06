//! Non-authoritative HarmonyOS device port for the daemon-local `InputAdapter`.
//!
//! The imported WP1 facade, idempotency adapter, and observation-evidence module
//! remain in the source tree as inactive reference material; none is compiled or
//! exported here. This crate performs no HarmonyOS IPC, device discovery, network
//! I/O, or host input capture. `SessionRuntime` remains the sole authority.

use mgo_core::{Action, ControlError};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Stable names for the platform operations this adapter can report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarmonyCapability {
    Discovery,
    TrustedPairing,
    ScreenObservation,
    AccessibilityTree,
    TouchInput,
    KeyInput,
    TextInput,
    Clipboard,
    HumanTakeover,
}

/// Evidence/status is explicit: mock support is not a platform capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum CapabilityStatus {
    MockImplementedNotRealDeviceVerified,
    PlatformBlocked { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityEntry {
    pub capability: HarmonyCapability,
    pub status: CapabilityStatus,
}

const PLATFORM_BLOCK_REASON: &str =
    "No approved production HarmonyOS daemon interface is established; UiTest is test-HAP-only.";

/// Capability inventory is descriptive and never grants authority.
pub fn capability_matrix() -> Vec<CapabilityEntry> {
    use CapabilityStatus::MockImplementedNotRealDeviceVerified as Mock;
    use HarmonyCapability::*;
    let blocked = || CapabilityStatus::PlatformBlocked {
        reason: PLATFORM_BLOCK_REASON.to_owned(),
    };
    vec![
        CapabilityEntry {
            capability: Discovery,
            status: blocked(),
        },
        CapabilityEntry {
            capability: TrustedPairing,
            status: blocked(),
        },
        CapabilityEntry {
            capability: ScreenObservation,
            status: Mock,
        },
        CapabilityEntry {
            capability: AccessibilityTree,
            status: blocked(),
        },
        CapabilityEntry {
            capability: TouchInput,
            status: Mock,
        },
        CapabilityEntry {
            capability: KeyInput,
            status: Mock,
        },
        CapabilityEntry {
            capability: TextInput,
            status: Mock,
        },
        CapabilityEntry {
            capability: Clipboard,
            status: blocked(),
        },
        CapabilityEntry {
            capability: HumanTakeover,
            status: Mock,
        },
    ]
}

/// Device-domain lifecycle only. Human grant authority is never represented here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Disconnected,
    Connected,
    PermissionGranted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockEvent {
    Connected {
        generation: u64,
    },
    PermissionGranted {
        generation: u64,
    },
    Observed {
        generation: u64,
        sequence: u64,
    },
    InputAccepted {
        generation: u64,
        action_kind: &'static str,
    },
    Disconnected {
        generation: u64,
    },
}

/// Version carried by the mock handshake; a future public transport must negotiate
/// this before the session can become permission-bearing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub const CURRENT: Self = Self { major: 1, minor: 0 };
}

/// Device identity is deliberately opaque and contains no account-level data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveredDevice {
    pub local_id: String,
    pub display_name: String,
    pub transport: String,
}

/// A frame is an observation artifact from the device boundary. The mock uses
/// fixed bytes; real capture/encoding remains blocked until a public API exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationFrame {
    pub generation: u64,
    pub sequence: u64,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// Correlation metadata contains no action text or credential material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestContext {
    pub request_id: String,
    pub correlation_id: String,
}

impl RequestContext {
    fn validate(&self) -> Result<(), ControlError> {
        if self.request_id.is_empty()
            || self.request_id.len() > 128
            || self.correlation_id.is_empty()
            || self.correlation_id.len() > 128
        {
            Err(ControlError::InvalidAction)
        } else {
            Ok(())
        }
    }
}

/// Device transport seam. Implementations must bound each operation by the
/// supplied timeout and must not silently substitute host input mechanisms.
pub trait HarmonyTransport: Send {
    fn discover(&mut self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, ControlError>;
    fn connect(
        &mut self,
        device: &DiscoveredDevice,
        timeout: Duration,
    ) -> Result<ProtocolVersion, ControlError>;
    fn request_permission(&mut self, timeout: Duration) -> Result<(), ControlError>;
    fn observe(
        &mut self,
        generation: u64,
        sequence: u64,
        timeout: Duration,
    ) -> Result<ObservationFrame, ControlError>;
    fn input(&mut self, action: &Action, timeout: Duration) -> Result<(), ControlError>;
    /// Stop in-flight device input and confirm the caller's fence before it may
    /// acknowledge takeover or cleanup. Production transports must implement this
    /// with a platform-supported device-side cancellation primitive.
    fn cancel_and_confirm(&mut self, _fence: u64, _timeout: Duration) -> Result<(), ControlError> {
        Err(ControlError::BackendUnavailable)
    }
    fn close(&mut self, timeout: Duration);
}

const MAX_TRANSPORT_TIMEOUT: Duration = Duration::from_secs(30);

fn validate_timeout(timeout: Duration) -> Result<(), ControlError> {
    if timeout.is_zero() || timeout > MAX_TRANSPORT_TIMEOUT {
        Err(ControlError::InvalidAction)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportFailure {
    None,
    Discovery,
    PermissionDenied,
    Disconnect,
    VersionMismatch,
}

/// Deterministic transport test double; it never opens sockets or touches a device.
pub struct MockHarmonyTransport {
    failure: TransportFailure,
    connected: bool,
}

impl MockHarmonyTransport {
    pub fn new(failure: TransportFailure) -> Self {
        Self {
            failure,
            connected: false,
        }
    }
}

impl HarmonyTransport for MockHarmonyTransport {
    fn discover(&mut self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, ControlError> {
        validate_timeout(timeout)?;
        if self.failure == TransportFailure::Discovery {
            return Err(ControlError::BackendUnavailable);
        }
        Ok(vec![DiscoveredDevice {
            local_id: "mock-harmony-1".into(),
            display_name: "HarmonyOS mock".into(),
            transport: "mock".into(),
        }])
    }

    fn connect(
        &mut self,
        _device: &DiscoveredDevice,
        timeout: Duration,
    ) -> Result<ProtocolVersion, ControlError> {
        validate_timeout(timeout)?;
        if self.failure == TransportFailure::Disconnect {
            return Err(ControlError::Disconnected);
        }
        self.connected = true;
        if self.failure == TransportFailure::VersionMismatch {
            Ok(ProtocolVersion { major: 2, minor: 0 })
        } else {
            Ok(ProtocolVersion::CURRENT)
        }
    }

    fn request_permission(&mut self, timeout: Duration) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if !self.connected {
            return Err(ControlError::Disconnected);
        }
        if self.failure == TransportFailure::PermissionDenied {
            return Err(ControlError::BackendUnavailable);
        }
        Ok(())
    }

    fn observe(
        &mut self,
        generation: u64,
        sequence: u64,
        timeout: Duration,
    ) -> Result<ObservationFrame, ControlError> {
        validate_timeout(timeout)?;
        if !self.connected {
            return Err(ControlError::Disconnected);
        }
        Ok(ObservationFrame {
            generation,
            sequence,
            media_type: "application/octet-stream".into(),
            bytes: vec![0x4d, 0x47, 0x4f],
        })
    }

    fn input(&mut self, _action: &Action, timeout: Duration) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if !self.connected {
            return Err(ControlError::Disconnected);
        }
        Ok(())
    }

    fn cancel_and_confirm(&mut self, _fence: u64, timeout: Duration) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if !self.connected {
            return Err(ControlError::Disconnected);
        }
        Ok(())
    }

    fn close(&mut self, _timeout: Duration) {
        self.connected = false;
    }
}

/// Session wrapper enforces lifecycle, negotiated protocol, permission, and a
/// device-domain fence guard before delegating operations to the transport.
///
/// It stores no durable idempotency, audit, credential, grant, claim, session, or
/// lease authority. The fence is adopted from `SessionRuntime`, never allocated.
pub struct HarmonyControlSession<T: HarmonyTransport> {
    transport: T,
    device: Option<DiscoveredDevice>,
    state: SessionState,
    generation: u64,
    fence: u64,
    sequence: u64,
    paired: bool,
    events: Vec<MockEvent>,
}

impl<T: HarmonyTransport> HarmonyControlSession<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            device: None,
            state: SessionState::Disconnected,
            generation: 0,
            fence: 0,
            sequence: 0,
            paired: false,
            events: Vec::new(),
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn device_local_id(&self) -> Option<&str> {
        self.device.as_ref().map(|device| device.local_id.as_str())
    }
    pub fn fence(&self) -> u64 {
        self.fence
    }
    pub fn events(&self) -> &[MockEvent] {
        &self.events
    }

    /// Align the backend I/O guard with the fence already created by WP3. This
    /// does not grant authority; `SessionRuntime` remains the only authority owner.
    /// A fresh process may first adopt the durable recovery fence and then bind
    /// the immediately following fence for a new claim, but may never skip one.
    pub fn initialize_authoritative_fence(&mut self, fence: u64) -> Result<(), ControlError> {
        if self.state != SessionState::PermissionGranted
            || fence == 0
            || (self.fence != 0 && fence != self.fence && fence != self.fence.saturating_add(1))
        {
            return Err(ControlError::InvalidLease);
        }
        self.fence = fence;
        Ok(())
    }

    /// Dispatch only when the WP3-provided fence is current. Human-vs-AI policy
    /// is intentionally validated by `SessionRuntime` before reaching this I/O seam.
    pub fn input_for_authority(
        &mut self,
        expected_fence: u64,
        action: &Action,
        timeout: Duration,
    ) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if expected_fence != self.fence {
            return Err(ControlError::InvalidLease);
        }
        self.require_ai_authority()?;
        self.transport.input(action, timeout)?;
        self.events.push(MockEvent::InputAccepted {
            generation: self.generation,
            action_kind: action.kind(),
        });
        Ok(())
    }

    /// Confirm cancellation at a monotonic fence. Equal fences are accepted for
    /// recovery retries; only the immediately following runtime-issued fence may
    /// be adopted, and skipping epochs is rejected.
    pub fn cancel_and_confirm_fence(
        &mut self,
        fence: u64,
        timeout: Duration,
    ) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if fence != self.fence && fence != self.fence.saturating_add(1) {
            return Err(ControlError::InvalidLease);
        }
        self.transport.cancel_and_confirm(fence, timeout)?;
        self.fence = fence;
        Ok(())
    }

    pub fn discover(&mut self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, ControlError> {
        validate_timeout(timeout)?;
        self.transport.discover(timeout)
    }

    /// Pairing requires an explicit local confirmation. This flag is only a
    /// mock grant; it is not cryptographic identity or production trust.
    pub fn pair_after_local_confirmation(&mut self, confirmed: bool) -> Result<(), ControlError> {
        if !confirmed {
            return Err(ControlError::BackendUnavailable);
        }
        self.paired = true;
        Ok(())
    }

    pub fn connect(
        &mut self,
        device: DiscoveredDevice,
        timeout: Duration,
    ) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if self.state != SessionState::Disconnected || !self.paired {
            return Err(ControlError::BackendUnavailable);
        }
        if device.local_id.is_empty() || device.local_id.len() > 128 {
            return Err(ControlError::InvalidAction);
        }
        let version = self.transport.connect(&device, timeout)?;
        if version.major != ProtocolVersion::CURRENT.major
            || version.minor > ProtocolVersion::CURRENT.minor
        {
            self.transport.close(timeout);
            return Err(ControlError::BackendUnavailable);
        }
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or(ControlError::InvalidAction)?;
        self.sequence = 0;
        self.device = Some(device);
        self.state = SessionState::Connected;
        self.events.push(MockEvent::Connected {
            generation: self.generation,
        });
        Ok(())
    }

    pub fn grant_permission(&mut self, timeout: Duration) -> Result<(), ControlError> {
        validate_timeout(timeout)?;
        if self.state != SessionState::Connected {
            return Err(ControlError::Disconnected);
        }
        self.transport.request_permission(timeout)?;
        self.state = SessionState::PermissionGranted;
        self.events.push(MockEvent::PermissionGranted {
            generation: self.generation,
        });
        Ok(())
    }

    pub fn observe(
        &mut self,
        context: &RequestContext,
        timeout: Duration,
    ) -> Result<ObservationFrame, ControlError> {
        context.validate()?;
        validate_timeout(timeout)?;
        self.require_ai_authority()?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ControlError::InvalidAction)?;
        let frame = self
            .transport
            .observe(self.generation, self.sequence, timeout)?;
        if frame.generation != self.generation || frame.sequence != self.sequence {
            self.disconnect(timeout);
            return Err(ControlError::Disconnected);
        }
        self.events.push(MockEvent::Observed {
            generation: self.generation,
            sequence: self.sequence,
        });
        Ok(frame)
    }

    pub fn disconnect(&mut self, timeout: Duration) {
        self.transport.close(timeout.min(MAX_TRANSPORT_TIMEOUT));
        self.fence = self.fence.saturating_add(1);
        self.state = SessionState::Disconnected;
        self.device = None;
        self.events.push(MockEvent::Disconnected {
            generation: self.generation,
        });
    }

    fn require_ai_authority(&self) -> Result<(), ControlError> {
        match self.state {
            SessionState::PermissionGranted => Ok(()),
            SessionState::Disconnected => Err(ControlError::Disconnected),
            SessionState::Connected => Err(ControlError::BackendUnavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> HarmonyControlSession<MockHarmonyTransport> {
        let timeout = Duration::from_secs(1);
        let mut control =
            HarmonyControlSession::new(MockHarmonyTransport::new(TransportFailure::None));
        let device = control.discover(timeout).unwrap().remove(0);
        control.pair_after_local_confirmation(true).unwrap();
        control.connect(device, timeout).unwrap();
        control.grant_permission(timeout).unwrap();
        control
    }

    #[test]
    fn fence_is_adopted_from_runtime_and_cannot_skip_epochs() {
        let timeout = Duration::from_secs(1);
        let mut control = connected();
        control.initialize_authoritative_fence(7).unwrap();
        assert_eq!(control.fence(), 7);
        assert_eq!(
            control.initialize_authoritative_fence(9),
            Err(ControlError::InvalidLease)
        );
        control
            .input_for_authority(7, &Action::Tap { x: 1, y: 2 }, timeout)
            .unwrap();
        control.cancel_and_confirm_fence(8, timeout).unwrap();
        assert_eq!(control.fence(), 8);
    }

    #[test]
    fn recovery_fence_can_be_followed_by_exactly_one_new_claim_fence() {
        let timeout = Duration::from_secs(1);
        let mut control = connected();
        control.initialize_authoritative_fence(3).unwrap();
        control.cancel_and_confirm_fence(3, timeout).unwrap();
        control.initialize_authoritative_fence(4).unwrap();
        assert_eq!(control.fence(), 4);
        assert_eq!(
            control.initialize_authoritative_fence(6),
            Err(ControlError::InvalidLease)
        );
    }

    #[test]
    fn permission_and_version_failures_fail_closed() {
        let timeout = Duration::from_secs(1);
        let mut denied = HarmonyControlSession::new(MockHarmonyTransport::new(
            TransportFailure::PermissionDenied,
        ));
        let device = denied.discover(timeout).unwrap().remove(0);
        denied.pair_after_local_confirmation(true).unwrap();
        denied.connect(device, timeout).unwrap();
        assert_eq!(
            denied.grant_permission(timeout),
            Err(ControlError::BackendUnavailable)
        );

        let mut mismatch = HarmonyControlSession::new(MockHarmonyTransport::new(
            TransportFailure::VersionMismatch,
        ));
        let device = mismatch.discover(timeout).unwrap().remove(0);
        mismatch.pair_after_local_confirmation(true).unwrap();
        assert_eq!(
            mismatch.connect(device, timeout),
            Err(ControlError::BackendUnavailable)
        );
    }
}
