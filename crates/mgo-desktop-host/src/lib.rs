//! Single desktop authority host for the macOS, Windows and Linux desktops.
//!
//! This crate is the composition point of item 116. It binds the three
//! platform backends to the shared item 109 desktop authority runtime:
//!
//! * exactly one `DesktopAuthorityRuntime` owns the claim, session, lease,
//!   fence, idempotency ledger, audit trail and human takeover state;
//! * exactly one `DesktopInputAdapter` is installed in that runtime;
//! * each platform backend contributes platform I/O only, so there is no
//!   per-platform claim, session, lease, fence, idempotency, audit or human
//!   state machine.
//!
//! A host is bound to one platform. Two hosts on the same store compete for
//! the same lineage: the shared store keeps one claim per lineage, and the
//! older session is fenced when a newer transport generation connects. The
//! host therefore cannot be used to fork the authority per platform.

use std::sync::Arc;

use mgo_backend_linux::{LinuxDesktopInputAdapter, MockLinuxBackend, NativeLinuxBackend};
use mgo_backend_macos::{MacOsDesktopInputAdapter, MockMacOsBackend, NativeMacOsBackend};
use mgo_backend_windows::{MockWindowsBackend, NativeWindowsBackend, WindowsDesktopInputAdapter};
use mgo_daemon::desktop_runtime::{
    model::{DesktopAuditSink, DesktopAuthorityStore, DesktopInputAdapter, DesktopRuntimeError},
    runtime::{DesktopAuthorityRuntime, DesktopClock},
};

#[cfg(test)]
mod tests;

/// The desktop platform a host is bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DesktopPlatform {
    /// The macOS desktop.
    MacOs,
    /// The Windows desktop.
    Windows,
    /// The Linux desktop.
    Linux,
}

impl DesktopPlatform {
    /// Every platform this host can bind.
    pub const ALL: [Self; 3] = [Self::MacOs, Self::Windows, Self::Linux];

    /// Stable, machine-readable platform name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }
}

/// Which backend implementation a host binds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopBackendMode {
    /// The deterministic mock backend of the platform crate.
    Mock,
    /// The native backend of the platform crate. On its own platform it drives
    /// the public platform input path; off its platform it binds a fail-closed
    /// `Unsupported` dependency set.
    Native,
}

/// A handle to the deterministic mock backend of a host.
#[derive(Debug, Clone)]
pub enum MockDesktopBackend {
    /// The macOS mock backend.
    MacOs(Arc<MockMacOsBackend>),
    /// The Windows mock backend.
    Windows(Arc<MockWindowsBackend>),
    /// The Linux mock backend.
    Linux(Arc<MockLinuxBackend>),
}

impl MockDesktopBackend {
    /// The platform of the mock backend.
    pub fn platform(&self) -> DesktopPlatform {
        match self {
            Self::MacOs(_) => DesktopPlatform::MacOs,
            Self::Windows(_) => DesktopPlatform::Windows,
            Self::Linux(_) => DesktopPlatform::Linux,
        }
    }

    /// The number of host events the mock recorded.
    pub fn event_count(&self) -> usize {
        match self {
            Self::MacOs(backend) => backend.events().len(),
            Self::Windows(backend) => backend.events().len(),
            Self::Linux(backend) => backend.events().len(),
        }
    }
}

/// Implementation status of one capability on the bound surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostCapabilityStatus {
    /// The capability is implemented in source and exercised on the
    /// deterministic mock surface.
    Implemented,
    /// The native implementation exists in source and compiles, and its
    /// fail-closed logic is exercised deterministically, but it has **not**
    /// been behaviour-verified against a running platform. It must not be
    /// reported as a working capability.
    NativeImplemented,
    /// The native implementation was executed against a named host and the
    /// observed result is recorded in `evidence/`. This is host evidence, not
    /// recurring device CI and not released support.
    VerifiedOnNamedHost,
    /// The capability cannot be implemented honestly at this boundary. The
    /// backend fails closed and never emulates the missing platform behavior.
    Blocked,
    /// The capability is specified and gated in source, but this tree contains
    /// no native implementation for it and no device evidence.
    NotRealDeviceVerified,
}

/// One row of the unified desktop capability matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCapabilityRow {
    /// The platform the row belongs to.
    pub platform: DesktopPlatform,
    /// Stable capability name.
    pub capability: &'static str,
    /// Implementation status on the bound surface.
    pub status: HostCapabilityStatus,
    /// The exact platform gates that restrict this capability.
    pub required_permissions: Vec<&'static str>,
    /// The display servers the capability is reachable on. Only Linux has
    /// more than one display-server world.
    pub display_servers: Vec<&'static str>,
    /// Whether the backend fails closed when a gate is not satisfied.
    pub fails_closed: bool,
    /// Human-readable justification.
    pub note: &'static str,
}

/// One desktop authority bound to one platform backend.
pub struct DesktopHost {
    platform: DesktopPlatform,
    mode: DesktopBackendMode,
    runtime: DesktopAuthorityRuntime,
    mock: Option<MockDesktopBackend>,
}

impl DesktopHost {
    /// Build a host that binds one platform backend to one shared runtime.
    ///
    /// The runtime is created here and receives exactly one adapter. No
    /// platform backend may create a second claim, session, lease, fence,
    /// idempotency ledger, audit trail or human takeover state machine.
    pub fn new(
        store: Arc<dyn DesktopAuthorityStore>,
        audit: Arc<dyn DesktopAuditSink>,
        clock: Arc<dyn DesktopClock>,
        platform: DesktopPlatform,
        mode: DesktopBackendMode,
    ) -> Result<Self, DesktopRuntimeError> {
        let (adapter, mock) = match (platform, mode) {
            (DesktopPlatform::MacOs, DesktopBackendMode::Mock) => {
                let backend = Arc::new(MockMacOsBackend::granted_session());
                (
                    Arc::new(MacOsDesktopInputAdapter::new(backend.clone()))
                        as Arc<dyn DesktopInputAdapter>,
                    Some(MockDesktopBackend::MacOs(backend)),
                )
            }
            (DesktopPlatform::Windows, DesktopBackendMode::Mock) => {
                let backend = Arc::new(MockWindowsBackend::granted_session());
                (
                    Arc::new(WindowsDesktopInputAdapter::new(backend.clone()))
                        as Arc<dyn DesktopInputAdapter>,
                    Some(MockDesktopBackend::Windows(backend)),
                )
            }
            (DesktopPlatform::Linux, DesktopBackendMode::Mock) => {
                let backend = Arc::new(MockLinuxBackend::granted_session());
                (
                    Arc::new(LinuxDesktopInputAdapter::new(backend.clone()))
                        as Arc<dyn DesktopInputAdapter>,
                    Some(MockDesktopBackend::Linux(backend)),
                )
            }
            (DesktopPlatform::MacOs, DesktopBackendMode::Native) => (
                Arc::new(MacOsDesktopInputAdapter::new(Arc::new(
                    NativeMacOsBackend::new(),
                ))) as Arc<dyn DesktopInputAdapter>,
                None,
            ),
            (DesktopPlatform::Windows, DesktopBackendMode::Native) => (
                Arc::new(WindowsDesktopInputAdapter::new(Arc::new(
                    NativeWindowsBackend::new(),
                ))) as Arc<dyn DesktopInputAdapter>,
                None,
            ),
            (DesktopPlatform::Linux, DesktopBackendMode::Native) => (
                Arc::new(LinuxDesktopInputAdapter::new(Arc::new(
                    NativeLinuxBackend::new(),
                ))) as Arc<dyn DesktopInputAdapter>,
                None,
            ),
        };
        let runtime = DesktopAuthorityRuntime::new(store, audit, clock)?.with_adapter(adapter);
        Ok(Self {
            platform,
            mode,
            runtime,
            mock,
        })
    }

    /// The platform this host is bound to.
    pub const fn platform(&self) -> DesktopPlatform {
        self.platform
    }

    /// The backend mode this host is bound to.
    pub const fn mode(&self) -> DesktopBackendMode {
        self.mode
    }

    /// The single shared desktop authority runtime.
    pub fn runtime(&self) -> &DesktopAuthorityRuntime {
        &self.runtime
    }

    /// The deterministic mock backend, when the host runs in mock mode.
    pub fn mock(&self) -> Option<&MockDesktopBackend> {
        self.mock.as_ref()
    }

    /// The unified capability matrix of the bound platform.
    ///
    /// The status of every row is taken from the surface the host actually
    /// binds: the mock surface in mock mode, the native surface in native
    /// mode.
    pub fn capability_rows(&self) -> Vec<HostCapabilityRow> {
        match self.platform {
            DesktopPlatform::MacOs => mgo_backend_macos::capability_matrix()
                .iter()
                .map(|row| HostCapabilityRow {
                    platform: DesktopPlatform::MacOs,
                    capability: row.capability,
                    status: match self.mode {
                        DesktopBackendMode::Mock => row.mock_status.host_status(),
                        DesktopBackendMode::Native => row.native_status.host_status(),
                    },
                    required_permissions: row
                        .required_permissions
                        .iter()
                        .map(|permission| permission.as_str())
                        .collect(),
                    display_servers: Vec::new(),
                    fails_closed: row.fails_closed,
                    note: row.note,
                })
                .collect(),
            DesktopPlatform::Windows => mgo_backend_windows::capability_matrix()
                .iter()
                .map(|row| HostCapabilityRow {
                    platform: DesktopPlatform::Windows,
                    capability: row.capability,
                    status: match self.mode {
                        DesktopBackendMode::Mock => row.mock_status.host_status(),
                        DesktopBackendMode::Native => row.native_status.host_status(),
                    },
                    required_permissions: row
                        .required_permissions
                        .iter()
                        .map(|permission| permission.as_str())
                        .collect(),
                    display_servers: Vec::new(),
                    fails_closed: row.fails_closed,
                    note: row.note,
                })
                .collect(),
            DesktopPlatform::Linux => mgo_backend_linux::capability_matrix()
                .iter()
                .map(|row| HostCapabilityRow {
                    platform: DesktopPlatform::Linux,
                    capability: row.capability,
                    status: match self.mode {
                        DesktopBackendMode::Mock => row.mock_status.host_status(),
                        DesktopBackendMode::Native => row.native_status.host_status(),
                    },
                    required_permissions: row
                        .required_permissions
                        .iter()
                        .map(|permission| permission.as_str())
                        .collect(),
                    display_servers: row
                        .display_servers
                        .iter()
                        .map(|display_server| display_server.as_str())
                        .collect(),
                    fails_closed: row.fails_closed,
                    note: row.note,
                })
                .collect(),
        }
    }

    /// Every capability of the bound platform that is blocked.
    ///
    /// A blocked capability is one that cannot be implemented honestly at the
    /// platform boundary. The backend fails closed for it; it is never
    /// emulated.
    pub fn blocked_capabilities(&self) -> Vec<HostCapabilityRow> {
        self.capability_rows()
            .into_iter()
            .filter(|row| row.status == HostCapabilityStatus::Blocked)
            .collect()
    }
}

/// Bridge from the three platform capability vocabularies to the unified
/// host vocabulary.
///
/// Each platform crate declares its own status enum. All three platform
/// vocabularies now carry the same five cases, including the distinction
/// between "native code exists but is unverified" (`NativeImplemented`) and
/// "verified on a named host" (`VerifiedOnNamedHost`). This local trait keeps
/// the conversion explicit instead of relying on a string round trip, and
/// maps every case one-for-one so "implemented" and "verified" can never
/// collapse into each other. No Windows or Linux row uses
/// `VerifiedOnNamedHost`, because this project has no Windows or Linux host.
trait HostStatus {
    /// The unified status of this platform status.
    fn host_status(self) -> HostCapabilityStatus;
}

impl HostStatus for mgo_backend_macos::CapabilityStatus {
    fn host_status(self) -> HostCapabilityStatus {
        match self {
            Self::Implemented => HostCapabilityStatus::Implemented,
            Self::NativeImplemented => HostCapabilityStatus::NativeImplemented,
            Self::VerifiedOnNamedHost => HostCapabilityStatus::VerifiedOnNamedHost,
            Self::Blocked => HostCapabilityStatus::Blocked,
            Self::NotRealDeviceVerified => HostCapabilityStatus::NotRealDeviceVerified,
        }
    }
}

impl HostStatus for mgo_backend_windows::CapabilityStatus {
    fn host_status(self) -> HostCapabilityStatus {
        match self {
            Self::Implemented => HostCapabilityStatus::Implemented,
            Self::NativeImplemented => HostCapabilityStatus::NativeImplemented,
            Self::VerifiedOnNamedHost => HostCapabilityStatus::VerifiedOnNamedHost,
            Self::Blocked => HostCapabilityStatus::Blocked,
            Self::NotRealDeviceVerified => HostCapabilityStatus::NotRealDeviceVerified,
        }
    }
}

impl HostStatus for mgo_backend_linux::CapabilityStatus {
    fn host_status(self) -> HostCapabilityStatus {
        match self {
            Self::Implemented => HostCapabilityStatus::Implemented,
            Self::NativeImplemented => HostCapabilityStatus::NativeImplemented,
            Self::VerifiedOnNamedHost => HostCapabilityStatus::VerifiedOnNamedHost,
            Self::Blocked => HostCapabilityStatus::Blocked,
            Self::NotRealDeviceVerified => HostCapabilityStatus::NotRealDeviceVerified,
        }
    }
}
