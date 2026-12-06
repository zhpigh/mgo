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
    /// The capability cannot be implemented honestly at this boundary. The
    /// backend fails closed and never emulates the missing platform behavior.
    Blocked,
    /// The capability is specified and gated in source, but it has never
    /// been executed against a real macOS device: this tree contains no
    /// native macOS implementation and no device evidence. It must never be
    /// reported as working.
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
/// regressions. `native_status` describes the real macOS surface, which is
/// source-only in this tree: no native macOS call is implemented, so every
/// native capability is `NotRealDeviceVerified` or `Blocked`.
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
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "CGEvent pointer injection requires Accessibility; Input Monitoring is required to observe the host.",
    },
    CapabilityRow {
        capability: "keyboard_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "CGEvent key events require Accessibility and Input Monitoring.",
    },
    CapabilityRow {
        capability: "text_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "Unicode keyboard injection requires Accessibility and Input Monitoring.",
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
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[],
        fails_closed: true,
        note: "Takeover is an authority-side fence plus an adapter cancellation request; it needs no TCC grant.",
    },
    CapabilityRow {
        capability: "permission_probe",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            MacOsPermission::ScreenRecording,
            MacOsPermission::Accessibility,
            MacOsPermission::InputMonitoring,
        ],
        fails_closed: true,
        note: "The TCC status query (AXIsProcessTrusted / CGPreflightScreenCaptureAccess) is not implemented natively; the mock reports an explicit state.",
    },
];

/// The macOS capability matrix.
pub const fn capability_matrix() -> &'static [CapabilityRow] {
    CAPABILITY_MATRIX
}
