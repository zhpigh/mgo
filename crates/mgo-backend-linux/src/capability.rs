//! Linux permission boundary and capability matrix for the desktop backend.
//!
//! Linux has two incompatible display-server worlds, so the matrix is stated
//! per display server rather than per platform:
//!
//! * Wayland exposes no general input injection API and no global window
//!   list. The only sanctioned paths are the XDG Desktop Portal (screen
//!   capture through PipeWire) and AT-SPI for the accessibility tree.
//! * X11 exposes `XTest` input injection and window enumeration, both gated
//!   by the X11 authorization cookie.
//!
//! Every entry names the exact Linux gate that restricts the capability. A
//! capability whose gate is not satisfied fails closed before any input is
//! synthesized. The backend never synthesizes input through a mirror window
//! and never injects on Wayland.

use std::fmt;

/// The display server that owns the desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinuxDisplayServer {
    /// A Wayland compositor session. Input injection is not available.
    Wayland,
    /// An X11 session. Input injection is gated by the X11 authorization.
    X11,
}

impl LinuxDisplayServer {
    /// Stable, machine-readable display server name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wayland => "linux.wayland",
            Self::X11 => "linux.x11",
        }
    }

    /// Whether this display server offers a general input injection API.
    pub const fn supports_input_injection(self) -> bool {
        matches!(self, Self::X11)
    }
}

impl fmt::Display for LinuxDisplayServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The Linux gates that restrict desktop control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LinuxPermission {
    /// The XDG Desktop Portal session. It is user mediated and it is the only
    /// sanctioned screen capture path on Wayland.
    PortalSession,
    /// PipeWire screen capture, always reached through the portal.
    ScreenCapture,
    /// The AT-SPI accessibility bus.
    Accessibility,
    /// X11 authorization: the `XAUTHORITY` cookie or an equivalent
    /// MIT-MAGIC-COOKIE-1 handshake.
    X11Authorization,
    /// X11 `XTest` input injection.
    X11InputInjection,
}

impl LinuxPermission {
    /// Every permission this backend can be gated by.
    pub const ALL: [Self; 5] = [
        Self::PortalSession,
        Self::ScreenCapture,
        Self::Accessibility,
        Self::X11Authorization,
        Self::X11InputInjection,
    ];

    /// Stable, machine-readable permission name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PortalSession => "linux.portal_session",
            Self::ScreenCapture => "linux.pipewire_screen_capture",
            Self::Accessibility => "linux.at_spi",
            Self::X11Authorization => "linux.x11_authorization",
            Self::X11InputInjection => "linux.x11_input_injection",
        }
    }

    /// The Linux API family that owns this gate.
    pub const fn api_family(self) -> &'static str {
        match self {
            Self::PortalSession => "XDG Desktop Portal",
            Self::ScreenCapture => "PipeWire (via portal)",
            Self::Accessibility => "AT-SPI2",
            Self::X11Authorization => "X11 authorization (MIT-MAGIC-COOKIE-1)",
            Self::X11InputInjection => "XTest",
        }
    }
}

impl fmt::Display for LinuxPermission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The state of one Linux gate as reported by the platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// The gate has not been resolved yet.
    NotDetermined,
    /// The gate is satisfied for this process and target.
    Granted,
    /// The gate refused the operation.
    Denied,
    /// The gate cannot be satisfied by this process at all, for example a
    /// Wayland compositor that offers no input injection path.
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
    /// The native Linux implementation exists in source, compiles, and its
    /// fail-closed paths are exercised deterministically with injected
    /// dependencies. It has **not** been behaviour-verified against a running
    /// Linux host: this project has no Linux host. It must not be reported as
    /// a working capability.
    NativeImplemented,
    /// The native Linux implementation was executed against a named host and
    /// the observed result is recorded in `evidence/`. This project has no
    /// Linux host, so **no Linux row carries this status**; the variant exists
    /// so the three platform vocabularies stay one-for-one and "implemented"
    /// can never be collapsed into "verified".
    VerifiedOnNamedHost,
    /// The capability cannot be implemented honestly at this boundary. The
    /// backend fails closed and never emulates the missing platform behavior.
    Blocked,
    /// The capability is specified and gated in source, but this tree contains
    /// no native Linux implementation for it and no device evidence. It must
    /// never be reported as working.
    NotRealDeviceVerified,
}

/// One row of the Linux capability matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityRow {
    /// Stable capability name.
    pub capability: &'static str,
    /// Status on the deterministic mock surface.
    pub mock_status: CapabilityStatus,
    /// Status on the native Linux surface.
    pub native_status: CapabilityStatus,
    /// The exact Linux gates that restrict this capability.
    pub required_permissions: &'static [LinuxPermission],
    /// The display servers on which this capability is reachable.
    pub display_servers: &'static [LinuxDisplayServer],
    /// Whether the backend fails closed when a gate is not satisfied.
    pub fails_closed: bool,
    /// Human-readable justification.
    pub note: &'static str,
}

/// The Linux capability matrix.
///
/// `mock_status` describes the deterministic surface exercised by the
/// regressions. `native_status` describes the real Linux surface:
///
/// * `NativeImplemented` — the native code exists, compiles and its
///   fail-closed paths are deterministically tested, but no behaviour was
///   observed on a running Linux host;
/// * `NotRealDeviceVerified` — no native implementation exists for that
///   capability (window discovery, capture, AT-SPI);
/// * `Blocked` — the boundary forbids the capability and it is always refused.
///
/// No row is `VerifiedOnNamedHost`: this project has no Linux host, so no row
/// may claim host observation.
pub const CAPABILITY_MATRIX: &[CapabilityRow] = &[
    CapabilityRow {
        capability: "app_window_discovery",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[LinuxPermission::X11Authorization],
        display_servers: &[LinuxDisplayServer::X11],
        fails_closed: true,
        note: "Wayland exposes no global window list; only X11 window enumeration is reachable.",
    },
    CapabilityRow {
        capability: "screen_observation",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[
            LinuxPermission::PortalSession,
            LinuxPermission::ScreenCapture,
        ],
        display_servers: &[LinuxDisplayServer::Wayland, LinuxDisplayServer::X11],
        fails_closed: true,
        note: "Screen capture goes through the user-mediated portal and PipeWire; no native capture is implemented here.",
    },
    CapabilityRow {
        capability: "accessibility_tree",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NotRealDeviceVerified,
        required_permissions: &[LinuxPermission::Accessibility],
        display_servers: &[LinuxDisplayServer::Wayland, LinuxDisplayServer::X11],
        fails_closed: true,
        note: "AT-SPI2 provides the accessibility tree on both display servers.",
    },
    CapabilityRow {
        capability: "pointer_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NativeImplemented,
        required_permissions: &[
            LinuxPermission::X11Authorization,
            LinuxPermission::X11InputInjection,
        ],
        display_servers: &[LinuxDisplayServer::X11],
        fails_closed: true,
        note: "X11 pointer injection uses XTest and is bounded by the X11 authorization. Implemented and compile-proved; no Linux host was available, so not host-verified.",
    },
    CapabilityRow {
        capability: "keyboard_text_input",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NativeImplemented,
        required_permissions: &[
            LinuxPermission::X11Authorization,
            LinuxPermission::X11InputInjection,
        ],
        display_servers: &[LinuxDisplayServer::X11],
        fails_closed: true,
        note: "X11 key and text injection shares the XTest and authorization boundaries. Text uses a transient spare-keycode remap. Implemented and compile-proved; not host-verified.",
    },
    CapabilityRow {
        capability: "wayland_input_injection",
        mock_status: CapabilityStatus::Blocked,
        native_status: CapabilityStatus::Blocked,
        required_permissions: &[],
        display_servers: &[LinuxDisplayServer::Wayland],
        fails_closed: true,
        note: "Wayland has no general input injection protocol. The backend must fail closed instead of routing input through a mirror window.",
    },
    CapabilityRow {
        capability: "clipboard",
        mock_status: CapabilityStatus::Blocked,
        native_status: CapabilityStatus::Blocked,
        required_permissions: &[],
        display_servers: &[LinuxDisplayServer::Wayland, LinuxDisplayServer::X11],
        fails_closed: true,
        note: "Clipboard access is not implemented at this boundary and must not be emulated through typed input.",
    },
    CapabilityRow {
        capability: "human_takeover",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NativeImplemented,
        required_permissions: &[],
        display_servers: &[LinuxDisplayServer::Wayland, LinuxDisplayServer::X11],
        fails_closed: true,
        note: "Takeover is an authority-side fence plus adapter cancellation; the native path releases a held button or key it owns and confirms nothing held honestly. It never claims a completed event was undone.",
    },
    CapabilityRow {
        capability: "permission_probe",
        mock_status: CapabilityStatus::Implemented,
        native_status: CapabilityStatus::NativeImplemented,
        required_permissions: &[
            LinuxPermission::PortalSession,
            LinuxPermission::ScreenCapture,
            LinuxPermission::Accessibility,
            LinuxPermission::X11Authorization,
            LinuxPermission::X11InputInjection,
        ],
        display_servers: &[LinuxDisplayServer::Wayland, LinuxDisplayServer::X11],
        fails_closed: true,
        note: "The read-only native probe reports X11 authorization, XTest availability and Wayland detection. Portal, PipeWire and AT-SPI are reported NotDetermined because this port is input only and never starts them. Implemented and compile-proved; not host-verified.",
    },
];

/// The Linux capability matrix.
pub const fn capability_matrix() -> &'static [CapabilityRow] {
    CAPABILITY_MATRIX
}
