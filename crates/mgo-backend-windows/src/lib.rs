//! Windows desktop backend for the shared item 109 desktop authority seam.
//!
//! Scope: platform I/O only. This crate contains no claim, session, lease,
//! fence, idempotency, audit or peer state machine. It implements the shared
//! `DesktopInputAdapter` contract (`mgo_desktop_runtime::desktop_runtime::model`)
//! so that the Windows desktop is driven by exactly the same shared desktop
//! authority as the macOS and Linux desktops.
//!
//! The deterministic mock (`MockWindowsBackend`) and the injected-fake native
//! dependencies are the surfaces exercised by the regressions in this crate.
//! The native backend (`NativeWindowsBackend`) drives the public `SendInput`
//! path on Windows; nothing is ever elevated, no integrity boundary is ever
//! crossed and the secure desktop is never touched. Off Windows it binds a
//! fail-closed `Unsupported` dependency set.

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
