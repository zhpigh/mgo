//! Deterministic Linux desktop backend.
//!
//! The mock never touches the real desktop. It makes the Linux gate boundary
//! explicit and observable: the display server decides which gates exist at
//! all, the portal and AT-SPI gates are separate from the X11 authorization,
//! and a Wayland session has no input injection path at all.

use std::{collections::BTreeMap, sync::Mutex};

use crate::{
    capability::{
        CapabilityRow, LinuxDisplayServer, LinuxPermission, PermissionState, capability_matrix,
    },
    port::{LinuxAction, LinuxBackendError, LinuxDesktopPort},
};

/// Upper bound for a physical desktop coordinate.
pub const MAX_COORDINATE: u32 = 100_000;
/// Upper bound for an injected text or key payload.
pub const MAX_TEXT_BYTES: usize = 4096;

/// One Linux event that reached the host layer.
///
/// Text and key content is discarded: only the event kind is retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxRecordedAction {
    /// A pointer tap.
    Tap { x: u32, y: u32 },
    /// A pointer swipe.
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    /// Unicode text injection, content discarded.
    Text,
    /// A named key press, content discarded.
    Key,
}

/// Deterministic Linux backend used by the deterministic regressions.
#[derive(Debug)]
pub struct MockLinuxBackend {
    state: Mutex<MockState>,
}

#[derive(Debug)]
struct MockState {
    display_server: LinuxDisplayServer,
    connected: bool,
    permissions: BTreeMap<LinuxPermission, PermissionState>,
    human_owns_control: bool,
    events: Vec<LinuxRecordedAction>,
    ambiguous_dispatches: usize,
    cancel_requests: usize,
    fail_next: Option<LinuxBackendError>,
}

impl Default for MockLinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockLinuxBackend {
    /// A disconnected backend whose gates are all undetermined.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(MockState {
                display_server: LinuxDisplayServer::X11,
                connected: false,
                permissions: BTreeMap::from([
                    (
                        LinuxPermission::PortalSession,
                        PermissionState::NotDetermined,
                    ),
                    (
                        LinuxPermission::ScreenCapture,
                        PermissionState::NotDetermined,
                    ),
                    (
                        LinuxPermission::Accessibility,
                        PermissionState::NotDetermined,
                    ),
                    (
                        LinuxPermission::X11Authorization,
                        PermissionState::NotDetermined,
                    ),
                    (
                        LinuxPermission::X11InputInjection,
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

    /// A connected X11 session whose input gates are satisfied.
    ///
    /// The portal, PipeWire and AT-SPI gates stay undetermined because input
    /// does not depend on them; observation does.
    pub fn granted_session() -> Self {
        let backend = Self::new();
        backend.set_display_server(LinuxDisplayServer::X11);
        backend.set_permission(LinuxPermission::X11Authorization, PermissionState::Granted);
        backend.set_permission(LinuxPermission::X11InputInjection, PermissionState::Granted);
        backend.set_connected(true);
        backend
    }

    /// A connected Wayland session whose portal gates are satisfied.
    ///
    /// No input injection gate exists on Wayland, so no input can be granted.
    pub fn granted_wayland_session() -> Self {
        let backend = Self::new();
        backend.set_display_server(LinuxDisplayServer::Wayland);
        backend.set_permission(LinuxPermission::PortalSession, PermissionState::Granted);
        backend.set_permission(LinuxPermission::ScreenCapture, PermissionState::Granted);
        backend.set_connected(true);
        backend
    }

    /// The display server that owns this mock session.
    pub fn display_server(&self) -> LinuxDisplayServer {
        let state = self.state.lock().expect("mock Linux state poisoned");
        state.display_server
    }

    /// Select the display server that owns this mock session.
    pub fn set_display_server(&self, display_server: LinuxDisplayServer) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.display_server = display_server;
    }

    /// Connect or disconnect the mock desktop session.
    pub fn set_connected(&self, connected: bool) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.connected = connected;
    }

    /// Set one explicit Linux gate state.
    pub fn set_permission(&self, permission: LinuxPermission, value: PermissionState) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.permissions.insert(permission, value);
    }

    /// Grant one Linux gate.
    pub fn grant(&self, permission: LinuxPermission) {
        self.set_permission(permission, PermissionState::Granted);
    }

    /// Deny one Linux gate.
    pub fn deny(&self, permission: LinuxPermission) {
        self.set_permission(permission, PermissionState::Denied);
    }

    /// Hand the desktop to a human. Further AI dispatch is refused.
    pub fn takeover_by_human(&self) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.human_owns_control = true;
    }

    /// Return the desktop to AI control.
    pub fn release_human(&self) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.human_owns_control = false;
    }

    /// Make the next dispatch attempt fail with the given backend error.
    pub fn fail_next_input(&self, error: LinuxBackendError) {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.fail_next = Some(error);
    }

    /// Every event that reached the host layer, including ambiguous ones.
    pub fn events(&self) -> Vec<LinuxRecordedAction> {
        let state = self.state.lock().expect("mock Linux state poisoned");
        state.events.clone()
    }

    /// The number of dispatch attempts whose outcome was ambiguous.
    pub fn ambiguous_dispatch_count(&self) -> usize {
        let state = self.state.lock().expect("mock Linux state poisoned");
        state.ambiguous_dispatches
    }

    /// The number of adapter cancellation requests that reached the backend.
    pub fn cancel_requests(&self) -> usize {
        let state = self.state.lock().expect("mock Linux state poisoned");
        state.cancel_requests
    }

    fn required_permissions() -> Vec<LinuxPermission> {
        vec![
            LinuxPermission::X11Authorization,
            LinuxPermission::X11InputInjection,
        ]
    }

    fn check_bounds(action: &LinuxAction) -> Result<(), LinuxBackendError> {
        let invalid = match action {
            LinuxAction::Tap { x, y } => *x > MAX_COORDINATE || *y > MAX_COORDINATE,
            LinuxAction::Swipe { x1, y1, x2, y2 } => [*x1, *y1, *x2, *y2]
                .into_iter()
                .any(|value| value > MAX_COORDINATE),
            LinuxAction::Text(text) | LinuxAction::Key(text) => text.len() > MAX_TEXT_BYTES,
        };
        if invalid {
            return Err(LinuxBackendError::InvalidInput);
        }
        Ok(())
    }
}

impl LinuxDesktopPort for MockLinuxBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &LinuxAction) -> Result<(), LinuxBackendError> {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        if !state.connected {
            return Err(LinuxBackendError::NotConnected);
        }
        if state.human_owns_control {
            return Err(LinuxBackendError::HumanOwnsControl);
        }
        if !state.display_server.supports_input_injection() {
            // Wayland has no general input injection protocol. The backend
            // reports the boundary instead of routing input through a mirror
            // window or a private protocol extension.
            return Err(LinuxBackendError::PlatformBlocked);
        }
        for permission in Self::required_permissions() {
            match state
                .permissions
                .get(&permission)
                .copied()
                .unwrap_or(PermissionState::NotDetermined)
            {
                PermissionState::Granted => {}
                PermissionState::Denied | PermissionState::Restricted => {
                    return Err(LinuxBackendError::PermissionDenied);
                }
                PermissionState::NotDetermined => {
                    return Err(LinuxBackendError::PermissionRequired);
                }
            }
        }
        Self::check_bounds(action)?;
        let recorded = match action {
            LinuxAction::Tap { x, y } => LinuxRecordedAction::Tap { x: *x, y: *y },
            LinuxAction::Swipe { x1, y1, x2, y2 } => LinuxRecordedAction::Swipe {
                x1: *x1,
                y1: *y1,
                x2: *x2,
                y2: *y2,
            },
            // The content is deliberately dropped after the permission check.
            LinuxAction::Text(_) => LinuxRecordedAction::Text,
            LinuxAction::Key(_) => LinuxRecordedAction::Key,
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

    fn cancel_and_confirm(&self) -> Result<(), LinuxBackendError> {
        let mut state = self.state.lock().expect("mock Linux state poisoned");
        state.cancel_requests += 1;
        Ok(())
    }

    fn permission_state(&self, permission: LinuxPermission) -> PermissionState {
        let state = self.state.lock().expect("mock Linux state poisoned");
        state
            .permissions
            .get(&permission)
            .copied()
            .unwrap_or(PermissionState::NotDetermined)
    }
}
