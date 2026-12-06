//! Linux desktop backend for the shared item 109 desktop authority seam.
//!
//! Scope: platform I/O only. This crate contains no claim, session, lease,
//! fence, idempotency, audit or peer state machine. It implements the shared
//! `DesktopInputAdapter` contract (`mgo_desktop_runtime::desktop_runtime::model`)
//! so that the Linux desktop is driven by exactly the same shared desktop
//! authority as the macOS and Windows desktops.
//!
//! The deterministic mock (`MockLinuxBackend`) and the injected-fake native
//! dependencies are the surfaces exercised by the regressions in this crate.
//! The native backend (`NativeLinuxBackend`) drives the public X11 / XTest
//! input path on Linux; it never requests a portal session, opens a PipeWire
//! stream or connects to AT-SPI, and it never synthesizes input on Wayland.
//! Off Linux it binds a fail-closed `Unsupported` dependency set.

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
