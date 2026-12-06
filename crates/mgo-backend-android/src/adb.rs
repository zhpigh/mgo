//! Real ADB adapter. It is implemented but deliberately not real-device verified.

use crate::{
    AndroidError,
    device::{
        AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
        AndroidDeviceDescriptor, AndroidFrame, AndroidTransport, AndroidUiTree, CapabilityState,
        PowerCommand, WindowCommand,
    },
    human::{HumanGrantRegistry, HumanTakeoverAuthority},
    transport::AdbTransport,
};
use mgo_core::{
    Action, Backend, BackendStatus, ControlError,
    phase1::{human::HumanTakeoverRequest, identity::GrantId},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub struct AdbAndroidBackend {
    transport: Arc<AdbTransport>,
    human: Option<Arc<HumanGrantRegistry>>,
    real_transport_calls: AtomicU64,
    last_action: std::sync::Mutex<Option<String>>,
}

impl AdbAndroidBackend {
    pub fn new(
        adb_path: impl Into<String>,
        verifier: Option<Arc<dyn mgo_core::phase1::human::HumanTakeoverVerifier>>,
    ) -> Self {
        Self {
            transport: Arc::new(AdbTransport::new(adb_path)),
            human: verifier.map(|verifier| Arc::new(HumanGrantRegistry::new(verifier))),
            real_transport_calls: AtomicU64::new(0),
            last_action: std::sync::Mutex::new(None),
        }
    }

    fn counted<T>(&self, result: Result<T, AndroidError>) -> Result<T, AndroidError> {
        self.real_transport_calls.fetch_add(1, Ordering::SeqCst);
        result
    }
}

impl Backend for AdbAndroidBackend {
    fn capabilities(&self) -> Vec<mgo_core::Capability> {
        vec![
            mgo_core::Capability::ScreenStream,
            mgo_core::Capability::UiTree,
            mgo_core::Capability::Touch,
            mgo_core::Capability::TextInput,
            mgo_core::Capability::KeyInput,
        ]
    }

    fn status(&self) -> BackendStatus {
        // The one place a mock or an unattached device must never look real:
        // `real_device` is derived from the transport's actual connection
        // state, never asserted. A discovered but unauthorized device has no
        // connected serial, so it stays offline and not a real controllable
        // device until the human approves pairing and the device is connected.
        let connected = self.transport.connected_device_id();
        BackendStatus {
            name: "android-adb".into(),
            transport: "adb".into(),
            mock: false,
            real_device: connected.is_some(),
            online: connected.is_some(),
            action_calls: self.real_transport_calls.load(Ordering::SeqCst),
            real_transport_calls: self.real_transport_calls.load(Ordering::SeqCst),
            last_action: self.last_action.lock().unwrap().clone(),
        }
    }

    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        *self.last_action.lock().unwrap() = Some(action.kind().into());
        self.counted(self.transport.execute_device_input(action, timeout))
            .map_err(ControlError::from)
    }

    fn cancel(&self) {
        // ADB input commands are bounded child processes. Cancellation is
        // cooperative at the transport deadline and never host-input based.
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        self.counted(self.transport.reconnect(Duration::from_secs(5)))
            .map(|_| ())
            .map_err(ControlError::from)
    }
}

impl AndroidAdapter for AdbAndroidBackend {
    fn connected_device_id(&self) -> Option<String> {
        self.transport.connected_device_id()
    }

    fn capability_matrix(&self) -> Vec<AndroidCapabilityRecord> {
        use AndroidCapability::*;
        [
            Discovery,
            VideoObservation,
            UiTree,
            Touch,
            KeyInput,
            TextInput,
            PowerControl,
            WindowControl,
            HumanTakeover,
        ]
        .into_iter()
        .map(|capability| AndroidCapabilityRecord {
            capability,
            state: CapabilityState::NotRealDeviceVerified,
            evidence: "public-adb-behavior",
            reason: "Implemented against public ADB behavior; no hardware validation performed.",
        })
        .chain(std::iter::once(AndroidCapabilityRecord {
            capability: ClipboardRead,
            state: CapabilityState::Blocked,
            evidence: "android-clipboard-restrictions",
            reason: "Shell clipboard access is version/permission dependent; fail closed.",
        }))
        .chain(std::iter::once(AndroidCapabilityRecord {
            capability: ClipboardWrite,
            state: CapabilityState::Blocked,
            evidence: "android-clipboard-restrictions",
            reason: "Shell clipboard access is version/permission dependent; fail closed.",
        }))
        .collect()
    }

    fn discover_devices(&self) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        self.counted(self.transport.discover(Duration::from_secs(5)))
    }

    fn connect_device(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        self.counted(self.transport.connect(request, timeout))
    }

    fn pair_device(
        &self,
        endpoint: &str,
        pairing_code: &str,
        timeout: Duration,
    ) -> Result<(), AndroidError> {
        self.counted(self.transport.pair(endpoint, pairing_code, timeout))
    }

    fn observe_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        self.counted(self.transport.capture_frame(timeout))
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        self.counted(self.transport.snapshot_ui_tree(timeout))
    }

    fn clipboard_get(&self, _: Duration) -> Result<Option<String>, AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn clipboard_set(&self, _: &str, _: Duration) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError> {
        let key = match command {
            PowerCommand::Toggle => "26",
            PowerCommand::ScreenOn => "224",
            PowerCommand::ScreenOff => "223",
        };
        self.counted(
            self.transport
                .execute_device_input(&Action::PressKey { key: key.into() }, timeout),
        )
    }

    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError> {
        let key = match command {
            WindowCommand::Home => "3",
            WindowCommand::Back => "4",
            WindowCommand::Recents => "187",
        };
        self.counted(
            self.transport
                .execute_device_input(&Action::PressKey { key: key.into() }, timeout),
        )
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        self.counted(self.transport.shutdown())
    }
}

impl HumanTakeoverAuthority for AdbAndroidBackend {
    fn takeover(
        &self,
        request: &HumanTakeoverRequest,
        context: &crate::human::HumanTakeoverContext,
    ) -> Result<crate::human::HumanGrantView, AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .takeover(request, context)
    }

    fn validate_grant(
        &self,
        grant_id: &GrantId,
        device_id: &str,
        session_id: &str,
        fence_epoch: u64,
        now_ms: u64,
    ) -> Result<mgo_core::phase1::human::HumanActionGrant, AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .validate_grant(grant_id, device_id, session_id, fence_epoch, now_ms)
    }

    fn release_grant(&self, grant_id: &GrantId) -> Result<(), AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .release_grant(grant_id)
    }

    fn grant(&self, grant_id: &GrantId) -> Option<mgo_core::phase1::human::HumanActionGrant> {
        self.human.as_ref()?.grant(grant_id)
    }

    fn active_grants(&self) -> Vec<mgo_core::phase1::human::HumanActionGrant> {
        self.human
            .as_ref()
            .map(|human| human.active_grants())
            .unwrap_or_default()
    }

    fn revoke_grants(
        &self,
    ) -> Result<Vec<mgo_core::phase1::human::HumanActionGrant>, AndroidError> {
        match &self.human {
            Some(human) => human.revoke_grants(),
            None => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::device::{AndroidAdapter, TransportKind, TrustState};
    #[cfg(unix)]
    use crate::transport::ANDROID_PROTOCOL_VERSION;

    /// Write a deterministic fake `adb` under a test-owned temp directory.
    ///
    /// The backend owns a concrete `AdbTransport`, so injecting a mock
    /// transport would bypass the real spawn/classify path. A fake executable
    /// exercises the real `AdbTransport` and `run_command` code without adb
    /// being installed and without touching a physical device. The marker shows
    /// whether the real transport path actually ran.
    #[cfg(unix)]
    fn fake_adb(
        devices_output: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let unique = format!(
            "mgo-adb-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let directory = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&directory).unwrap();
        let output_file = directory.join("devices.txt");
        std::fs::write(&output_file, devices_output).unwrap();
        let marker = directory.join("invoked");
        let script = directory.join("adb");
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(file, "#!/bin/sh").unwrap();
        writeln!(file, "printf 'invoked\\n' >> \"{}\"", marker.display()).unwrap();
        writeln!(file, "cat \"{}\"", output_file.display()).unwrap();
        drop(file);
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script, marker, directory)
    }

    #[cfg(unix)]
    #[test]
    fn adb_backend_fails_closed_without_a_connected_device() {
        let (script, marker, directory) = fake_adb("List of devices attached\n");
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let status = backend.status();
        assert!(!status.mock);
        assert_eq!(status.name, "android-adb");
        assert_eq!(status.transport, "adb");
        assert!(!status.real_device);
        assert!(!status.online);
        assert_eq!(status.real_transport_calls, 0);
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        // The attempted device-bound call is counted honestly even though the
        // transport rejected it before spawning anything (the marker stays
        // absent); there is no success and no mock fallback.
        assert_eq!(backend.status().real_transport_calls, 1);
        assert!(
            !marker.exists(),
            "a no-device execute must not spawn adb at all"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn adb_backend_reports_an_unauthorized_device_and_fails_closed() {
        // Synthetic serial and USB location: no real device identifier is
        // persisted in the repository.
        let fixture = "List of devices attached\n\
            SYNTHETICDEVICE01     unauthorized usb:1-1 transport_id:1\n";
        let (script, marker, directory) = fake_adb(fixture);
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);

        let devices = backend.discover_devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "android-1");
        assert!(!devices[0].online);
        assert_eq!(devices[0].trust, TrustState::PairingRequired);
        // A repeated discovery keeps the opaque device id stable.
        let again = backend.discover_devices().unwrap();
        assert_eq!(again[0].device_id, "android-1");

        let status = backend.status();
        assert!(!status.mock);
        assert!(
            !status.real_device,
            "an unauthorized device is not a controllable real device"
        );
        assert!(!status.online);
        assert_eq!(status.real_transport_calls, 2);

        // Pairing is required: connect must refuse before any shell/input call.
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        assert_eq!(
            backend.connect_device(&request, Duration::from_secs(1)),
            Err(AndroidError::PairingRequired)
        );
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        assert!(!backend.status().real_device);
        assert!(
            marker.exists(),
            "discovery must run through the real transport path"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn adb_backend_reports_an_explicit_adb_unavailable_failure() {
        let missing = std::env::temp_dir()
            .join(format!("mgo-missing-adb-{}", std::process::id()))
            .join("adb");
        let backend = AdbAndroidBackend::new(missing.display().to_string(), None);
        assert_eq!(
            backend.discover_devices(),
            Err(AndroidError::AdbUnavailable)
        );
        assert_eq!(
            backend.status().real_transport_calls,
            1,
            "a failed discovery is still an honest real transport attempt"
        );
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        let status = backend.status();
        assert!(!status.mock);
        assert!(!status.real_device);
        assert!(!status.online);
        assert_eq!(
            status.real_transport_calls, 2,
            "the fail-closed execute attempt is counted too"
        );
    }

    #[test]
    fn adb_capabilities_are_explicit_about_validation_and_clipboard_blocks() {
        let backend = AdbAndroidBackend::new("adb", None);
        let matrix = backend.capability_matrix();
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::ClipboardRead
                && record.state == CapabilityState::Blocked
        }));
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::ClipboardWrite
                && record.state == CapabilityState::Blocked
        }));
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::VideoObservation
                && record.state == CapabilityState::NotRealDeviceVerified
        }));
        assert!(!backend.status().real_device);
    }

    #[test]
    fn adb_human_authority_fails_closed_without_a_broker_verifier() {
        let backend = AdbAndroidBackend::new("adb", None);
        let grant_id = GrantId::new("grant-1").unwrap();
        assert_eq!(
            backend.validate_grant(&grant_id, "android-1", "session-1", 1, 1),
            Err(AndroidError::BrokerUnavailable)
        );
        assert!(backend.active_grants().is_empty());
        assert!(backend.revoke_grants().unwrap().is_empty());
    }
}
