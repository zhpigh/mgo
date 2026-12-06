//! Windows desktop I/O port. No authority, epoch, idempotency or peer state.

use mgo_core::phase1::error::ErrorCode;

use crate::capability::{CapabilityRow, PermissionState, WindowsPermission};

/// One atomic Windows input event.
///
/// The text and key payloads are only present while an authenticated adapter
/// is dispatching. The deterministic mock records the event kind but discards
/// the content before it reaches any inspectable log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsAction {
    /// A short pointer click at physical desktop coordinates.
    Click { x: u32, y: u32 },
    /// A pointer drag between physical desktop coordinates.
    Drag { x1: u32, y1: u32, x2: u32, y2: u32 },
    /// Unicode text injection.
    Text(String),
    /// A named key press.
    Key(String),
}

/// Failure taxonomy at the Windows I/O boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsBackendError {
    /// The Windows gate refused the operation. Known pre-dispatch failure.
    PermissionDenied,
    /// The Windows gate has not been resolved yet. Known pre-dispatch failure.
    PermissionRequired,
    /// The capability is not implemented. Known pre-dispatch failure.
    Unsupported,
    /// The Windows platform boundary forbids the operation. Known pre-dispatch
    /// failure.
    PlatformBlocked,
    /// The action payload is invalid. Known pre-dispatch failure.
    InvalidInput,
    /// The desktop session is not connected. Known pre-dispatch failure.
    NotConnected,
    /// A human owns the desktop. Known pre-dispatch failure.
    HumanOwnsControl,
    /// The target runs at a higher integrity level, or the input would reach
    /// the secure desktop. Known pre-dispatch failure; the backend never
    /// elevates to satisfy it.
    IntegrityLevelBlocked,
    /// The injected event may or may not have crossed the boundary.
    /// Ambiguous.
    TransportFailure,
}

impl WindowsBackendError {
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
                | Self::IntegrityLevelBlocked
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
            Self::IntegrityLevelBlocked => ErrorCode::PermissionDenied,
            Self::TransportFailure => ErrorCode::OutcomeUnknown,
        }
    }
}

/// Platform I/O boundary for the Windows desktop backend.
///
/// This port owns no `DeviceId`, claim, epoch, lease, idempotency key, audit
/// record or peer identity. It is deliberately smaller than the item 109
/// `DesktopInputAdapter`; the adapter below translates the frozen target
/// result into this port and translates the port outcome back.
pub trait WindowsDesktopPort: Send + Sync {
    /// The capability matrix for the current port implementation.
    fn capabilities(&self) -> &'static [CapabilityRow];

    /// Dispatch one atomic input event.
    ///
    /// `Ok(())` means the host event was dispatched, not that its effect was
    /// observed. Known pre-dispatch failures are returned as
    /// [`WindowsBackendError`]; transport failures are ambiguous.
    fn execute(&self, action: &WindowsAction) -> Result<(), WindowsBackendError>;

    /// Stop any held input owned by this port and confirm the stop.
    ///
    /// The native path releases a mouse button or key that a failed gesture
    /// left held and reports only what it actually released: nothing held is
    /// an honest confirmation, never a claim that a completed event was rolled
    /// back. The mock holds no input and confirms the cancellation request.
    fn cancel_and_confirm(&self) -> Result<(), WindowsBackendError>;

    /// Report the current state of one Windows gate.
    fn permission_state(&self, permission: WindowsPermission) -> PermissionState;
}
