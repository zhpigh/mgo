//! Linux desktop I/O port. No authority, epoch, idempotency or peer state.

use mgo_core::phase1::error::ErrorCode;

use crate::capability::{CapabilityRow, LinuxPermission, PermissionState};

/// One atomic Linux input event.
///
/// The text and key payloads are only present while an authenticated adapter
/// is dispatching. The deterministic mock records the event kind but discards
/// the content before it reaches any inspectable log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxAction {
    /// A short pointer tap at physical desktop coordinates.
    Tap { x: u32, y: u32 },
    /// A pointer swipe between physical desktop coordinates.
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    /// Unicode text injection.
    Text(String),
    /// A named key press.
    Key(String),
}

/// Failure taxonomy at the Linux I/O boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxBackendError {
    /// The Linux gate refused the operation. Known pre-dispatch failure.
    PermissionDenied,
    /// The Linux gate has not been resolved yet. Known pre-dispatch failure.
    PermissionRequired,
    /// The capability is not implemented. Known pre-dispatch failure.
    Unsupported,
    /// The Linux platform boundary forbids the operation. Known pre-dispatch
    /// failure.
    PlatformBlocked,
    /// The action payload is invalid. Known pre-dispatch failure.
    InvalidInput,
    /// The desktop session is not connected. Known pre-dispatch failure.
    NotConnected,
    /// A human owns the desktop. Known pre-dispatch failure.
    HumanOwnsControl,
    /// The injected event may or may not have crossed the boundary.
    /// Ambiguous.
    TransportFailure,
}

impl LinuxBackendError {
    /// True when the backend proves that no event crossed its boundary.
    ///
    /// Only these errors may be committed as a `NotAccepted` receipt. Every
    /// other error is returned to the shared authority runtime so it can move
    /// to `BackendUncertain` instead of asserting a no-effect outcome.
    pub const fn is_known_no_effect(self) -> bool {
        matches!(
            self,
            Self::PermissionDenied
                | Self::PermissionRequired
                | Self::Unsupported
                | Self::PlatformBlocked
                | Self::InvalidInput
                | Self::NotConnected
                | Self::HumanOwnsControl
        )
    }

    /// The frozen error code surfaced to the authority runtime.
    pub const fn error_code(self) -> ErrorCode {
        match self {
            Self::PermissionDenied => ErrorCode::PermissionDenied,
            Self::PermissionRequired => ErrorCode::CapabilityUnavailable,
            Self::Unsupported => ErrorCode::UnsupportedCapability,
            Self::PlatformBlocked => ErrorCode::UnsupportedCapability,
            Self::InvalidInput => ErrorCode::InvalidRequest,
            Self::NotConnected => ErrorCode::BackendDisconnected,
            Self::HumanOwnsControl => ErrorCode::HumanActionNotAuthorized,
            Self::TransportFailure => ErrorCode::OutcomeUnknown,
        }
    }
}

/// Platform I/O boundary for the Linux desktop backend.
///
/// This port owns no `DeviceId`, claim, epoch, lease, idempotency key, audit
/// record or peer identity. It is deliberately smaller than the item 109
/// `DesktopInputAdapter`; the adapter below translates the frozen target
/// result into this port and translates the port outcome back.
pub trait LinuxDesktopPort: Send + Sync {
    /// The capability matrix for the current port implementation.
    fn capabilities(&self) -> &'static [CapabilityRow];

    /// Dispatch one atomic input event.
    ///
    /// `Ok(())` means the host event was dispatched, not that its effect was
    /// observed. Known pre-dispatch failures are returned as
    /// [`LinuxBackendError`]; transport failures are ambiguous.
    fn execute(&self, action: &LinuxAction) -> Result<(), LinuxBackendError>;

    /// Stop any held input owned by this port and confirm the stop.
    ///
    /// The native path releases a mouse button or key that a failed gesture
    /// left held and reports only what it actually released: nothing held is
    /// an honest confirmation, never a claim that a completed event was rolled
    /// back. The mock holds no input and confirms the cancellation request.
    fn cancel_and_confirm(&self) -> Result<(), LinuxBackendError>;

    /// Report the current state of one Linux gate.
    fn permission_state(&self, permission: LinuxPermission) -> PermissionState;
}
