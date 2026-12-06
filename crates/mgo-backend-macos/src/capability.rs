//! macOS permission boundary and capability matrix for the desktop backend.
//!
//! Every entry names the exact macOS privacy permission that gates the
//! capability. The backend never attempts to obtain, widen, or simulate a
//! permission: a capability whose permission is missing or unknown fails
//! closed before any native event is produced.

use std::fmt;

/// The macOS privacy permissions that gate desktop control.
///
/// These are TCC (Transparency, Consent and Control) services. The adapter
/// never requests them, never prompts for them and never bypasses them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MacOsPermission {
    /// `kTCCServiceScreenCapture`: Screen Recording.
    ScreenRecording,
    /// `kTCCServiceAccessibility`: Accessibility.
    Accessibility,
    /// `kTCCServiceListenEvent`: Input Monitoring.
    InputMonitoring,
}

impl MacOsPermission {
    /// Every permission this backend can be gated by.
    pub const ALL: [Self; 3] = [
        Self::ScreenRecording,
        Self::Accessibility,
        Self::InputMonitoring,
    ];

    /// Stable, machine-readable permission name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScreenRecording => "macos.tcc.screen_recording",
            Self::Accessibility => "macos.tcc.accessibility",
            Self::InputMonitoring => "macos.tcc.input_monitoring",
        }
    }

    /// The TCC service that owns this permission.
    pub const fn tcc_service(self) -> &'static str {
        match self {
            Self::ScreenRecording => "kTCCServiceScreenCapture",
            Self::Accessibility => "kTCCServiceAccessibility",
            Self::InputMonitoring => "kTCCServiceListenEvent",
        }
    }
}

impl fmt::Display for MacOsPermission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The state of one macOS permission as reported by the platform.
///
/// The deterministic mock sets these states explicitly; the native scaffold
/// never reports anything other than "not determined".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// The permission has not been granted and has not been refused.
    NotDetermined,
    /// The permission is granted for this process.
    Granted,
    /// The user refused the permission.
    Denied,
    /// The permission is restricted by policy and cannot be granted.
    Restricted,
}

impl PermissionState {
    /// Only `Granted` may unlock a gated capability.
    pub const fn is_granted(self) -> bool {
        matches!(self, Self::Granted)
    }

    /// A denial is permanent for the running process.
    pub const fn is_denied(self) -> bool {
        matches!(self, Self::Denied | Self::Restricted)
    }
}

/// Implementation status of one capability on one execution surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityStatus {
    /// The capability is implemented in source. On the mock surface it is
    /// exercised by the deterministic regressions; it is not evidence that the
    /// native path works on real hardware.
    Implemented,
    /// The native macOS implementation exists in source and compiles, and its
    /// fail-closed logic is exercised deterministically with injected
    /// dependencies. It has **not** been behaviour-verified against a running
    /// macOS. It must not be reported as a working capability.
    NativeImplemented,
    /// The native macOS implementation was executed against a named host (the
    /// owner's macOS 15.8.1 / Darwin 24.6.0 / aarch64 Mac) and the observed
    /// result is recorded in `evidence/`. This is host evidence, not recurring
    /// device CI or released support.
    VerifiedOnNamedHost,
    /// The capability cannot be implemented honestly at this boundary. The
    /// backend fails closed and never emulates the missing platform behavior.
    Blocked,
    /// The capability is specified and gated in source, but this tree contains
    /// no native macOS implementation for it and no device evidence. It must
    /// never be reported as working.
    NotRealDeviceVerified,
}

/// One row of the macOS capability matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityRow {
    /// Stable capability name.
    pub capability: &'static str,
    /// Status on the deterministic mock surface.
    pub mock_status: CapabilityStatus,
    /// Status on the native macOS surface.
    pub native_status: CapabilityStatus,
    /// The exact macOS permissions that gate this capability.
    pub required_permissions: &'static [MacOsPermission],
    /// Whether the backend fails closed when a gate is not satisfied.
    pub fails_closed: bool,
    /// Human-readable justification.
    pub note: &'static str,
}

/// The macOS capability matrix.
///
/// `mock_status` describes the deterministic surface exercised by the
/// regressions. `native_status` describes the real macOS surface:
///
/// * `NotRealDeviceVerified` — no native implementation exists for that
///   capability (app/window discovery, screen capture, AX inspection);
/// * `NativeImplemented` — the native code exists and compiles and the
///   fail-closed paths are deterministically tested, but no behaviour was
///   observed on a running macOS;
/// * `VerifiedOnNamedHost` — the native code was executed on this named host
///   and the observed result is recorded in `evidence/`;
/// * `Blocked` — the boundary forbids the capability and it is always refused.
///
/// An unverified capability is never written as a current claim. Live
/// permission state is reported separately by
/// [`PermissionState`] / `MacOsDesktopPort::permission_state`; this matrix is
/// the static declaration of what the code does and what has actually been
/// observed.
pub const CAPABILITY_MATRIX: &[CapabilityRow] = &[
    CapabilityRow {
        capability: "app_discovery",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[],
        fails_closed: true,
        note: "Application enumeration needs no TCC grant, but it is only reachable from a real login session.",
    },
    CapabilityRow {
        capability: "window_discovery",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[MacOsPermission::ScreenRecording],
        fails_closed: true,
        note: "CGWindowList window titles require the Screen Recording TCC grant.",
    },
    CapabilityRow {
        capability: "screen_observation",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[MacOsPermission::ScreenRecording],
        fails_closed: true,
        note: "Screen capture requires Screen Recording; the native capture path is not implemented here.",
    },
    CapabilityRow {
        capability: "ui_accessibility",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[MacOsPermission::Accessibility],
        fails_closed: true,
        note: "AXUIElement inspection requires the Accessibility TCC grant.",
    },
    CapabilityRow {
        capability: "pointer_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::VerifiedOnNamedHost,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "A real CGEvent tap was observed on a scratch surface this project owns; the drag path is compile-proved and deterministically tested but was not independently observed. This is one named host, not general app control.",
    },
    CapabilityRow {
        capability: "keyboard_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::VerifiedOnNamedHost,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "A real Return key press (keycode 36) was observed on the same scratch surface. Unknown names are refused before any event. One named host only.",
    },
    CapabilityRow {
        capability: "text_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::VerifiedOnNamedHost,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "Unicode text was observed in a scratch text field on the owner's macOS host. Empty and oversized payloads are refused before any event. One named host only.",
    },
    CapabilityRow {
        capability: "clipboard_read",
        mock_status: CapabilityStatus::Blocked,
        native_status: CapabilityStatus::Blocked,
        required_permissions: &[MacOsPermission::Accessibility],
        fails_closed: true,
        note: "Clipboard reading is not implemented at this boundary; it must not be emulated through the input path.",
    },
    CapabilityRow {
        capability: "human_takeover",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NativeImplemented,
        required_permissions: &[],
        fails_closed: true,
        note: "Takeover is an authority-side fence plus adapter cancellation; the native path releases a held button/key it owns and confirms nothing held honestly. It never claims a completed event was undone.",
    },
    CapabilityRow {
        capability: "permission_probe",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::VerifiedOnNamedHost,
        required_permissions: &[
            MacOsPermission::ScreenRecording,
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "Read-only probing via AXIsProcessTrusted, IOHIDCheckAccess and CGPreflightScreenCaptureAccess was observed on the owner's macOS host. It never prompts and reports NotDetermined when the public API cannot distinguish refused from never-asked.",
    },
    CapabilityRow {
        capability: "display_geometry",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::VerifiedOnNamedHost,
        required_permissions: &[],
        fails_closed: true,
        note: "Main-display geometry was resolved live from CGMainDisplayID / CGDisplayBounds / CGDisplayPixelsWide/High on the owner's macOS host. Only the main display is targeted; a coordinate outside its pixel bounds is refused, never clamped.",
    },
];

/// The macOS capability matrix.
pub const fn capability_matrix() -> &'static [CapabilityRow] {
    CAPABILITY_MATRIX
}
