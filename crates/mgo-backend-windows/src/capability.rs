//! Windows permission boundary and capability matrix for the desktop backend.
//!
//! Every entry names the exact Windows gate that restricts the capability.
//! The backend never elevates, never crosses an integrity boundary and never
//! touches a secure desktop: a capability whose gate is not satisfied fails
//! closed before any input is injected.

use std::fmt;

/// The Windows gates that restrict desktop control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WindowsPermission {
    /// Windows Graphics Capture. Requires an elevated desktop capture
    /// agreement for full-screen capture; the picker path is user mediated.
    ScreenCapture,
    /// UI Automation (UIA) client access to another process's tree.
    UiAutomation,
    /// `SendInput` style input injection.
    InputInjection,
    /// The integrity level (UIPI) boundary between the daemon and the target
    /// window. A lower integrity process may not drive a higher integrity
    /// window, and the secure desktop is out of reach for every process.
    IntegrityLevel,
}

impl WindowsPermission {
    /// Every permission this backend can be gated by.
    pub const ALL: [Self; 4] = [
        Self::ScreenCapture,
        Self::UiAutomation,
        Self::InputInjection,
        Self::IntegrityLevel,
    ];

    /// Stable, machine-readable permission name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScreenCapture => "windows.graphics_capture",
            Self::UiAutomation => "windows.ui_automation",
            Self::InputInjection => "windows.input_injection",
            Self::IntegrityLevel => "windows.integrity_level",
        }
    }

    /// The Windows API family that owns this gate.
    pub const fn api_family(self) -> &'static str {
        match self {
            Self::ScreenCapture => "Windows.Graphics.Capture",
            Self::UiAutomation => "UI Automation (UIA)",
            Self::InputInjection => "SendInput",
            Self::IntegrityLevel => "UIPI / UAC",
        }
    }
}

impl fmt::Display for WindowsPermission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The state of one Windows gate as reported by the platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// The gate has not been resolved yet.
    NotDetermined,
    /// The gate is satisfied for this process and target.
    Granted,
    /// The gate refused the operation.
    Denied,
    /// The gate cannot be satisfied by this process at all, for example an
    /// elevated target or the secure desktop.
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
    /// The capability is implemented in source and exercised on the
    /// deterministic mock surface.
    Implemented,
    /// The capability cannot be implemented honestly at this boundary. The
    /// backend fails closed and never emulates the missing platform behavior.
    Blocked,
    /// The capability is specified and gated in source, but it has never
    /// been executed against a real Windows device: this tree contains no
    /// native Windows implementation and no device evidence. It must never
    /// be reported as working.
    NotRealDeviceVerified,
}

/// One row of the Windows capability matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityRow {
    /// Stable capability name.
    pub capability: &'static str,
    /// Status on the deterministic mock surface.
    pub mock_status: CapabilityStatus,
    /// Status on the native Windows surface.
    pub native_status: CapabilityStatus,
    /// The exact Windows gates that restrict this capability.
    pub required_permissions: &'static [WindowsPermission],
    /// Whether the backend fails closed when a gate is not satisfied.
    pub fails_closed: bool,
    /// Human-readable justification.
    pub note: &'static str,
}

/// The Windows capability matrix.
///
/// `mock_status` describes the deterministic surface exercised by the
/// regressions. `native_status` describes the real Windows surface, which is
/// source-only in this tree: no native Windows call is implemented here.
pub const CAPABILITY_MATRIX: &[CapabilityRow] = &[
    CapabilityRow {
        capability: "window_discovery",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[],
        fails_closed: true,
        note: "EnumWindows needs no explicit grant, but it only enumerates the current interactive desktop.",
    },
    CapabilityRow {
        capability: "screen_observation",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[WindowsPermission::ScreenCapture],
        fails_closed: true,
        note: "Windows Graphics Capture needs a user-mediated capture agreement; no native capture is implemented here.",
    },
    CapabilityRow {
        capability: "ui_automation",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[WindowsPermission::UiAutomation],
        fails_closed: true,
        note: "UI Automation access to another process tree is gated by UIA and by the integrity level.",
    },
    CapabilityRow {
        capability: "pointer_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            WindowsPermission::InputInjection,
            WindowsPermission::IntegrityLevel,
        ],
        fails_closed: true,
        note: "SendInput injection is bounded by UIPI: a lower integrity process cannot drive a higher integrity window.",
    },
    CapabilityRow {
        capability: "keyboard_text_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            WindowsPermission::InputInjection,
            WindowsPermission::IntegrityLevel,
        ],
        fails_closed: true,
        note: "Keyboard and unicode injection share the SendInput and UIPI boundaries.",
    },
    CapabilityRow {
        capability: "elevated_or_secure_desktop_input",
        mock_status: CapabilityStatus::Blocked,
        native_status: CapabilityStatus::Blocked,
        required_permissions: &[WindowsPermission::IntegrityLevel],
        fails_closed: true,
        note: "Driving an elevated window or the secure desktop is out of scope: the backend must fail closed instead of elevating.",
    },
    CapabilityRow {
        capability: "clipboard",
        mock_status: CapabilityStatus::Blocked,
        native_status: CapabilityStatus::Blocked,
        required_permissions: &[],
        fails_closed: true,
        note: "Clipboard access is not implemented at this boundary and must not be emulated through typed input.",
    },
    CapabilityRow {
        capability: "human_takeover",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[],
        fails_closed: true,
        note: "Takeover is an authority-side fence plus an adapter cancellation request; it needs no Windows grant.",
    },
    CapabilityRow {
        capability: "permission_probe",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            WindowsPermission::ScreenCapture,
            WindowsPermission::UiAutomation,
            WindowsPermission::InputInjection,
            WindowsPermission::IntegrityLevel,
        ],
        fails_closed: true,
        note: "The native probe of capture, automation, injection and integrity state is not implemented; the mock reports explicit states.",
    },
];

/// The Windows capability matrix.
pub const fn capability_matrix() -> &'static [CapabilityRow] {
    CAPABILITY_MATRIX
}
