//! NEVER COMPILED REFERENCE MATERIAL — do not treat this file as authority.
//!
//! `lib.rs` does not declare `mod mock;`, so nothing here is built or tested.
//! Its `BackendStatus` literal predates the `action_attempts` and
//! `input_reached_device` fields and its `action_calls` is copied from a
//! transport-call counter, which is exactly the defect the compiled backends
//! no longer have. The compiled surfaces are `mock_transport` and
//! `MockAndroidBackend` in `lib.rs`. This file is retained only as historical
//! reference; it must not be revived as the mock contract without redoing the
//! counter semantics.

use crate::{
    AndroidError,
    device::{
        AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
        AndroidDeviceDescriptor, AndroidFrame, AndroidTransport, AndroidUiTree, CapabilityState,
        PowerCommand, TransportKind, TrustState, UiNode, WindowCommand,
    },
    human::{HumanGrantRegistry, HumanTakeoverAuthority, MockHumanVerifier},
    transport::{ANDROID_PROTOCOL_VERSION, MAX_UI_NODES},
};
use mgo_core::{
    Action, Backend, BackendStatus, Capability, ControlError,
    phase1::{human::HumanTakeoverRequest, identity::GrantId},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub const MOCK_DEVICE_ID: &str = "android-mock-1";
pub const MOCK_HUMAN_NONCE: &str = "mock-human-nonce-0001";
const MOCK_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockFailure {
    None,
    Timeout,
    Disconnect,
    Error,
    Encoder,
}

impl MockFailure {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "timeout" => Some(Self::Timeout),
            "disconnect" => Some(Self::Disconnect),
            "error" => Some(Self::Error),
            "encoder" => Some(Self::Encoder),
            _ => None,
        }
    }
}

pub struct MockAndroidTransport {
    online: AtomicBool,
    calls: AtomicU64,
    sequence: AtomicU64,
    last_action: Mutex<Option<String>>,
    clipboard: Mutex<Option<String>>,
    failure: MockFailure,
    delay: Duration,
}

impl MockAndroidTransport {
    pub fn new(failure: MockFailure, delay: Duration) -> Self {
        Self {
            online: AtomicBool::new(true),
            calls: AtomicU64::new(0),
            sequence: AtomicU64::new(1),
            last_action: Mutex::new(None),
            clipboard: Mutex::new(None),
            failure,
            delay,
        }
    }

    fn record(&self, action: &str) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_action.lock().unwrap() = Some(action.to_string());
    }

    fn apply_failure(
        &self,
        timeout: Duration,
        encoder_sensitive: bool,
    ) -> Result<(), AndroidError> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(AndroidError::TransportDisconnected);
        }
        match self.failure {
            MockFailure::None => {
                if self.delay > timeout {
                    std::thread::sleep(timeout);
                    Err(AndroidError::Timeout)
                } else {
                    std::thread::sleep(self.delay);
                    Ok(())
                }
            }
            MockFailure::Timeout => {
                std::thread::sleep(timeout);
                Err(AndroidError::Timeout)
            }
            MockFailure::Disconnect => {
                self.online.store(false, Ordering::SeqCst);
                Err(AndroidError::TransportDisconnected)
            }
            MockFailure::Error => Err(AndroidError::BackendFailed),
            MockFailure::Encoder if encoder_sensitive => Err(AndroidError::InvalidData),
            MockFailure::Encoder => Ok(()),
        }
    }
}

impl AndroidTransport for MockAndroidTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Mock
    }

    fn discover(&self, _: Duration) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        Ok(vec![AndroidDeviceDescriptor {
            device_id: MOCK_DEVICE_ID.into(),
            transport: TransportKind::Mock,
            online: self.online.load(Ordering::SeqCst),
            trust: TrustState::Trusted,
            protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        }])
    }

    fn connect(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        if request.transport != TransportKind::Mock
            || request.device_id != MOCK_DEVICE_ID
            || request.expected_protocol_version != ANDROID_PROTOCOL_VERSION
        {
            return Err(AndroidError::InvalidRequest);
        }
        self.apply_failure(timeout, false)?;
        self.online.store(true, Ordering::SeqCst);
        Ok(AndroidDeviceDescriptor {
            device_id: MOCK_DEVICE_ID.into(),
            transport: TransportKind::Mock,
            online: true,
            trust: TrustState::Trusted,
            protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        })
    }

    fn capture_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        self.apply_failure(timeout, true)?;
        let frame = AndroidFrame {
            sequence: self.sequence.fetch_add(1, Ordering::SeqCst),
            width: 1,
            height: 1,
            encoding: "png".into(),
            captured_at_ms: crate::human::now_ms(),
            bytes: MOCK_PNG.to_vec(),
        };
        frame.validate()?;
        Ok(frame)
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        self.apply_failure(timeout, true)?;
        let nodes = vec![UiNode {
            node_id: "node-0".into(),
            role: "android.widget.Button".into(),
            bounds: [0, 0, 1, 1],
            text: Some("mock-button".into()),
            clickable: true,
            enabled: true,
        }];
        if nodes.len() > MAX_UI_NODES {
            return Err(AndroidError::UiTreeTooLarge);
        }
        Ok(AndroidUiTree {
            revision: self.sequence.fetch_add(1, Ordering::SeqCst),
            captured_at_ms: crate::human::now_ms(),
            nodes,
        })
    }

    fn execute_device_input(&self, action: &Action, timeout: Duration) -> Result<(), AndroidError> {
        self.record(action.kind());
        self.apply_failure(timeout, false)?;
        Ok(())
    }

    fn clipboard_get(&self, timeout: Duration) -> Result<Option<String>, AndroidError> {
        self.record("clipboard_get");
        self.apply_failure(timeout, false)?;
        Ok(self.clipboard.lock().unwrap().clone())
    }

    fn clipboard_set(&self, text: &str, timeout: Duration) -> Result<(), AndroidError> {
        if text.len() > 65_536 {
            return Err(AndroidError::InvalidRequest);
        }
        self.record("clipboard_set");
        self.apply_failure(timeout, false)?;
        *self.clipboard.lock().unwrap() = Some(text.to_string());
        Ok(())
    }

    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.record(match command {
            PowerCommand::Toggle => "power_toggle",
            PowerCommand::ScreenOn => "power_screen_on",
            PowerCommand::ScreenOff => "power_screen_off",
        });
        self.apply_failure(timeout, false)
    }

    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.record(match command {
            WindowCommand::Home => "window_home",
            WindowCommand::Back => "window_back",
            WindowCommand::Recents => "window_recents",
        });
        self.apply_failure(timeout, false)
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        self.online.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// Existing mock backend, extended with the Android platform boundary.
pub struct MockAndroidBackend {
    transport: Arc<MockAndroidTransport>,
    human: Arc<HumanGrantRegistry>,
}

impl MockAndroidBackend {
    pub fn new(failure: MockFailure, delay: Duration) -> Self {
        Self::with_human_verifier(
            failure,
            delay,
            Arc::new(MockHumanVerifier::new(
                mgo_core::phase1::identity::Nonce::new(MOCK_HUMAN_NONCE).unwrap(),
            )),
        )
    }

    pub fn with_human_verifier(
        failure: MockFailure,
        delay: Duration,
        verifier: Arc<dyn mgo_core::phase1::human::HumanTakeoverVerifier>,
    ) -> Self {
        Self {
            transport: Arc::new(MockAndroidTransport::new(failure, delay)),
            human: Arc::new(HumanGrantRegistry::new(verifier)),
        }
    }

    pub fn calls(&self) -> u64 {
        self.transport.calls.load(Ordering::SeqCst)
    }

    pub fn reconnect_transport(&self) {
        self.transport.online.store(true, Ordering::SeqCst);
    }
}

impl Backend for MockAndroidBackend {
    fn capabilities(&self) -> Vec<Capability> {
        vec![
            Capability::ScreenStream,
            Capability::MockObservation,
            Capability::UiTree,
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
            online: self.transport.online.load(Ordering::SeqCst),
            action_calls: self.transport.calls.load(Ordering::SeqCst),
            real_transport_calls: 0,
            last_action: self.transport.last_action.lock().unwrap().clone(),
        }
    }

    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        self.transport
            .execute_device_input(action, timeout)
            .map_err(ControlError::from)
    }

    fn cancel(&self) {
        // Deterministic mock operations are cooperative and bounded by timeout.
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        self.reconnect_transport();
        Ok(())
    }
}

impl AndroidAdapter for MockAndroidBackend {
    fn connected_device_id(&self) -> Option<String> {
        self.transport
            .online
            .load(Ordering::SeqCst)
            .then(|| MOCK_DEVICE_ID.to_string())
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
            ClipboardRead,
            ClipboardWrite,
            PowerControl,
            WindowControl,
            HumanTakeover,
        ]
        .into_iter()
        .map(|capability| AndroidCapabilityRecord {
            capability,
            state: CapabilityState::Implemented,
            evidence: "deterministic-mock",
            reason: "Implemented and deterministic; not real-device verified.",
        })
        .collect()
    }

    fn discover_devices(&self) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        self.transport.discover(Duration::from_secs(1))
    }

    fn connect_device(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        self.transport.connect(request, timeout)
    }

    fn observe_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        self.transport.capture_frame(timeout)
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        self.transport.snapshot_ui_tree(timeout)
    }

    fn clipboard_get(&self, timeout: Duration) -> Result<Option<String>, AndroidError> {
        self.transport.clipboard_get(timeout)
    }

    fn clipboard_set(&self, text: &str, timeout: Duration) -> Result<(), AndroidError> {
        self.transport.clipboard_set(text, timeout)
    }

    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.transport.power(command, timeout)
    }

    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.transport.window(command, timeout)
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        self.transport.shutdown()
    }
}

impl HumanTakeoverAuthority for MockAndroidBackend {
    fn takeover(
        &self,
        request: &HumanTakeoverRequest,
        context: &crate::human::HumanTakeoverContext,
    ) -> Result<crate::human::HumanGrantView, AndroidError> {
        self.human.takeover(request, context)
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
            .validate_grant(grant_id, device_id, session_id, fence_epoch, now_ms)
    }

    fn release_grant(&self, grant_id: &GrantId) -> Result<(), AndroidError> {
        self.human.release_grant(grant_id)
    }

    fn grant(&self, grant_id: &GrantId) -> Option<mgo_core::phase1::human::HumanActionGrant> {
        self.human.grant(grant_id)
    }

    fn active_grants(&self) -> Vec<mgo_core::phase1::human::HumanActionGrant> {
        self.human.active_grants()
    }

    fn revoke_grants(
        &self,
    ) -> Result<Vec<mgo_core::phase1::human::HumanActionGrant>, AndroidError> {
        self.human.revoke_grants()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_media_and_ui_are_deterministic() {
        let transport = MockAndroidTransport::new(MockFailure::None, Duration::ZERO);
        let first = transport.capture_frame(Duration::from_secs(1)).unwrap();
        let second = transport.capture_frame(Duration::from_secs(1)).unwrap();
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(second.sequence, first.sequence + 1);
        assert_eq!(first.encoding, "png");
        assert_eq!(
            transport
                .snapshot_ui_tree(Duration::from_secs(1))
                .unwrap()
                .nodes
                .len(),
            1
        );
    }

    #[test]
    fn encoder_failure_is_explicit() {
        let transport = MockAndroidTransport::new(MockFailure::Encoder, Duration::ZERO);
        assert_eq!(
            transport.capture_frame(Duration::from_secs(1)),
            Err(AndroidError::InvalidData)
        );
    }

    #[test]
    fn clipboard_round_trip_is_mock_only() {
        let transport = MockAndroidTransport::new(MockFailure::None, Duration::ZERO);
        transport
            .clipboard_set("secret", Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            transport
                .clipboard_get(Duration::from_secs(1))
                .unwrap()
                .as_deref(),
            Some("secret")
        );
        assert!(!format!("{:?}", transport.status_for_test()).contains("secret"));
    }

    #[test]
    fn mock_contract_supports_connect_observe_input_takeover_release_reconnect() {
        use mgo_core::{
            Backend,
            phase1::{
                action::SensitiveText,
                human::{
                    ActorClass, ActorIdentity, CredentialProof, HumanActionGrant,
                    HumanTakeoverCredential, HumanTakeoverRequest,
                },
                identity::{
                    ActorId, ClaimEpoch, ClaimId, CredentialId, DeviceId, Nonce, OsSessionId,
                    OsUserId, SessionId, TimestampMs,
                },
            },
        };

        let backend = MockAndroidBackend::new(MockFailure::None, Duration::ZERO);
        let descriptor = backend
            .connect_device(
                &AndroidConnectRequest {
                    device_id: MOCK_DEVICE_ID.into(),
                    transport: TransportKind::Mock,
                    endpoint: None,
                    expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
                },
                Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(descriptor.device_id, MOCK_DEVICE_ID);
        assert_eq!(descriptor.trust, TrustState::Trusted);

        let frame = backend.observe_frame(Duration::from_secs(1)).unwrap();
        assert_eq!(frame.bytes.as_slice(), MOCK_PNG);
        assert_eq!(frame.width, 1);
        assert_eq!(frame.height, 1);

        backend
            .execute(&Action::Tap { x: 0, y: 0 }, Duration::from_secs(1))
            .unwrap();
        assert_eq!(backend.calls(), 1);
        assert_eq!(backend.status().last_action.as_deref(), Some("tap"));

        let now = crate::human::now_ms();
        let actor_id = ActorId::new("human-1").unwrap();
        let os_user_id = OsUserId::new("user-1").unwrap();
        let os_session_id = OsSessionId::new("session-1").unwrap();
        let request = HumanTakeoverRequest {
            actor: ActorIdentity {
                actor_id: actor_id.clone(),
                actor_class: ActorClass::HumanBrokerVerified,
                os_user_id: Some(os_user_id.clone()),
                os_session_id: Some(os_session_id.clone()),
                harness: None,
            },
            credential: HumanTakeoverCredential {
                credential_id: CredentialId::new("credential-1").unwrap(),
                issuer: "mock-broker".into(),
                subject_actor_id: actor_id,
                nonce: Nonce::new(MOCK_HUMAN_NONCE).unwrap(),
                device_id: DeviceId::new(MOCK_DEVICE_ID).unwrap(),
                session_id: SessionId::new("session-1").unwrap(),
                claim_id: ClaimId::new("claim-1").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                os_user_id,
                os_session_id,
                issued_at: TimestampMs(now),
                expires_at: TimestampMs(now + crate::human::HUMAN_GRANT_TTL_MS),
                scope: crate::human::scope_for_actions().unwrap(),
                proof: CredentialProof::OsAttestation {
                    method: "mock".into(),
                    attestation: SensitiveText::new("mock-proof"),
                },
            },
            requested_at: TimestampMs(now),
        };
        let context = HumanTakeoverContext {
            device_id: MOCK_DEVICE_ID.into(),
            session_id: "session-1".into(),
            previous_fence_epoch: 0,
            fence_epoch: 1,
            requested_at_ms: now,
        };
        let view = backend.takeover(&request, &context).unwrap();
        assert_eq!(view.grant.fence_epoch.get(), 1);
        assert!(matches!(
            backend.validate_grant(&view.grant.grant_id, MOCK_DEVICE_ID, "session-1", 1, now,),
            Ok(HumanActionGrant {
                state: mgo_core::phase1::human::HumanGrantState::Active,
                ..
            })
        ));
        backend.release_grant(&view.grant.grant_id).unwrap();
        assert!(
            backend
                .validate_grant(&view.grant.grant_id, MOCK_DEVICE_ID, "session-1", 1, now,)
                .is_err()
        );

        backend.reconnect().unwrap();
        assert!(backend.status().online);
        assert_eq!(
            backend.connected_device_id().as_deref(),
            Some(MOCK_DEVICE_ID)
        );
    }

    #[test]
    fn encoder_failure_is_limited_to_observation_paths() {
        let transport = MockAndroidTransport::new(MockFailure::Encoder, Duration::ZERO);
        assert_eq!(
            transport.capture_frame(Duration::from_secs(1)),
            Err(AndroidError::InvalidData)
        );
        assert_eq!(
            transport.snapshot_ui_tree(Duration::from_secs(1)),
            Err(AndroidError::InvalidData)
        );
        transport
            .execute_device_input(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1))
            .unwrap();
    }

    #[test]
    fn disconnect_is_explicit_and_mock_reconnect_restores_online_state() {
        let backend = MockAndroidBackend::new(MockFailure::Disconnect, Duration::ZERO);
        assert_eq!(
            backend.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        assert!(!backend.status().online);
        backend.reconnect().unwrap();
        assert!(backend.status().online);
    }

    impl MockAndroidTransport {
        fn status_for_test(&self) -> BackendStatus {
            BackendStatus {
                name: "mock".into(),
                transport: "mock".into(),
                mock: true,
                real_device: false,
                online: true,
                action_calls: 0,
                real_transport_calls: 0,
                last_action: None,
            }
        }
    }
}
