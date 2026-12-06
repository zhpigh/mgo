//! Android device transport ports for the daemon-local `InputAdapter`.
//!
//! The imported high-level backend, human-grant registry, request journal, and
//! full mock adapter remain in the source tree as inactive reference material;
//! none is compiled or exported here. `SessionRuntime` remains the sole
//! claim/session/lease/fence/idempotency/audit/human authority.

pub mod device;
pub mod error;
pub mod mock_transport;
pub mod transport;

pub use device::{
    AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
    AndroidDeviceDescriptor, AndroidFrame, AndroidTransport, AndroidUiTree, CapabilityState,
    MAX_FRAME_BYTES, PowerCommand, TransportKind, TrustState, UiNode, WindowCommand,
};
pub use error::AndroidError;
pub use mock_transport::{MOCK_DEVICE_ID, MockAndroidTransport, MockFailure};
pub use transport::{
    ANDROID_PROTOCOL_VERSION, AdbTransport, MAX_ADB_OUTPUT_BYTES, MAX_UI_NODES, MAX_UI_TREE_BYTES,
};

use mgo_core::{Action, Backend, BackendStatus, Capability, ControlError};
use serde::Serialize;
use std::{
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Debug, Serialize)]
pub struct AndroidProbe {
    pub adb: bool,
    pub scrcpy: bool,
    pub devices: Vec<String>,
    pub real_device: bool,
}

/// Explicit read-only host probe. The mock daemon never calls this function.
pub fn detect() -> AndroidProbe {
    let adb = Command::new("adb")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    let scrcpy = Command::new("scrcpy")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    let devices = if adb {
        Command::new("adb")
            .args(["devices", "-l"])
            .output()
            .ok()
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .skip(1)
                    .filter_map(|line| line.split_whitespace().next().map(str::to_string))
                    .filter(|device| !device.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    AndroidProbe {
        adb,
        scrcpy,
        real_device: devices.iter().any(|device| !device.contains("emulator")),
        devices,
    }
}

/// Deterministic Android boundary contract. It performs device-level requests only.
/// There is deliberately no ADB, scrcpy, host pointer, keyboard, frame, or UI-tree path.
pub struct MockAndroidBackend {
    online: AtomicBool,
    calls: AtomicU64,
    last_action: Mutex<Option<String>>,
    failure: MockFailure,
    delay: Duration,
}

impl MockAndroidBackend {
    pub fn new(failure: MockFailure, delay: Duration) -> Self {
        Self {
            online: AtomicBool::new(true),
            calls: AtomicU64::new(0),
            last_action: Mutex::new(None),
            failure,
            delay,
        }
    }

    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Backend for MockAndroidBackend {
    fn capabilities(&self) -> Vec<Capability> {
        vec![
            Capability::MockObservation,
            Capability::Touch,
            Capability::TextInput,
            Capability::KeyInput,
        ]
    }

    fn status(&self) -> BackendStatus {
        BackendStatus {
            name: "android-mock-contract".into(),
            transport: "mock-contract".into(),
            mock: true,
            real_device: false,
            online: self.online.load(Ordering::SeqCst),
            action_calls: self.calls.load(Ordering::SeqCst),
            // MockAndroidBackend has no real transport field or process-spawn path.
            real_transport_calls: 0,
            last_action: self.last_action.lock().unwrap().clone(),
        }
    }

    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_action.lock().unwrap() = Some(action.kind().to_string());
        if !self.online.load(Ordering::SeqCst) {
            return Err(ControlError::Disconnected);
        }
        match self.failure {
            MockFailure::None => {
                if self.delay > timeout {
                    std::thread::sleep(timeout);
                    Err(ControlError::Timeout)
                } else {
                    std::thread::sleep(self.delay);
                    Ok(())
                }
            }
            MockFailure::Timeout => {
                std::thread::sleep(timeout);
                Err(ControlError::Timeout)
            }
            MockFailure::Disconnect => {
                self.online.store(false, Ordering::SeqCst);
                Err(ControlError::Disconnected)
            }
            MockFailure::Error | MockFailure::Encoder => Err(ControlError::BackendFailed),
        }
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        self.online.store(true, Ordering::SeqCst);
        Ok(())
    }
}

/// Read-only probe backend. It never injects input and reports no usable capability.
pub struct AdbProbeBackend;

impl Backend for AdbProbeBackend {
    fn capabilities(&self) -> Vec<Capability> {
        vec![]
    }

    fn status(&self) -> BackendStatus {
        BackendStatus {
            name: "android-adb-probe".into(),
            transport: "adb-probe".into(),
            mock: false,
            real_device: false,
            online: true,
            action_calls: 0,
            real_transport_calls: 0,
            last_action: None,
        }
    }

    fn execute(&self, _: &Action, _: Duration) -> Result<(), ControlError> {
        Err(ControlError::BackendUnavailable)
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        Err(ControlError::BackendUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn mock_capabilities_are_explicit_and_not_real_device() {
        let backend = MockAndroidBackend::new(MockFailure::None, Duration::ZERO);
        assert_eq!(
            backend.capabilities(),
            vec![
                Capability::MockObservation,
                Capability::Touch,
                Capability::TextInput,
                Capability::KeyInput,
            ]
        );
        let status = backend.status();
        assert!(status.mock);
        assert!(!status.real_device);
        assert_eq!(status.transport, "mock-contract");
        assert_eq!(status.real_transport_calls, 0);
    }

    #[test]
    fn device_level_actions_are_deterministic_and_text_is_not_retained() {
        let backend = MockAndroidBackend::new(MockFailure::None, Duration::ZERO);
        let actions = [
            Action::Tap { x: 10, y: 20 },
            Action::Swipe {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4,
            },
            Action::InputText {
                text: "secret123".into(),
            },
            Action::PressKey {
                key: "enter".into(),
            },
        ];
        for action in actions {
            backend.execute(&action, Duration::from_secs(1)).unwrap();
        }
        assert_eq!(backend.calls(), 4);
        let status = backend.status();
        assert_eq!(status.last_action.as_deref(), Some("press_key"));
        assert!(!format!("{status:?}").contains("secret123"));
    }

    #[test]
    fn timeout_is_classified_deterministically() {
        let backend = MockAndroidBackend::new(MockFailure::None, Duration::from_millis(50));
        let start = Instant::now();
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_millis(5)),
            Err(ControlError::Timeout)
        );
        assert!(start.elapsed() >= Duration::from_millis(5));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn disconnect_and_reconnect_are_classified_without_real_transport() {
        let backend = MockAndroidBackend::new(MockFailure::Disconnect, Duration::ZERO);
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        assert!(!backend.status().online);
        backend.reconnect().unwrap();
        assert!(backend.status().online);
        assert_eq!(backend.status().real_transport_calls, 0);
    }

    #[test]
    fn backend_error_is_classified() {
        let backend = MockAndroidBackend::new(MockFailure::Error, Duration::ZERO);
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_secs(1)),
            Err(ControlError::BackendFailed)
        );
    }

    #[test]
    fn adb_probe_backend_never_claims_input() {
        let backend = AdbProbeBackend;
        assert!(backend.capabilities().is_empty());
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::ZERO),
            Err(ControlError::BackendUnavailable)
        );
    }
}
