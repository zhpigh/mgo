//! Windows desktop backend for the shared item 109 desktop authority seam.
//!
//! Scope: platform I/O only. This crate contains no claim, session, lease,
//! fence, idempotency, audit or peer state machine. It implements the shared
//! `DesktopInputAdapter` contract (`mgo_daemon::desktop_runtime::model`)
//! so that the Windows desktop is driven by exactly the same shared desktop
//! authority as the macOS and Linux desktops.
//!
//! The deterministic mock (`MockWindowsBackend`) is the only surface that is
//! exercised by the regressions in this crate. The native scaffold
//! (`NativeWindowsBackend`) refuses every operation: no native Windows call is
//! implemented here, nothing is ever elevated, and no integrity boundary is
//! ever crossed.

pub mod adapter;
pub mod capability;
pub mod mock;
pub mod native;
pub mod port;

#[cfg(test)]
mod tests;

pub use adapter::WindowsDesktopInputAdapter;
pub use capability::{
    CAPABILITY_MATRIX, CapabilityRow, CapabilityStatus, PermissionState, WindowsPermission,
    capability_matrix,
};
pub use mock::{MAX_COORDINATE, MAX_TEXT_BYTES, MockWindowsBackend, WindowsRecordedAction};
pub use native::NativeWindowsBackend;
pub use port::{WindowsAction, WindowsBackendError, WindowsDesktopPort};
