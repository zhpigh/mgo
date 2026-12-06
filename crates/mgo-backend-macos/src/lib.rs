//! macOS desktop backend for the shared item 109 desktop authority seam.
//!
//! Scope: platform I/O only. This crate contains no claim, session, lease,
//! fence, idempotency, audit or peer state machine. It implements the shared
//! `DesktopInputAdapter` contract (`mgo_desktop_runtime::desktop_runtime::model`)
//! so that the macOS desktop is driven by exactly the same shared desktop
//! authority as the Windows and Linux desktops.
//!
//! The deterministic mock (`MockMacOsBackend`) is exercised by the
//! deterministic regressions. The native port (`NativeMacOsBackend`) has a
//! real implementation behind it on macOS: public CoreGraphics /
//! ApplicationServices / IOHID calls for event injection, read-only TCC
//! probing and live main-display geometry. Every native capability is gated by
//! the declared TCC permissions and fails closed when a gate is missing. Off
//! macOS the same public shape compiles and fails closed with `Unsupported`
//! because the API family does not exist there. No TCC permission is ever
//! requested, prompted for or simulated.

pub mod adapter;
pub mod capability;
pub mod mock;
pub mod native;
pub mod port;

#[cfg(test)]
mod tests;

pub use adapter::MacOsDesktopInputAdapter;
pub use capability::{
    CAPABILITY_MATRIX, CapabilityRow, CapabilityStatus, MacOsPermission, PermissionState,
    capability_matrix,
};
pub use mock::{MAX_COORDINATE, MAX_TEXT_BYTES, MacOsRecordedAction, MockMacOsBackend};
pub use native::{
    DisplayGeometry, DisplayPoint, EventInjector, NativeMacOsBackend, PermissionProber, VirtualKey,
    key_for,
};
pub use port::{MacOsAction, MacOsBackendError, MacOsDesktopPort};
