//! Fail-closed native Linux scaffold.
//!
//! No native Linux API is called from this tree: no portal session is
//! requested, no PipeWire stream is opened, no AT-SPI bus is connected and no
//! X11 connection is opened. The scaffold advertises the native capability
//! matrix, reports every gate as undetermined, and refuses every input and
//! every cancellation request.

use crate::{
    capability::{CapabilityRow, LinuxPermission, PermissionState, capability_matrix},
    port::{LinuxAction, LinuxBackendError, LinuxDesktopPort},
};

/// Native Linux backend that refuses every operation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeLinuxBackend;

impl NativeLinuxBackend {
    /// Create the native scaffold.
    pub const fn new() -> Self {
        Self
    }
}

impl LinuxDesktopPort for NativeLinuxBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, _action: &LinuxAction) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::PlatformBlocked)
    }

    fn cancel_and_confirm(&self) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::PlatformBlocked)
    }

    fn permission_state(&self, _permission: LinuxPermission) -> PermissionState {
        PermissionState::NotDetermined
    }
}
