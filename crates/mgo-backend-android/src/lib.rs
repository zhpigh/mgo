//! Android device transport ports and the selectable real ADB adapter.
//!
//! `adb` (the `mgo_core::Backend`/`AndroidAdapter` adapter over `AdbTransport`)
//! and `human` (the human-grant registry that adapter uses) are compiled and
//! exported here. The adapter is implemented against public ADB behavior but is
//! **not verified against any real device**; it fails closed when adb or an
//! authorized device is unavailable and never reports mock success.
//!
//! `journal` (the durable request-intent journal) and `mock` (the legacy full
//! mock adapter) remain uncompiled reference material: `journal` is not on the
//! selected backend's execution path, and the compiled mock surface is
//! `mock_transport` plus `MockAndroidBackend` below. `SessionRuntime` remains
//! the sole claim/session/lease/fence/idempotency/audit/human authority.

pub mod adb;
pub mod device;
pub mod error;
pub mod human;
pub mod mock_transport;
pub mod transport;

pub use adb::AdbAndroidBackend;
pub use device::{
    AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
    AndroidDeviceDescriptor, AndroidFrame, AndroidTransport, AndroidUiTree, CapabilityState,
    MAX_FRAME_BYTES, PowerCommand, TransportKind, TrustState, UiNode, WindowCommand,
};
pub use error::AndroidError;
pub use human::{HumanGrantRegistry, HumanGrantView, HumanTakeoverAuthority, HumanTakeoverContext};
pub use mock_transport::{MOCK_DEVICE_ID, MockAndroidTransport, MockFailure};
pub use transport::{
    ANDROID_PROTOCOL_VERSION, AdbTransport, MAX_ADB_OUTPUT_BYTES, MAX_UI_NODES, MAX_UI_TREE_BYTES,
};

use mgo_core::{Action, Backend, BackendStatus, Capability, ControlError};
use serde::Serialize;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// Resolve an `adb` executable without spawning it.
///
/// Order: `MGO_ADB_PATH`, then `PATH`, then `<ANDROID_HOME>` and
/// `<ANDROID_SDK_ROOT>` `platform-tools`, then the standard SDK locations
/// under `$HOME` (`Library/Android/sdk` on macOS, `Android/Sdk` on Linux).
/// Returns the first existing file. A caller that needs to distinguish "adb
/// missing" from "adb present" only has to check `None` here.
pub fn resolve_adb_path() -> Option<PathBuf> {
    let executable = if cfg!(windows) { "adb.exe" } else { "adb" };
    if let Some(explicit) = std::env::var_os("MGO_ADB_PATH") {
        // An explicit override that is missing must not silently fall through
        // to a different adb. Fail closed and let the caller report the path.
        let path = PathBuf::from(explicit);
        return path.is_file().then_some(path);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths) {
            let candidate = directory.join(executable);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let sdk_roots = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from);
    let home_roots = std::env::var_os("HOME").map(PathBuf::from);
    let conventional = [
        home_roots
            .as_ref()
            .map(|home| home.join("Library/Android/sdk")),
        home_roots.as_ref().map(|home| home.join("Android/Sdk")),
    ];
    for root in sdk_roots.chain(conventional.into_iter().flatten()) {
        let candidate = root.join("platform-tools").join(executable);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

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

/// Copy under a single short-lived lock; never hold it across backend I/O.
#[derive(Default, Clone, Copy)]
struct ActionCounters {
    attempts: u64,
    executed: u64,
    last: Option<&'static str>,
}

impl ActionCounters {
    fn record_success(&mut self, action: &Action) {
        self.executed += 1;
        self.last = Some(action.kind());
    }
}

#[derive(Clone, Copy)]
struct MockState {
    online: bool,
    counters: ActionCounters,
}

/// Deterministic Android boundary contract. It performs device-level requests only.
/// There is deliberately no ADB, scrcpy, host pointer, keyboard, frame, or UI-tree path.
pub struct MockAndroidBackend {
    state: Mutex<MockState>,
    failure: MockFailure,
    delay: Duration,
}

impl MockAndroidBackend {
    pub fn new(failure: MockFailure, delay: Duration) -> Self {
        Self {
            state: Mutex::new(MockState {
                online: true,
                counters: ActionCounters::default(),
            }),
            failure,
            delay,
        }
    }

    pub fn calls(&self) -> u64 {
        self.state.lock().unwrap().counters.executed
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
        let MockState { counters, online } = *self.state.lock().unwrap();
        let action_calls = counters.executed;
        #[cfg(test)]
        tests::after_success_count_sampled();
        BackendStatus {
            name: "android-mock-contract".into(),
            transport: "mock-contract".into(),
            mock: true,
            real_device: false,
            online,
            action_calls,
            action_attempts: counters.attempts,
            // MockAndroidBackend has no real transport field or process-spawn path.
            real_transport_calls: 0,
            last_action: counters.last.map(str::to_owned),
            // A mock never reaches a real device, even when it executes.
            input_reached_device: false,
        }
    }

    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        let online = {
            let mut state = self.state.lock().unwrap();
            state.counters.attempts += 1;
            state.online
        };
        let result = if !online {
            Err(ControlError::Disconnected)
        } else {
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
                    self.state.lock().unwrap().online = false;
                    Err(ControlError::Disconnected)
                }
                MockFailure::Error | MockFailure::Encoder => Err(ControlError::BackendFailed),
            }
        };
        // Only a successful execution counts as an action and becomes the last
        // action. A refused or timed-out attempt is an attempt, not a success.
        if result.is_ok() {
            self.state.lock().unwrap().counters.record_success(action);
        }
        result
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        self.state.lock().unwrap().online = true;
        Ok(())
    }
}

/// Read-only probe backend. It never injects input and reports no usable capability.
#[derive(Default)]
pub struct AdbProbeBackend {
    action_attempts: AtomicU64,
}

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
            action_attempts: self.action_attempts.load(Ordering::SeqCst),
            real_transport_calls: 0,
            last_action: None,
            input_reached_device: false,
        }
    }

    fn execute(&self, _: &Action, _: Duration) -> Result<(), ControlError> {
        self.action_attempts.fetch_add(1, Ordering::SeqCst);
        Err(ControlError::BackendUnavailable)
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        Err(ControlError::BackendUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, sync::mpsc, time::Instant};

    // One-shot scheduling point on the reader thread only. Force a complete
    // write between sampling action_calls and returning last_action, without
    // depending on a lucky interleaving, sleeps, or scheduler priority.
    type SampleGate = (mpsc::Sender<()>, mpsc::Receiver<()>);
    thread_local! {
        static SAMPLE_GATE: Cell<Option<SampleGate>> = const { Cell::new(None) };
    }

    pub(super) fn after_success_count_sampled() {
        if let Some((sampled, resume)) = SAMPLE_GATE.take() {
            sampled.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(10)).unwrap();
        }
    }

    pub(super) fn check_success_snapshot(backend: &impl Backend, reaches_device: bool) {
        let (sampled, count_read) = mpsc::channel();
        let (resume, finished) = mpsc::channel();
        let overlapping = std::thread::scope(|scope| {
            let reader = scope.spawn(move || {
                SAMPLE_GATE.set(Some((sampled, finished)));
                backend.status()
            });
            count_read.recv_timeout(Duration::from_secs(5)).unwrap();
            let result = backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(5));
            resume.send(()).unwrap();
            result.unwrap();
            reader.join().unwrap()
        });
        // The overlapping read sampled the count before the first success.
        assert_eq!(overlapping.action_calls, 0);
        assert_eq!(overlapping.last_action, None, "kind from a later success");
        assert!(!overlapping.input_reached_device);
        let after = backend.status();
        assert_eq!(after.action_calls, 1);
        assert_eq!(after.last_action.as_deref(), Some("tap"));
        assert_eq!(after.input_reached_device, reaches_device);
    }

    #[test]
    fn mock_success_snapshot_is_atomic() {
        let backend = MockAndroidBackend::new(MockFailure::None, Duration::from_millis(1));
        check_success_snapshot(&backend, false);
    }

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
        assert_eq!(status.action_calls, 4);
        assert_eq!(status.action_attempts, 4);
        assert_eq!(status.last_action.as_deref(), Some("press_key"));
        assert!(!status.input_reached_device);
        assert!(!format!("{status:?}").contains("secret123"));
    }

    #[test]
    fn failed_mock_attempt_is_not_an_executed_action() {
        let backend = MockAndroidBackend::new(MockFailure::None, Duration::from_millis(50));
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_millis(5)),
            Err(ControlError::Timeout)
        );
        let status = backend.status();
        assert_eq!(
            status.action_calls, 0,
            "a timed-out attempt must not be reported as executed"
        );
        assert_eq!(status.action_attempts, 1);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);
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
        let backend = AdbProbeBackend::default();
        assert!(backend.capabilities().is_empty());
        assert_eq!(backend.status().action_attempts, 0);
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::ZERO),
            Err(ControlError::BackendUnavailable)
        );
        let status = backend.status();
        assert_eq!(status.action_attempts, 1);
        assert_eq!(status.action_calls, 0);
        assert_eq!(status.real_transport_calls, 0);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);
        assert!(!status.real_device);
    }
}
