//! Deterministic Windows desktop backend.
//!
//! The mock never touches the real desktop. It makes the Windows gate
//! boundary explicit and observable: capture, automation, input injection and
//! the integrity level are separate gates, and the secure desktop is a hard
//! fail-closed boundary that the backend never tries to cross.

use std::{collections::BTreeMap, sync::Mutex};

use crate::{
    capability::{CapabilityRow, PermissionState, WindowsPermission, capability_matrix},
    port::{WindowsAction, WindowsBackendError, WindowsDesktopPort},
};

/// Upper bound for a physical desktop coordinate.
pub const MAX_COORDINATE: u32 = 100_000;
/// Upper bound for an injected text or key payload.
pub const MAX_TEXT_BYTES: usize = 4096;

/// One Windows event that reached the host layer.
///
/// Text and key content is discarded: only the event kind is retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsRecordedAction {
    /// A pointer click.
    Click { x: u32, y: u32 },
    /// A pointer drag.
    Drag { x1: u32, y1: u32, x2: u32, y2: u32 },
    /// Unicode text injection, content discarded.
    Text,
    /// A named key press, content discarded.
    Key,
}

/// Deterministic Windows backend used by the deterministic regressions.
#[derive(Debug)]
pub struct MockWindowsBackend {
    state: Mutex<MockState>,
}

#[derive(Debug)]
struct MockState {
    connected: bool,
    permissions: BTreeMap<WindowsPermission, PermissionState>,
    secure_desktop: bool,
    human_owns_control: bool,
    events: Vec<WindowsRecordedAction>,
    ambiguous_dispatches: usize,
    cancel_requests: usize,
    fail_next: Option<WindowsBackendError>,
}

impl Default for MockWindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockWindowsBackend {
    /// A disconnected backend whose gates are all undetermined.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MockState {
                connected: false,
                permissions: BTreeMap::from([
                    (
                        WindowsPermission::ScreenCapture,
                        PermissionState::NotDetermined,
                    ),
                    (
                        WindowsPermission::UiAutomation,
                        PermissionState::NotDetermined,
                    ),
                    (
                        WindowsPermission::InputInjection,
                        PermissionState::NotDetermined,
                    ),
                    (
                        WindowsPermission::IntegrityLevel,
                        PermissionState::NotDetermined,
                    ),
                ]),
                secure_desktop: false,
                human_owns_control: false,
                events: Vec::new(),
                ambiguous_dispatches: 0,
                cancel_requests: 0,
                fail_next: None,
            }),
        }
    }

    /// A connected backend whose input gates are satisfied.
    ///
    /// The capture and automation gates stay undetermined because input does
    /// not depend on them; observation does.
    pub fn granted_session() -> Self {
        let backend = Self::new();
        backend.set_permission(WindowsPermission::InputInjection, PermissionState::Granted);
        backend.set_permission(WindowsPermission::IntegrityLevel, PermissionState::Granted);
        backend.set_connected(true);
        backend
    }

    /// Connect or disconnect the mock desktop session.
    pub fn set_connected(&self, connected: bool) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.connected = connected;
    }

    /// Set one explicit Windows gate state.
    pub fn set_permission(&self, permission: WindowsPermission, value: PermissionState) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.permissions.insert(permission, value);
    }

    /// Grant one Windows gate.
    pub fn grant(&self, permission: WindowsPermission) {
        self.set_permission(permission, PermissionState::Granted);
    }

    /// Deny one Windows gate.
    pub fn deny(&self, permission: WindowsPermission) {
        self.set_permission(permission, PermissionState::Denied);
    }

    /// Mark the target as living on the secure desktop.
    ///
    /// The backend refuses input in that state. It never elevates and never
    /// asks for an elevation prompt.
    pub fn set_secure_desktop(&self, secure_desktop: bool) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.secure_desktop = secure_desktop;
    }

    /// Hand the desktop to a human. Further AI dispatch is refused.
    pub fn takeover_by_human(&self) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.human_owns_control = true;
    }

    /// Return the desktop to AI control.
    pub fn release_human(&self) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.human_owns_control = false;
    }

    /// Make the next dispatch attempt fail with the given backend error.
    pub fn fail_next_input(&self, error: WindowsBackendError) {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.fail_next = Some(error);
    }

    /// Every event that reached the host layer, including ambiguous ones.
    pub fn events(&self) -> Vec<WindowsRecordedAction> {
        let state = self.state.lock().expect("mock Windows state poisoned");
        state.events.clone()
    }

    /// The number of dispatch attempts whose outcome was ambiguous.
    pub fn ambiguous_dispatch_count(&self) -> usize {
        let state = self.state.lock().expect("mock Windows state poisoned");
        state.ambiguous_dispatches
    }

    /// The number of adapter cancellation requests that reached the backend.
    pub fn cancel_requests(&self) -> usize {
        let state = self.state.lock().expect("mock Windows state poisoned");
        state.cancel_requests
    }

    fn required_permissions(action: &WindowsAction) -> Vec<WindowsPermission> {
        match action {
            WindowsAction::Click { .. }
            | WindowsAction::Drag { .. }
            | WindowsAction::Text(_)
            | WindowsAction::Key(_) => vec![
                WindowsPermission::InputInjection,
                WindowsPermission::IntegrityLevel,
            ],
        }
    }

    fn check_bounds(action: &WindowsAction) -> Result<(), WindowsBackendError> {
        let invalid = match action {
            WindowsAction::Click { x, y } => *x > MAX_COORDINATE || *y > MAX_COORDINATE,
            WindowsAction::Drag { x1, y1, x2, y2 } => [*x1, *y1, *x2, *y2]
                .into_iter()
                .any(|value| value > MAX_COORDINATE),
            WindowsAction::Text(text) | WindowsAction::Key(text) => text.len() > MAX_TEXT_BYTES,
        };
        if invalid {
            return Err(WindowsBackendError::InvalidInput);
        }
        Ok(())
    }
}

impl WindowsDesktopPort for MockWindowsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &WindowsAction) -> Result<(), WindowsBackendError> {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        if !state.connected {
            return Err(WindowsBackendError::NotConnected);
        }
        if state.human_owns_control {
            return Err(WindowsBackendError::HumanOwnsControl);
        }
        if state.secure_desktop {
            // The secure desktop is unreachable for every process. The backend
            // reports the boundary instead of escalating.
            return Err(WindowsBackendError::IntegrityLevelBlocked);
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
                    return Err(WindowsBackendError::PermissionDenied);
                }
                PermissionState::NotDetermined => {
                    return Err(WindowsBackendError::PermissionRequired);
                }
            }
        }
        Self::check_bounds(action)?;
        let recorded = match action {
            WindowsAction::Click { x, y } => WindowsRecordedAction::Click { x: *x, y: *y },
            WindowsAction::Drag { x1, y1, x2, y2 } => WindowsRecordedAction::Drag {
                x1: *x1,
                y1: *y1,
                x2: *x2,
                y2: *y2,
            },
            // The content is deliberately dropped after the permission check.
            WindowsAction::Text(_) => WindowsRecordedAction::Text,
            WindowsAction::Key(_) => WindowsRecordedAction::Key,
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

    fn cancel_and_confirm(&self) -> Result<(), WindowsBackendError> {
        let mut state = self.state.lock().expect("mock Windows state poisoned");
        state.cancel_requests += 1;
        Ok(())
    }

    fn permission_state(&self, permission: WindowsPermission) -> PermissionState {
        let state = self.state.lock().expect("mock Windows state poisoned");
        state
            .permissions
            .get(&permission)
            .copied()
            .unwrap_or(PermissionState::NotDetermined)
    }
}
