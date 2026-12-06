//! Native Windows desktop input port.
//!
//! The backend itself is pure orchestration. It validates the action payload,
//! asks a [`PermissionProber`] for the live Windows gate state, resolves the
//! live interactive desktop geometry through a [`DisplayProvider`], and only
//! then hands a fully validated event to an [`EventInjector`]. Every
//! dependency is injectable so the fail-closed paths can be exercised
//! deterministically without a Windows host and without any elevation.
//!
//! [`NativeWindowsBackend::new`] wires the real dependencies on Windows
//! (public `user32` / `kernel32` calls, see `native_windows`) and a
//! fail-closed dependency set everywhere else. The non-Windows set reports
//! `Unsupported`: the API family is absent on that target, so
//! `PlatformBlocked` (which would mean the platform exists and forbids the
//! operation) would be a false statement.
//!
//! # What this path never does
//!
//! It never elevates, never crosses an integrity boundary and never touches
//! the secure desktop. The permission probe is read-only: it reports the
//! process window station, the current input desktop name and the process
//! token integrity level, and it never calls an API that changes any of them.
//! When the input desktop is not the interactive `Default` desktop, the
//! integrity gate is reported `Restricted` and the backend refuses before any
//! event exists.
//!
//! # Coordinate space
//!
//! Device coordinates are **physical pixels of the interactive virtual
//! desktop**, with `(0, 0)` at the primary display's top-left corner. The
//! provider resolves the live virtual-desktop origin and size from
//! `GetSystemMetrics`; the backend converts a device pixel to an absolute
//! desktop pixel:
//!
//! ```text
//! point = virtual_origin + pixel
//! ```
//!
//! A coordinate outside the resolved bounds is refused with `InvalidInput`; it
//! is never clamped, because clamping would turn a targeting bug into a click
//! on the wrong thing.

use std::sync::Arc;

use crate::{
    capability::{CapabilityRow, PermissionState, WindowsPermission, capability_matrix},
    mock::{MAX_COORDINATE, MAX_TEXT_BYTES},
    port::{WindowsAction, WindowsBackendError, WindowsDesktopPort},
};

#[cfg(target_os = "windows")]
pub(crate) mod native_windows;

/// A point in the absolute virtual-desktop pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPoint {
    /// Absolute horizontal pixel.
    pub x: i32,
    /// Absolute vertical pixel.
    pub y: i32,
}

/// One resolved interactive-desktop geometry.
///
/// `origin_*`, `width` and `height` come from the live virtual-screen metrics.
/// Only the interactive desktop is targeted; the secure desktop is never a
/// valid geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayGeometry {
    /// Virtual-desktop origin in absolute pixels.
    pub origin_x: i32,
    /// Virtual-desktop origin in absolute pixels.
    pub origin_y: i32,
    /// Virtual-desktop width in physical pixels.
    pub width: u32,
    /// Virtual-desktop height in physical pixels.
    pub height: u32,
}

impl DisplayGeometry {
    /// Convert one device pixel coordinate into an absolute desktop pixel.
    ///
    /// Refuses a coordinate outside the resolved bounds with `InvalidInput`.
    /// It never clamps.
    pub fn point_for(&self, x: u32, y: u32) -> Result<DisplayPoint, WindowsBackendError> {
        if x > MAX_COORDINATE || y > MAX_COORDINATE {
            return Err(WindowsBackendError::InvalidInput);
        }
        if x >= self.width || y >= self.height {
            return Err(WindowsBackendError::InvalidInput);
        }
        let absolute_x = i64::from(self.origin_x) + i64::from(x);
        let absolute_y = i64::from(self.origin_y) + i64::from(y);
        Ok(DisplayPoint {
            x: i32::try_from(absolute_x).map_err(|_| WindowsBackendError::Unsupported)?,
            y: i32::try_from(absolute_y).map_err(|_| WindowsBackendError::Unsupported)?,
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
    /// Windows virtual-key code.
    pub virtual_key: u16,
    /// Whether the key is an extended key (`KEYEVENTF_EXTENDEDKEY`).
    pub extended: bool,
}

const KEY_TABLE: &[VirtualKey] = &[
    VirtualKey {
        name: "return",
        virtual_key: 0x0D,
        extended: false,
    },
    VirtualKey {
        name: "enter",
        virtual_key: 0x0D,
        extended: false,
    },
    VirtualKey {
        name: "tab",
        virtual_key: 0x09,
        extended: false,
    },
    VirtualKey {
        name: "space",
        virtual_key: 0x20,
        extended: false,
    },
    VirtualKey {
        name: "delete",
        virtual_key: 0x2E,
        extended: true,
    },
    VirtualKey {
        name: "backspace",
        virtual_key: 0x08,
        extended: false,
    },
    VirtualKey {
        name: "insert",
        virtual_key: 0x2D,
        extended: true,
    },
    VirtualKey {
        name: "escape",
        virtual_key: 0x1B,
        extended: false,
    },
    VirtualKey {
        name: "esc",
        virtual_key: 0x1B,
        extended: false,
    },
    VirtualKey {
        name: "left",
        virtual_key: 0x25,
        extended: true,
    },
    VirtualKey {
        name: "right",
        virtual_key: 0x27,
        extended: true,
    },
    VirtualKey {
        name: "down",
        virtual_key: 0x28,
        extended: true,
    },
    VirtualKey {
        name: "up",
        virtual_key: 0x26,
        extended: true,
    },
    VirtualKey {
        name: "home",
        virtual_key: 0x24,
        extended: true,
    },
    VirtualKey {
        name: "end",
        virtual_key: 0x23,
        extended: true,
    },
    VirtualKey {
        name: "pageup",
        virtual_key: 0x21,
        extended: true,
    },
    VirtualKey {
        name: "pagedown",
        virtual_key: 0x22,
        extended: true,
    },
    VirtualKey {
        name: "f1",
        virtual_key: 0x70,
        extended: false,
    },
    VirtualKey {
        name: "f2",
        virtual_key: 0x71,
        extended: false,
    },
    VirtualKey {
        name: "f3",
        virtual_key: 0x72,
        extended: false,
    },
    VirtualKey {
        name: "f4",
        virtual_key: 0x73,
        extended: false,
    },
    VirtualKey {
        name: "f5",
        virtual_key: 0x74,
        extended: false,
    },
    VirtualKey {
        name: "f6",
        virtual_key: 0x75,
        extended: false,
    },
    VirtualKey {
        name: "f7",
        virtual_key: 0x76,
        extended: false,
    },
    VirtualKey {
        name: "f8",
        virtual_key: 0x77,
        extended: false,
    },
    VirtualKey {
        name: "f9",
        virtual_key: 0x78,
        extended: false,
    },
    VirtualKey {
        name: "f10",
        virtual_key: 0x79,
        extended: false,
    },
    VirtualKey {
        name: "f11",
        virtual_key: 0x7A,
        extended: false,
    },
    VirtualKey {
        name: "f12",
        virtual_key: 0x7B,
        extended: false,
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

/// Read-only Windows gate probe.
pub trait PermissionProber: Send + Sync {
    /// Report the current state without elevating, prompting, switching the
    /// input desktop or altering any permission.
    fn permission_state(&self, permission: WindowsPermission) -> PermissionState;
}

/// Live interactive-desktop geometry provider.
pub trait DisplayProvider: Send + Sync {
    /// Resolve the interactive desktop, or fail closed when no usable
    /// interactive desktop is attached.
    fn desktop_geometry(&self) -> Result<DisplayGeometry, WindowsBackendError>;
}

/// Event injection boundary.
///
/// Every method is called only after validation, permission probing and
/// geometry resolution succeeded. An `Err` from this boundary is ambiguous:
/// part of an event may already have crossed into the system, so the caller
/// maps it to `TransportFailure` rather than claiming a no-effect outcome.
pub trait EventInjector: Send + Sync {
    /// Deliver one pointer click.
    fn click(&self, point: DisplayPoint) -> Result<(), WindowsBackendError>;
    /// Deliver one pointer drag.
    fn drag(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), WindowsBackendError>;
    /// Deliver Unicode text.
    fn text(&self, text: &str) -> Result<(), WindowsBackendError>;
    /// Deliver one named key press.
    fn key(&self, key: VirtualKey) -> Result<(), WindowsBackendError>;
    /// Release any input this injector is holding and confirm it.
    ///
    /// `Ok(())` is an honest confirmation: either a held button/key was
    /// released and that was observed, or nothing was held. It is never a
    /// claim that a completed event was rolled back.
    fn release_held(&self) -> Result<(), WindowsBackendError>;
}

/// Native Windows backend.
///
/// It owns no authority state: no claim, epoch, lease, idempotency key, audit
/// record or peer identity. It is a platform I/O port only.
pub struct NativeWindowsBackend {
    prober: Arc<dyn PermissionProber>,
    display: Arc<dyn DisplayProvider>,
    injector: Arc<dyn EventInjector>,
}

impl std::fmt::Debug for NativeWindowsBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NativeWindowsBackend")
    }
}

impl NativeWindowsBackend {
    /// Bind the backend to explicit dependencies.
    ///
    /// The deterministic regressions use this to drive every fail-closed path
    /// with fake dependencies, so no Windows host is ever a test dependency.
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
    /// On Windows this resolves the public `user32` / `kernel32` dependencies.
    /// On every other target it binds the fail-closed `Unsupported`
    /// dependency set.
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            let (prober, display, injector) = native_windows::system_dependencies();
            Self::with_dependencies(prober, display, injector)
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self::with_dependencies(
                Arc::new(UnsupportedProber),
                Arc::new(UnsupportedDisplay),
                Arc::new(UnsupportedInjector),
            )
        }
    }

    /// Resolve the live interactive-desktop geometry through the bound
    /// provider.
    ///
    /// This is a diagnostic and verification surface: it is the same call that
    /// `execute` performs, without producing an event.
    pub fn desktop_geometry(&self) -> Result<DisplayGeometry, WindowsBackendError> {
        self.display.desktop_geometry()
    }
}

impl Default for NativeWindowsBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// The permissions every native input action is gated by.
///
/// This mirrors the deterministic mock and the capability matrix exactly:
/// posting events requires the input-injection gate, and the declared
/// controller gate also requires the integrity-level gate. A missing gate
/// fails closed before any event is produced.
fn required_permissions(_action: &WindowsAction) -> &'static [WindowsPermission] {
    &[
        WindowsPermission::InputInjection,
        WindowsPermission::IntegrityLevel,
    ]
}

fn check_permissions(
    action: &WindowsAction,
    prober: &dyn PermissionProber,
) -> Result<(), WindowsBackendError> {
    for permission in required_permissions(action) {
        match prober.permission_state(*permission) {
            PermissionState::Granted => {}
            // A restricted integrity gate is the higher-integrity / secure
            // desktop boundary. Report it specifically instead of folding it
            // into a generic denial; the backend never elevates to satisfy it.
            PermissionState::Restricted if *permission == WindowsPermission::IntegrityLevel => {
                return Err(WindowsBackendError::IntegrityLevelBlocked);
            }
            PermissionState::Denied | PermissionState::Restricted => {
                return Err(WindowsBackendError::PermissionDenied);
            }
            PermissionState::NotDetermined => {
                return Err(WindowsBackendError::PermissionRequired);
            }
        }
    }
    Ok(())
}

/// One fully validated event, ready for the injector.
enum ValidatedAction {
    Click(DisplayPoint),
    Drag(DisplayPoint, DisplayPoint),
    Text(String),
    Key(VirtualKey),
}

fn validate_action(
    action: &WindowsAction,
    geometry: &DisplayGeometry,
) -> Result<ValidatedAction, WindowsBackendError> {
    match action {
        WindowsAction::Click { x, y } => Ok(ValidatedAction::Click(geometry.point_for(*x, *y)?)),
        WindowsAction::Drag { x1, y1, x2, y2 } => Ok(ValidatedAction::Drag(
            geometry.point_for(*x1, *y1)?,
            geometry.point_for(*x2, *y2)?,
        )),
        WindowsAction::Text(text) => {
            if text.is_empty() || text.len() > MAX_TEXT_BYTES {
                return Err(WindowsBackendError::InvalidInput);
            }
            Ok(ValidatedAction::Text(text.clone()))
        }
        WindowsAction::Key(key) => {
            if key.is_empty() || key.len() > MAX_TEXT_BYTES {
                return Err(WindowsBackendError::InvalidInput);
            }
            let named = key_for(key).ok_or(WindowsBackendError::InvalidInput)?;
            Ok(ValidatedAction::Key(named))
        }
    }
}

impl WindowsDesktopPort for NativeWindowsBackend {
    fn capabilities(&self) -> &'static [CapabilityRow] {
        capability_matrix()
    }

    fn execute(&self, action: &WindowsAction) -> Result<(), WindowsBackendError> {
        // 1. An interactive desktop must exist. No desktop means no target
        //    surface, and this is a known pre-dispatch failure.
        let geometry = self.display.desktop_geometry()?;
        // 2. Every declared gate must be granted. The probe never elevates and
        //    never touches the secure desktop.
        check_permissions(action, self.prober.as_ref())?;
        // 3. Validate the payload and map it onto the live desktop. Every
        //    rejection here is known to happen before any event exists.
        let validated = validate_action(action, &geometry)?;
        // 4. From here on the event may cross the boundary. Any failure is
        //    ambiguous and must reach the authority runtime as
        //    `TransportFailure`, never as a no-effect claim.
        let dispatched = match &validated {
            ValidatedAction::Click(point) => self.injector.click(*point),
            ValidatedAction::Drag(from, to) => self.injector.drag(*from, *to),
            ValidatedAction::Text(text) => self.injector.text(text),
            ValidatedAction::Key(key) => self.injector.key(*key),
        };
        dispatched.map_err(|_| WindowsBackendError::TransportFailure)
    }

    fn cancel_and_confirm(&self) -> Result<(), WindowsBackendError> {
        self.injector.release_held()
    }

    fn permission_state(&self, permission: WindowsPermission) -> PermissionState {
        self.prober.permission_state(permission)
    }
}

/// Non-Windows fallback: the API family is absent, so every operation fails
/// closed as `Unsupported` (a known pre-dispatch failure).
#[cfg(not(target_os = "windows"))]
struct UnsupportedProber;

#[cfg(not(target_os = "windows"))]
impl PermissionProber for UnsupportedProber {
    fn permission_state(&self, _permission: WindowsPermission) -> PermissionState {
        // The state cannot be determined off Windows. Do not guess `Granted`.
        PermissionState::NotDetermined
    }
}

#[cfg(not(target_os = "windows"))]
struct UnsupportedDisplay;

#[cfg(not(target_os = "windows"))]
impl DisplayProvider for UnsupportedDisplay {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }
}

#[cfg(not(target_os = "windows"))]
struct UnsupportedInjector;

#[cfg(not(target_os = "windows"))]
impl EventInjector for UnsupportedInjector {
    fn click(&self, _point: DisplayPoint) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }

    fn drag(&self, _from: DisplayPoint, _to: DisplayPoint) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }

    fn text(&self, _text: &str) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }

    fn key(&self, _key: VirtualKey) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }

    fn release_held(&self) -> Result<(), WindowsBackendError> {
        Err(WindowsBackendError::Unsupported)
    }
}
