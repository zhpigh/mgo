//! Fail-closed native macOS scaffold.
//!
//! No native macOS API is called from this tree. The scaffold exists so the
//! production path has one explicit shape: it advertises the native
//! capability matrix, reports every permission as undetermined, and refuses
//! every input and every cancellation request. Nothing here simulates a TCC
//! grant.

use crate::{
    capability::{CapabilityRow, MacOsPermission, PermissionState, capability_matrix},
    port::{MacOsAction, MacOsBackendError, MacOsDesktopPort},
};

/// Native macOS backend that refuses every operation.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeMacOsBackend;

impl NativeMacOsBackend {
    /// Create the native scaffold.
    pub const fn new() -> Self {
        Self
    }
}

impl MacOsDesktopPort for NativeMacOsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, _action: &MacOsAction) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::PlatformBlocked)
    }

    fn cancel_and_confirm(&self) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::PlatformBlocked)
    }

    fn permission_state(&self, _permission: MacOsPermission) -> PermissionState {
        PermissionState::NotDetermined
    }
}
