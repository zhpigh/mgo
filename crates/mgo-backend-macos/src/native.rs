//! Native macOS desktop input port.
//!
//! The backend itself is pure orchestration. It validates the action payload,
//! asks a [`PermissionProber`] for the live TCC state, resolves the live main
//! display through a [`DisplayProvider`], and only then hands a fully
//! validated event to an [`EventInjector`]. Every dependency is injectable so
//! the fail-closed paths can be exercised deterministically without any TCC
//! grant, on Linux and on macOS alike.
//!
//! [`NativeMacOsBackend::new`] wires the real dependencies on macOS (public
//! CoreGraphics / ApplicationServices / IOHID calls, see `native_macos`) and a
//! fail-closed dependency set everywhere else. The non-macOS set reports
//! `Unsupported`: the API family is absent on that target, so
//! `PlatformBlocked` (which would mean the platform exists and forbids the
//! operation) would be a false statement.
//!
//! # Coordinate space
//!
//! Device coordinates are **physical pixels of the main display**, with
//! `(0, 0)` at the main display's top-left corner. The provider resolves the
//! live display bounds (points), the backing scale and the exact pixel size;
//! the backend converts a pixel coordinate to a global CoreGraphics point at
//! the pixel centre:
//!
//! ```text
//! point = display_origin + (pixel + 0.5) / scale
//! ```
//!
//! Only the main display is targeted. A coordinate that lies on a secondary
//! display, or beyond the main display, is refused with `InvalidInput`; it is
//! never clamped, because clamping would turn a targeting bug into a click on
//! the wrong thing.

use std::sync::Arc;

use crate::{
    capability::{CapabilityRow, MacOsPermission, PermissionState, capability_matrix},
    mock::{MAX_COORDINATE, MAX_TEXT_BYTES},
    port::{MacOsAction, MacOsBackendError, MacOsDesktopPort},
};

#[cfg(target_os = "macos")]
pub(crate) mod native_macos;

/// A point in the global CoreGraphics display coordinate space (logical
/// points, not pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayPoint {
    /// Global horizontal point.
    pub x: f64,
    /// Global vertical point.
    pub y: f64,
}

/// One resolved display geometry.
///
/// `origin_*`, `width_points` and `height_points` come from
/// `CGDisplayBounds`; `pixel_width`, `pixel_height` and `scale` come from the
/// display's pixel dimensions. `scale` is `pixel_width / width_points`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayGeometry {
    /// The `CGDirectDisplayID` the geometry was read from.
    pub display_id: u32,
    /// Global point origin of the main display.
    pub origin_x: f64,
    /// Global point origin of the main display.
    pub origin_y: f64,
    /// Main display width in logical points.
    pub width_points: f64,
    /// Main display height in logical points.
    pub height_points: f64,
    /// Main display width in physical pixels.
    pub pixel_width: u32,
    /// Main display height in physical pixels.
    pub pixel_height: u32,
    /// Backing scale (`pixels / points`).
    pub scale: f64,
}

impl DisplayGeometry {
    /// Convert one main-display pixel coordinate into a global point.
    ///
    /// Refuses a coordinate outside the resolved pixel bounds with
    /// `InvalidInput`. It never clamps.
    pub fn point_for(&self, x: u32, y: u32) -> Result<DisplayPoint, MacOsBackendError> {
        if x > MAX_COORDINATE || y > MAX_COORDINATE {
            return Err(MacOsBackendError::InvalidInput);
        }
        if x >= self.pixel_width || y >= self.pixel_height {
            return Err(MacOsBackendError::InvalidInput);
        }
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(MacOsBackendError::Unsupported);
        }
        Ok(DisplayPoint {
            x: self.origin_x + (f64::from(x) + 0.5) / self.scale,
            y: self.origin_y + (f64::from(y) + 0.5) / self.scale,
        })
    }
}

/// One named key that the native path is allowed to press.
///
/// The name table is deliberately closed: an unknown name is refused with
/// `InvalidInput` before any event is produced, never forwarded to the OS as
/// an arbitrary virtual key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualKey {
    /// Stable lower-case name.
    pub name: &'static str,
    /// macOS virtual key code.
    pub keycode: u16,
}

const KEY_TABLE: &[VirtualKey] = &[
    VirtualKey {
        name: "return",
        keycode: 36,
    },
    VirtualKey {
        name: "enter",
        keycode: 36,
    },
    VirtualKey {
        name: "tab",
        keycode: 48,
    },
    VirtualKey {
        name: "space",
        keycode: 49,
    },
    VirtualKey {
        name: "delete",
        keycode: 51,
    },
    VirtualKey {
        name: "backspace",
        keycode: 51,
    },
    VirtualKey {
        name: "forwarddelete",
        keycode: 117,
    },
    VirtualKey {
        name: "escape",
        keycode: 53,
    },
    VirtualKey {
        name: "esc",
        keycode: 53,
    },
    VirtualKey {
        name: "left",
        keycode: 123,
    },
    VirtualKey {
        name: "right",
        keycode: 124,
    },
    VirtualKey {
        name: "down",
        keycode: 125,
    },
    VirtualKey {
        name: "up",
        keycode: 126,
    },
    VirtualKey {
        name: "home",
        keycode: 115,
    },
    VirtualKey {
        name: "end",
        keycode: 119,
    },
    VirtualKey {
        name: "pageup",
        keycode: 116,
    },
    VirtualKey {
        name: "pagedown",
        keycode: 121,
    },
    VirtualKey {
        name: "f1",
        keycode: 122,
    },
    VirtualKey {
        name: "f2",
        keycode: 120,
    },
    VirtualKey {
        name: "f3",
        keycode: 99,
    },
    VirtualKey {
        name: "f4",
        keycode: 118,
    },
    VirtualKey {
        name: "f5",
        keycode: 96,
    },
    VirtualKey {
        name: "f6",
        keycode: 97,
    },
    VirtualKey {
        name: "f7",
        keycode: 98,
    },
    VirtualKey {
        name: "f8",
        keycode: 100,
    },
    VirtualKey {
        name: "f9",
        keycode: 101,
    },
    VirtualKey {
        name: "f10",
        keycode: 109,
    },
    VirtualKey {
        name: "f11",
        keycode: 103,
    },
    VirtualKey {
        name: "f12",
        keycode: 111,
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

/// Read-only TCC state probe.
pub trait PermissionProber: Send + Sync {
    /// Report the current state without requesting, prompting for, or
    /// altering the permission.
    fn permission_state(&self, permission: MacOsPermission) -> PermissionState;
}

/// Live display geometry provider.
pub trait DisplayProvider: Send + Sync {
    /// Resolve the main display, or fail closed when no usable GUI display is
    /// connected.
    fn main_display(&self) -> Result<DisplayGeometry, MacOsBackendError>;
}

/// Event injection boundary.
///
/// Every method is called only after validation, permission probing and
/// geometry resolution succeeded. An `Err` from this boundary is ambiguous:
/// part of an event may already have crossed into the system, so the caller
/// maps it to `TransportFailure` rather than claiming a no-effect outcome.
pub trait EventInjector: Send + Sync {
    /// Deliver one pointer click.
    fn tap(&self, point: DisplayPoint) -> Result<(), MacOsBackendError>;
    /// Deliver one pointer drag.
    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), MacOsBackendError>;
    /// Deliver Unicode text.
    fn text(&self, text: &str) -> Result<(), MacOsBackendError>;
    /// Deliver one named key press.
    fn key(&self, key: VirtualKey) -> Result<(), MacOsBackendError>;
    /// Release any input this injector is holding and confirm it.
    ///
    /// `Ok(())` is an honest confirmation: either a held button/key was
    /// released and that was observed, or nothing was held. It is never a
    /// claim that a completed event was rolled back.
    fn release_held(&self) -> Result<(), MacOsBackendError>;
}

/// Native macOS backend.
///
/// It owns no authority state: no claim, epoch, lease, idempotency key, audit
/// record or peer identity. It is a platform I/O port only.
pub struct NativeMacOsBackend {
    prober: Arc<dyn PermissionProber>,
    display: Arc<dyn DisplayProvider>,
    injector: Arc<dyn EventInjector>,
}

impl std::fmt::Debug for NativeMacOsBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeMacOsBackend")
    }
}

impl NativeMacOsBackend {
    /// Bind the backend to explicit dependencies.
    ///
    /// The deterministic regressions use this to drive every fail-closed path
    /// with fake dependencies, so no TCC grant is ever a test dependency.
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
    /// On macOS this resolves the public CoreGraphics / ApplicationServices /
    /// IOHID dependencies. On every other target it binds the fail-closed
    /// `Unsupported` dependency set.
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        {
            let (prober, display, injector) = native_macos::system_dependencies();
            Self::with_dependencies(prober, display, injector)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::with_dependencies(
                Arc::new(UnsupportedProber),
                Arc::new(UnsupportedDisplay),
                Arc::new(UnsupportedInjector),
            )
        }
    }

    /// Resolve the live main display geometry through the bound provider.
    ///
    /// This is a diagnostic and verification surface: it is the same call that
    /// `execute` performs, without producing an event.
    pub fn display_geometry(&self) -> Result<DisplayGeometry, MacOsBackendError> {
        self.display.main_display()
    }
}

impl Default for NativeMacOsBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// The permissions every native input action is gated by.
///
/// This mirrors the deterministic mock and the capability matrix exactly:
/// posting events requires Accessibility, and the declared controller gate
/// also requires Input Monitoring. A missing gate fails closed before any
/// event is produced.
fn required_permissions(_action: &MacOsAction) -> &'static [MacOsPermission] {
    &[
        MacOsPermission::Accessibility,
        MacOsPermission::InputMonitoring,
    ]
}

fn check_permissions(
    action: &MacOsAction,
    prober: &dyn PermissionProber,
) -> Result<(), MacOsBackendError> {
    for permission in required_permissions(action) {
        match prober.permission_state(*permission) {
            PermissionState::Granted => {}
            PermissionState::Denied | PermissionState::Restricted => {
                return Err(MacOsBackendError::PermissionDenied);
            }
            PermissionState::NotDetermined => {
                return Err(MacOsBackendError::PermissionRequired);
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
    action: &MacOsAction,
    geometry: &DisplayGeometry,
) -> Result<ValidatedAction, MacOsBackendError> {
    match action {
        MacOsAction::Tap { x, y } => Ok(ValidatedAction::Tap(geometry.point_for(*x, *y)?)),
        MacOsAction::Swipe { x1, y1, x2, y2 } => Ok(ValidatedAction::Swipe(
            geometry.point_for(*x1, *y1)?,
            geometry.point_for(*x2, *y2)?,
        )),
        MacOsAction::Text(text) => {
            if text.is_empty() || text.len() > MAX_TEXT_BYTES {
                return Err(MacOsBackendError::InvalidInput);
            }
            Ok(ValidatedAction::Text(text.clone()))
        }
        MacOsAction::Key(key) => {
            if key.is_empty() || key.len() > MAX_TEXT_BYTES {
                return Err(MacOsBackendError::InvalidInput);
            }
            let named = key_for(key).ok_or(MacOsBackendError::InvalidInput)?;
            Ok(ValidatedAction::Key(named))
        }
    }
}

impl MacOsDesktopPort for NativeMacOsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &MacOsAction) -> Result<(), MacOsBackendError> {
        // 1. A GUI display must exist. No display means no target surface, and
        //    this is a known pre-dispatch failure.
        let geometry = self.display.main_display()?;
        // 2. Every declared gate must be granted. The probe never prompts.
        check_permissions(action, self.prober.as_ref())?;
        // 3. Validate the payload and map it onto the live display. Every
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
        dispatched.map_err(|_| MacOsBackendError::TransportFailure)
    }

    fn cancel_and_confirm(&self) -> Result<(), MacOsBackendError> {
        self.injector.release_held()
    }

    fn permission_state(&self, permission: MacOsPermission) -> PermissionState {
        self.prober.permission_state(permission)
    }
}

/// Non-macOS fallback: the API family is absent, so every operation fails
/// closed as `Unsupported` (a known pre-dispatch failure).
#[cfg(not(target_os = "macos"))]
struct UnsupportedProber;

#[cfg(not(target_os = "macos"))]
impl PermissionProber for UnsupportedProber {
    fn permission_state(&self, _permission: MacOsPermission) -> PermissionState {
        // The state cannot be determined off macOS. Do not guess `Granted`.
        PermissionState::NotDetermined
    }
}

#[cfg(not(target_os = "macos"))]
struct UnsupportedDisplay;

#[cfg(not(target_os = "macos"))]
impl DisplayProvider for UnsupportedDisplay {
    fn main_display(&self) -> Result<DisplayGeometry, MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }
}

#[cfg(not(target_os = "macos"))]
struct UnsupportedInjector;

#[cfg(not(target_os = "macos"))]
impl EventInjector for UnsupportedInjector {
    fn tap(&self, _point: DisplayPoint) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }

    fn swipe(&self, _from: DisplayPoint, _to: DisplayPoint) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }

    fn text(&self, _text: &str) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }

    fn key(&self, _key: VirtualKey) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }

    fn release_held(&self) -> Result<(), MacOsBackendError> {
        Err(MacOsBackendError::Unsupported)
    }
}
