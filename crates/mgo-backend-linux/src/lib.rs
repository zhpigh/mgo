//! Linux desktop backend for the shared item 109 desktop authority seam.
//!
//! Scope: platform I/O only. This crate contains no claim, session, lease,
//! fence, idempotency, audit or peer state machine. It implements the shared
//! `DesktopInputAdapter` contract (`mgo_daemon::desktop_runtime::model`)
//! so that the Linux desktop is driven by exactly the same shared desktop
//! authority as the macOS and Windows desktops.
//!
//! The deterministic mock (`MockLinuxBackend`) is the only surface that is
//! exercised by the regressions in this crate. The native scaffold
//! (`NativeLinuxBackend`) refuses every operation: no native Linux call is
//! implemented here, no portal session is requested and no input is ever
//! synthesized on Wayland.

pub mod adapter;
pub mod capability;
pub mod mock;
pub mod native;
pub mod port;

#[cfg(test)]
mod tests;

pub use adapter::LinuxDesktopInputAdapter;
pub use capability::{
    CAPABILITY_MATRIX, CapabilityRow, CapabilityStatus, LinuxDisplayServer, LinuxPermission,
    PermissionState, capability_matrix,
};
pub use mock::{LinuxRecordedAction, MAX_COORDINATE, MAX_TEXT_BYTES, MockLinuxBackend};
pub use native::NativeLinuxBackend;
pub use port::{LinuxAction, LinuxBackendError, LinuxDesktopPort};
