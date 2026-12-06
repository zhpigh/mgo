//! Real ADB adapter. It is implemented but deliberately not real-device verified.

use crate::{
    AndroidError,
    device::{
        AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
        AndroidDeviceDescriptor, AndroidFrame, AndroidUiTree, CapabilityState, PowerCommand,
        WindowCommand,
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
            human: verifier.map(HumanGrantRegistry::new),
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
        BackendStatus {
            name: "android-adb".into(),
            transport: "adb".into(),
            mock: false,
            real_device: false,
            online: self.transport.is_connected(),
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
