//! Deterministic macOS desktop backend.
//!
//! The mock never touches the real desktop. It makes the macOS permission
//! boundary explicit and observable: a capability whose TCC permission is
//! denied, restricted or undetermined fails closed before any event is
//! produced.

use std::{collections::BTreeMap, sync::Mutex};

use crate::{
    capability::{CapabilityRow, MacOsPermission, PermissionState, capability_matrix},
    port::{MacOsAction, MacOsBackendError, MacOsDesktopPort},
};

/// Upper bound for a logical display coordinate.
pub const MAX_COORDINATE: u32 = 100_000;
/// Upper bound for an injected text or key payload.
pub const MAX_TEXT_BYTES: usize = 4096;

/// One macOS event that reached the host layer.
///
/// Text and key content is discarded: only the event kind is retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacOsRecordedAction {
    /// A pointer click.
    Tap { x: u32, y: u32 },
    /// A pointer drag.
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    /// Unicode text injection, content discarded.
    Text,
    /// A named key press, content discarded.
    Key,
}

/// Deterministic macOS backend used by the deterministic regressions.
#[derive(Debug)]
pub struct MockMacOsBackend {
    state: Mutex<MockState>,
}

#[derive(Debug)]
struct MockState {
    connected: bool,
    permissions: BTreeMap<MacOsPermission, PermissionState>,
    human_owns_control: bool,
    events: Vec<MacOsRecordedAction>,
    ambiguous_dispatches: usize,
    cancel_requests: usize,
    fail_next: Option<MacOsBackendError>,
}

impl Default for MockMacOsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockMacOsBackend {
    /// A disconnected backend whose permissions are all undetermined.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MockState {
                connected: false,
                permissions: BTreeMap::from([
                    (
                        MacOsPermission::ScreenRecording,
                        PermissionState::NotDetermined,
                    ),
                    (
                        MacOsPermission::Accessibility,
                        PermissionState::NotDetermined,
                    ),
                    (
                        MacOsPermission::InputMonitoring,
                        PermissionState::NotDetermined,
                    ),
                ]),
                human_owns_control: false,
                events: Vec::new(),
                ambiguous_dispatches: 0,
                cancel_requests: 0,
                fail_next: None,
            }),
        }
    }

    /// A connected backend whose input permissions are granted.
    ///
    /// The screen-recording permission stays undetermined because input does
    /// not depend on it; observation does.
    pub fn granted_session() -> Self {
        let backend = Self::new();
        backend.set_permission(MacOsPermission::Accessibility, PermissionState::Granted);
        backend.set_permission(MacOsPermission::InputMonitoring, PermissionState::Granted);
        backend.set_connected(true);
        backend
    }

    /// Connect or disconnect the mock desktop session.
    pub fn set_connected(&self, connected: bool) {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.connected = connected;
    }

    /// Set one explicit TCC permission state.
    pub fn set_permission(&self, permission: MacOsPermission, value: PermissionState) {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.permissions.insert(permission, value);
    }

    /// Grant one TCC permission.
    pub fn grant(&self, permission: MacOsPermission) {
        self.set_permission(permission, PermissionState::Granted);
    }

    /// Deny one TCC permission.
    pub fn deny(&self, permission: MacOsPermission) {
        self.set_permission(permission, PermissionState::Denied);
    }

    /// Hand the desktop to a human. Further AI dispatch is refused.
    pub fn takeover_by_human(&self) {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.human_owns_control = true;
    }

    /// Return the desktop to AI control.
    pub fn release_human(&self) {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.human_owns_control = false;
    }

    /// Make the next dispatch attempt fail with the given backend error.
    pub fn fail_next_input(&self, error: MacOsBackendError) {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.fail_next = Some(error);
    }

    /// Every event that reached the host layer, including ambiguous ones.
    pub fn events(&self) -> Vec<MacOsRecordedAction> {
        let state = self.state.lock().expect("mock macOS state poisoned");
        state.events.clone()
    }

    /// The number of dispatch attempts whose outcome was ambiguous.
    pub fn ambiguous_dispatch_count(&self) -> usize {
        let state = self.state.lock().expect("mock macOS state poisoned");
        state.ambiguous_dispatches
    }

    /// The number of adapter cancellation requests that reached the backend.
    pub fn cancel_requests(&self) -> usize {
        let state = self.state.lock().expect("mock macOS state poisoned");
        state.cancel_requests
    }

    fn required_permissions(action: &MacOsAction) -> Vec<MacOsPermission> {
        match action {
            MacOsAction::Tap { .. }
            | MacOsAction::Swipe { .. }
            | MacOsAction::Text(_)
            | MacOsAction::Key(_) => vec![
                MacOsPermission::Accessibility,
                MacOsPermission::InputMonitoring,
            ],
        }
    }

    fn check_bounds(action: &MacOsAction) -> Result<(), MacOsBackendError> {
        let invalid = match action {
            MacOsAction::Tap { x, y } => *x > MAX_COORDINATE || *y > MAX_COORDINATE,
            MacOsAction::Swipe { x1, y1, x2, y2 } => [*x1, *y1, *x2, *y2]
                .into_iter()
                .any(|value| value > MAX_COORDINATE),
            MacOsAction::Text(text) | MacOsAction::Key(text) => text.len() > MAX_TEXT_BYTES,
        };
        if invalid {
            return Err(MacOsBackendError::InvalidInput);
        }
        Ok(())
    }
}

impl MacOsDesktopPort for MockMacOsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &MacOsAction) -> Result<(), MacOsBackendError> {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        if !state.connected {
            return Err(MacOsBackendError::NotConnected);
        }
        if state.human_owns_control {
            return Err(MacOsBackendError::HumanOwnsControl);
        }
        for permission in Self::required_permissions(action) {
            match state
                .permissions
                .get(&permission)
                .copied()
                .unwrap_or(PermissionState::NotDetermined)
            {
                PermissionState::Granted => {}
                PermissionState::Denied | PermissionState::Restricted => {
                    return Err(MacOsBackendError::PermissionDenied);
                }
                PermissionState::NotDetermined => {
                    return Err(MacOsBackendError::PermissionRequired);
                }
            }
        }
        Self::check_bounds(action)?;
        let recorded = match action {
            MacOsAction::Tap { x, y } => MacOsRecordedAction::Tap { x: *x, y: *y },
            MacOsAction::Swipe { x1, y1, x2, y2 } => MacOsRecordedAction::Swipe {
                x1: *x1,
                y1: *y1,
                x2: *x2,
                y2: *y2,
            },
            // The content is deliberately dropped after the permission check.
            MacOsAction::Text(_) => MacOsRecordedAction::Text,
            MacOsAction::Key(_) => MacOsRecordedAction::Key,
        };
        state.events.push(recorded);
        if let Some(error) = state.fail_next.take() {
            // The event may already have crossed the boundary, so it stays in
            // the event log and the attempt is counted as ambiguous.
            state.ambiguous_dispatches += 1;
            return Err(error);
        }
        Ok(())
    }

    fn cancel_and_confirm(&self) -> Result<(), MacOsBackendError> {
        let mut state = self.state.lock().expect("mock macOS state poisoned");
        state.cancel_requests += 1;
        Ok(())
    }

    fn permission_state(&self, permission: MacOsPermission) -> PermissionState {
        let state = self.state.lock().expect("mock macOS state poisoned");
        state
            .permissions
            .get(&permission)
            .copied()
            .unwrap_or(PermissionState::NotDetermined)
    }
}
