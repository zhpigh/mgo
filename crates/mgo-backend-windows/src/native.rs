//! Fail-closed native Windows scaffold.
//!
//! No native Windows API is called from this tree. The scaffold exists so the
//! production path has one explicit shape: it advertises the native
//! capability matrix, reports every gate as undetermined, and refuses every
//! input and every cancellation request. Nothing here elevates, crosses an
//! integrity boundary or touches the secure desktop.

use crate::{
    capability::{CapabilityRow, PermissionState, WindowsPermission, capability_matrix},
    port::{WindowsAction, WindowsBackendError, WindowsDesktopPort},
};

/// Native Windows backend that refuses every operation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeWindowsBackend;

impl NativeWindowsBackend {
    /// Create the native scaffold.
    pub const fn new() -> Self {
        Self
    }
}

impl WindowsDesktopPort for NativeWindowsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, _action: &WindowsAction) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::PlatformBlocked)
    }

    fn cancel_and_confirm(&self) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::PlatformBlocked)
    }

    fn permission_state(&self, _permission: WindowsPermission) -> PermissionState {
        PermissionState::NotDetermined
    }
}
