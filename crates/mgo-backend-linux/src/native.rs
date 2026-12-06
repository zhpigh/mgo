//! Native Linux desktop input port.
//!
//! The backend itself is pure orchestration. It validates the action payload,
//! asks a [`PermissionProber`] for the live X11 gate state, resolves the live
//! X11 screen geometry through a [`DisplayProvider`], and only then hands a
//! fully validated event to an [`EventInjector`]. Every dependency is
//! injectable so the fail-closed paths can be exercised deterministically
//! without a Linux host.
//!
//! [`NativeLinuxBackend::new`] wires the real dependencies on Linux (public
//! Xlib / XTest calls loaded at runtime, see `native_linux`) and a fail-closed
//! dependency set everywhere else. The non-Linux set reports `Unsupported`:
//! the API family is absent on that target, so `PlatformBlocked` (which would
//! mean the platform exists and forbids the operation) would be a false
//! statement.
//!
//! # Scope: input only
//!
//! This port injects input. It deliberately does **not** request a portal
//! session, open a PipeWire stream or connect to the AT-SPI bus: observation
//! and capture are a different capability and are not implemented here. The
//! portal, PipeWire and AT-SPI gates are reported `NotDetermined` by the
//! probe; they never unlock or block the input path.
//!
//! # Display servers
//!
//! X11 exposes `XTest` input injection, bounded by the X11 authorization
//! cookie. Wayland exposes no general input-injection protocol, so a Wayland
//! session is refused with `PlatformBlocked` before any event exists. The
//! backend never routes input through a mirror window or a private protocol
//! extension.
//!
//! # Coordinate space
//!
//! Device coordinates are **pixels of the default X11 screen**, with `(0, 0)`
//! at its top-left corner. The provider resolves the live screen size from
//! `XDisplayWidth` / `XDisplayHeight`; a coordinate outside the resolved bounds
//! is refused with `InvalidInput` and is never clamped.

use std::sync::Arc;

use crate::{
    capability::{CapabilityRow, LinuxPermission, PermissionState, capability_matrix},
    mock::{MAX_COORDINATE, MAX_TEXT_BYTES},
    port::{LinuxAction, LinuxBackendError, LinuxDesktopPort},
};

#[cfg(target_os = "linux")]
pub(crate) mod native_linux;

/// A point in X11 screen pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPoint {
    /// Screen horizontal pixel.
    pub x: i32,
    /// Screen vertical pixel.
    pub y: i32,
}

/// One resolved X11 screen geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayGeometry {
    /// The X11 screen number the geometry was read from.
    pub screen: i32,
    /// Screen width in pixels.
    pub width: u32,
    /// Screen height in pixels.
    pub height: u32,
}

impl DisplayGeometry {
    /// Convert one device pixel coordinate into an X11 screen pixel.
    ///
    /// Refuses a coordinate outside the resolved bounds with `InvalidInput`.
    /// It never clamps.
    pub fn point_for(&self, x: u32, y: u32) -> Result<DisplayPoint, LinuxBackendError> {
        if x > MAX_COORDINATE || y > MAX_COORDINATE {
            return Err(LinuxBackendError::InvalidInput);
        }
        if x >= self.width || y >= self.height {
            return Err(LinuxBackendError::InvalidInput);
        }
        Ok(DisplayPoint {
            x: i32::try_from(x).map_err(|_| LinuxBackendError::Unsupported)?,
            y: i32::try_from(y).map_err(|_| LinuxBackendError::Unsupported)?,
        })
    }
}

/// One named key that the native path is allowed to press.
///
/// The name table is deliberately closed: an unknown name is refused with
/// `InvalidInput` before any event is produced, never forwarded to the OS as
/// an arbitrary keycode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualKey {
    /// Stable lower-case name.
    pub name: &'static str,
    /// X11 keysym.
    pub keysym: u64,
}

const KEY_TABLE: &[VirtualKey] = &[
    VirtualKey {
        name: "return",
        keysym: 0xFF0D,
    },
    VirtualKey {
        name: "enter",
        keysym: 0xFF0D,
    },
    VirtualKey {
        name: "tab",
        keysym: 0xFF09,
    },
    VirtualKey {
        name: "space",
        keysym: 0x0020,
    },
    VirtualKey {
        name: "backspace",
        keysym: 0xFF08,
    },
    VirtualKey {
        name: "delete",
        keysym: 0xFFFF,
    },
    VirtualKey {
        name: "insert",
        keysym: 0xFF63,
    },
    VirtualKey {
        name: "escape",
        keysym: 0xFF1B,
    },
    VirtualKey {
        name: "esc",
        keysym: 0xFF1B,
    },
    VirtualKey {
        name: "left",
        keysym: 0xFF51,
    },
    VirtualKey {
        name: "up",
        keysym: 0xFF52,
    },
    VirtualKey {
        name: "right",
        keysym: 0xFF53,
    },
    VirtualKey {
        name: "down",
        keysym: 0xFF54,
    },
    VirtualKey {
        name: "home",
        keysym: 0xFF50,
    },
    VirtualKey {
        name: "end",
        keysym: 0xFF57,
    },
    VirtualKey {
        name: "pageup",
        keysym: 0xFF55,
    },
    VirtualKey {
        name: "pagedown",
        keysym: 0xFF56,
    },
    VirtualKey {
        name: "f1",
        keysym: 0xFFBE,
    },
    VirtualKey {
        name: "f2",
        keysym: 0xFFBF,
    },
    VirtualKey {
        name: "f3",
        keysym: 0xFFC0,
    },
    VirtualKey {
        name: "f4",
        keysym: 0xFFC1,
    },
    VirtualKey {
        name: "f5",
        keysym: 0xFFC2,
    },
    VirtualKey {
        name: "f6",
        keysym: 0xFFC3,
    },
    VirtualKey {
        name: "f7",
        keysym: 0xFFC4,
    },
    VirtualKey {
        name: "f8",
        keysym: 0xFFC5,
    },
    VirtualKey {
        name: "f9",
        keysym: 0xFFC6,
    },
    VirtualKey {
        name: "f10",
        keysym: 0xFFC7,
    },
    VirtualKey {
        name: "f11",
        keysym: 0xFFC8,
    },
    VirtualKey {
        name: "f12",
        keysym: 0xFFC9,
    },
];

/// Resolve a key name against the closed native key table.
///
/// The comparison ignores ASCII case and the separators `-`, `_` and space, so
/// `Page_Down`, `page down` and `pagedown` all name the same key.
pub fn key_for(name: &str) -> Option<VirtualKey> {
    let normalized: String = name
        .chars()
        .filter(|character| !matches!(character, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    KEY_TABLE.iter().copied().find(|key| key.name == normalized)
}

/// Read-only X11 gate probe.
pub trait PermissionProber: Send + Sync {
    /// Report the current state without opening a portal, starting a capture
    /// stream, injecting input or altering any permission.
    fn permission_state(&self, permission: LinuxPermission) -> PermissionState;
}

/// Live X11 screen geometry provider.
pub trait DisplayProvider: Send + Sync {
    /// Resolve the default X11 screen, or fail closed when no usable X11
    /// session exists.
    fn desktop_geometry(&self) -> Result<DisplayGeometry, LinuxBackendError>;
}

/// Event injection boundary.
///
/// Every method is called only after validation, permission probing and
/// geometry resolution succeeded. An `Err` from this boundary is ambiguous:
/// part of an event may already have crossed into the system, so the caller
/// maps it to `TransportFailure` rather than claiming a no-effect outcome.
pub trait EventInjector: Send + Sync {
    /// Deliver one pointer tap.
    fn tap(&self, point: DisplayPoint) -> Result<(), LinuxBackendError>;
    /// Deliver one pointer swipe.
    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), LinuxBackendError>;
    /// Deliver Unicode text.
    fn text(&self, text: &str) -> Result<(), LinuxBackendError>;
    /// Deliver one named key press.
    fn key(&self, key: VirtualKey) -> Result<(), LinuxBackendError>;
    /// Release any input this injector is holding and confirm it.
    ///
    /// `Ok(())` is an honest confirmation: either a held button/key was
    /// released and that was observed, or nothing was held. It is never a
    /// claim that a completed event was rolled back.
    fn release_held(&self) -> Result<(), LinuxBackendError>;
}

/// Native Linux backend.
///
/// It owns no authority state: no claim, epoch, lease, idempotency key, audit
/// record or peer identity. It is a platform I/O port only.
pub struct NativeLinuxBackend {
    prober: Arc<dyn PermissionProber>,
    display: Arc<dyn DisplayProvider>,
    injector: Arc<dyn EventInjector>,
}

impl std::fmt::Debug for NativeLinuxBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeLinuxBackend")
    }
}

impl NativeLinuxBackend {
    /// Bind the backend to explicit dependencies.
    ///
    /// The deterministic regressions use this to drive every fail-closed path
    /// with fake dependencies, so no Linux host is ever a test dependency.
    pub fn with_dependencies(
        prober: Arc<dyn PermissionProber>,
        display: Arc<dyn DisplayProvider>,
        injector: Arc<dyn EventInjector>,
    ) -> Self {
        Self {
            prober,
            display,
            injector,
        }
    }

    /// Create the production backend.
    ///
    /// On Linux this resolves the public Xlib / XTest dependencies at runtime.
    /// On every other target it binds the fail-closed `Unsupported` dependency
    /// set.
    pub fn new() -> Self {
        #[cfg(target_os = "linux")]
        {
            let (prober, display, injector) = native_linux::system_dependencies();
            Self::with_dependencies(prober, display, injector)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::with_dependencies(
                Arc::new(UnsupportedProber),
                Arc::new(UnsupportedDisplay),
                Arc::new(UnsupportedInjector),
            )
        }
    }

    /// Resolve the live X11 screen geometry through the bound provider.
    ///
    /// This is a diagnostic and verification surface: it is the same call that
    /// `execute` performs, without producing an event.
    pub fn desktop_geometry(&self) -> Result<DisplayGeometry, LinuxBackendError> {
        self.display.desktop_geometry()
    }
}

impl Default for NativeLinuxBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// The permissions every native input action is gated by.
///
/// This mirrors the deterministic mock and the capability matrix exactly:
/// X11 input injection requires the X11 authorization and the XTest gate. A
/// missing gate fails closed before any event is produced.
fn required_permissions(_action: &LinuxAction) -> &'static [LinuxPermission] {
    &[
        LinuxPermission::X11Authorization,
        LinuxPermission::X11InputInjection,
    ]
}

fn check_permissions(
    action: &LinuxAction,
    prober: &dyn PermissionProber,
) -> Result<(), LinuxBackendError> {
    for permission in required_permissions(action) {
        match prober.permission_state(*permission) {
            PermissionState::Granted => {}
            // XTest is the input API family. When it is absent or the extension
            // is missing, the capability is unsupported rather than merely
            // refused by a permission.
            PermissionState::Restricted if *permission == LinuxPermission::X11InputInjection => {
                return Err(LinuxBackendError::Unsupported);
            }
            PermissionState::Denied | PermissionState::Restricted => {
                return Err(LinuxBackendError::PermissionDenied);
            }
            PermissionState::NotDetermined => {
                return Err(LinuxBackendError::PermissionRequired);
            }
        }
    }
    Ok(())
}

/// One fully validated event, ready for the injector.
enum ValidatedAction {
    Tap(DisplayPoint),
    Swipe(DisplayPoint, DisplayPoint),
    Text(String),
    Key(VirtualKey),
}

fn validate_action(
    action: &LinuxAction,
    geometry: &DisplayGeometry,
) -> Result<ValidatedAction, LinuxBackendError> {
    match action {
        LinuxAction::Tap { x, y } => Ok(ValidatedAction::Tap(geometry.point_for(*x, *y)?)),
        LinuxAction::Swipe { x1, y1, x2, y2 } => Ok(ValidatedAction::Swipe(
            geometry.point_for(*x1, *y1)?,
            geometry.point_for(*x2, *y2)?,
        )),
        LinuxAction::Text(text) => {
            if text.is_empty() || text.len() > MAX_TEXT_BYTES {
                return Err(LinuxBackendError::InvalidInput);
            }
            Ok(ValidatedAction::Text(text.clone()))
        }
        LinuxAction::Key(key) => {
            if key.is_empty() || key.len() > MAX_TEXT_BYTES {
                return Err(LinuxBackendError::InvalidInput);
            }
            let named = key_for(key).ok_or(LinuxBackendError::InvalidInput)?;
            Ok(ValidatedAction::Key(named))
        }
    }
}

impl LinuxDesktopPort for NativeLinuxBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &LinuxAction) -> Result<(), LinuxBackendError> {
        // 1. A usable X11 session must exist. No X11 session means no target
        //    surface, and this is a known pre-dispatch failure. A Wayland
        //    session is refused here as `PlatformBlocked`.
        let geometry = self.display.desktop_geometry()?;
        // 2. Every declared gate must be granted. The probe never prompts and
        //    never injects.
        check_permissions(action, self.prober.as_ref())?;
        // 3. Validate the payload and map it onto the live screen. Every
        //    rejection here is known to happen before any event exists.
        let validated = validate_action(action, &geometry)?;
        // 4. From here on the event may cross the boundary. Any failure is
        //    ambiguous and must reach the authority runtime as
        //    `TransportFailure`, never as a no-effect claim.
        let dispatched = match &validated {
            ValidatedAction::Tap(point) => self.injector.tap(*point),
            ValidatedAction::Swipe(from, to) => self.injector.swipe(*from, *to),
            ValidatedAction::Text(text) => self.injector.text(text),
            ValidatedAction::Key(key) => self.injector.key(*key),
        };
        dispatched.map_err(|_| LinuxBackendError::TransportFailure)
    }

    fn cancel_and_confirm(&self) -> Result<(), LinuxBackendError> {
        self.injector.release_held()
    }

    fn permission_state(&self, permission: LinuxPermission) -> PermissionState {
        self.prober.permission_state(permission)
    }
}

/// Non-Linux fallback: the API family is absent, so every operation fails
/// closed as `Unsupported` (a known pre-dispatch failure).
#[cfg(not(target_os = "linux"))]
struct UnsupportedProber;

#[cfg(not(target_os = "linux"))]
impl PermissionProber for UnsupportedProber {
    fn permission_state(&self, _permission: LinuxPermission) -> PermissionState {
        // The state cannot be determined off Linux. Do not guess `Granted`.
        PermissionState::NotDetermined
    }
}

#[cfg(not(target_os = "linux"))]
struct UnsupportedDisplay;

#[cfg(not(target_os = "linux"))]
impl DisplayProvider for UnsupportedDisplay {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }
}

#[cfg(not(target_os = "linux"))]
struct UnsupportedInjector;

#[cfg(not(target_os = "linux"))]
impl EventInjector for UnsupportedInjector {
    fn tap(&self, _point: DisplayPoint) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }

    fn swipe(&self, _from: DisplayPoint, _to: DisplayPoint) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }

    fn text(&self, _text: &str) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }

    fn key(&self, _key: VirtualKey) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }

    fn release_held(&self) -> Result<(), LinuxBackendError> {
        Err(LinuxBackendError::Unsupported)
    }
}
