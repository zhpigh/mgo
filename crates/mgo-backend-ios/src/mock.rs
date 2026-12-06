use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
use std::collections::HashSet;

use mgo_peer::pairing::{
    Capability as PeerCapability, Direction, Grants, MockKey, PairState, PairingAuthority,
    PeerIdentity, ProtocolVersion, VersionWindow,
};
use sha2::{Digest, Sha256};

use crate::{IosError, adapter::IosAdapter, model::*};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockFailure {
    None,
    PermissionDenied,
    TransportDisconnected,
    InputTimeout,
    HumanTakeoverBeginFailed,
}

#[derive(Debug, Clone)]
pub struct MockIosConfig {
    pub expected_pairing_code: String,
    pub failure: MockFailure,
}

impl Default for MockIosConfig {
    fn default() -> Self {
        Self {
            expected_pairing_code: "mgo-ios-mock-pair".into(),
            failure: MockFailure::None,
        }
    }
}

struct MockState {
    clock_ms: u64,
    next_attempt: u64,
    next_session: u64,
    pairing: PairingAuthority,
    pairing_id: Option<String>,
    session: Option<IosSession>,
    clipboard: String,
    frame_sequence: u64,
    tree_revision: u64,
    last_action: Option<String>,
    human_grant: Option<(String, u64)>,
    shutdown: bool,
}

pub struct MockIosAdapter {
    config: MockIosConfig,
    state: Mutex<MockState>,
    cancelled: Arc<AtomicBool>,
}

impl MockIosAdapter {
    pub fn new(config: MockIosConfig) -> Self {
        Self {
            config,
            state: Mutex::new(MockState {
                clock_ms: 1_700_000_000_000,
                next_attempt: 0,
                next_session: 0,
                pairing: PairingAuthority::default(),
                pairing_id: None,
                session: None,
                clipboard: String::new(),
                frame_sequence: 0,
                tree_revision: 0,
                last_action: None,
                human_grant: None,
                shutdown: false,
            }),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn deterministic() -> Self {
        Self::new(MockIosConfig::default())
    }

    #[cfg(test)]
    pub(crate) fn human_grant_for_test(&self) -> Option<(String, u64)> {
        self.state.lock().unwrap().human_grant.clone()
    }

    fn tick(state: &mut MockState) -> u64 {
        state.clock_ms = state.clock_ms.saturating_add(1);
        state.clock_ms
    }

    fn ensure_live(state: &MockState) -> Result<(), IosError> {
        if state.shutdown {
            Err(IosError::Closed)
        } else {
            Ok(())
        }
    }

    fn peer_computer() -> PeerIdentity {
        PeerIdentity::new("mgo-host", "org.mgo.mock-host").expect("fixture identity")
    }

    fn peer_phone(device_id: &str) -> PeerIdentity {
        PeerIdentity::new(device_id, "org.mgo.mock-phone").expect("validated mock device identity")
    }

    fn active_pair(
        state: &MockState,
        device_id: &str,
        pairing_id: &str,
    ) -> Result<ProtocolVersion, IosError> {
        let expected_device = "ios-mock-1";
        if device_id != expected_device {
            return Err(IosError::InvalidRequest);
        }
        if state.pairing_id.as_deref() != Some(pairing_id) {
            return Err(IosError::PairingRequired);
        }
        let record = state
            .pairing
            .get(pairing_id)
            .ok_or(IosError::PairingRequired)?;
        if record.state != PairState::Active || record.phone != Self::peer_phone(device_id) {
            return Err(IosError::PairingRequired);
        }
        if !record.allows(
            Direction::ComputerToPhone,
            PeerCapability::Input,
            state.clock_ms,
        ) || !record.allows(
            Direction::PhoneToComputer,
            PeerCapability::Observation,
            state.clock_ms,
        ) {
            return Err(IosError::PermissionDenied);
        }
        Ok(record.negotiated_version)
    }

    fn require_session<'a>(
        state: &'a mut MockState,
        device_id: &str,
        session_id: u64,
    ) -> Result<&'a mut IosSession, IosError> {
        let session = state.session.as_mut().ok_or(IosError::PairingRequired)?;
        if session.device_id != device_id || session.session_id != session_id || !session.connected
        {
            return Err(IosError::StaleSession);
        }
        Ok(session)
    }

    fn require_input_permission(session: &IosSession) -> Result<(), IosError> {
        if session.input_permission != PermissionState::Granted {
            return Err(IosError::PermissionDenied);
        }
        Ok(())
    }

    fn version_string(version: ProtocolVersion) -> String {
        format!("{}.{}", version.major, version.minor)
    }
}

impl IosAdapter for MockIosAdapter {
    fn is_mock(&self) -> bool {
        true
    }

    fn capability_matrix(&self) -> Vec<CapabilityRecord> {
        [
            IosCapability::Discovery,
            IosCapability::TrustedLocalPairing,
            IosCapability::ScreenObservation,
            IosCapability::UiTree,
            IosCapability::TouchInput,
            IosCapability::KeyInput,
            IosCapability::TextInput,
            IosCapability::ClipboardRead,
            IosCapability::ClipboardWrite,
            IosCapability::HumanTakeover,
        ]
        .into_iter()
        .map(CapabilityRecord::mock)
        .collect()
    }

    fn discover(&self, timeout: Duration) -> Result<Vec<IosDeviceDescriptor>, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let trust = match state
            .pairing_id
            .as_deref()
            .and_then(|id| state.pairing.get(id))
        {
            Some(record)
                if record.state == PairState::Active && record.expires_at_ms > state.clock_ms =>
            {
                TrustState::Trusted
            }
            Some(record) if matches!(record.state, PairState::Revoked | PairState::Expired) => {
                TrustState::Revoked
            }
            _ => TrustState::PairingRequired,
        };
        Ok(vec![IosDeviceDescriptor {
            device_id: "ios-mock-1".into(),
            display_name: "Deterministic iPhone Mock".into(),
            transport: TransportKind::Mock,
            online: true,
            trust,
            protocol_version: "1.0".into(),
        }])
    }

    fn begin_pairing(
        &self,
        request: &PairingRequest,
        timeout: Duration,
    ) -> Result<PairingChallenge, IosError> {
        if timeout.is_zero() || request.device_id != "ios-mock-1" {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        state.next_attempt = state.next_attempt.saturating_add(1);
        let now = Self::tick(&mut state);
        let nonce = format!("ios-pair-nonce-{:016x}", state.next_attempt);
        state
            .pairing
            .begin(nonce.clone(), now, 60_000)
            .map_err(|_| IosError::PairingFailed)?;
        let proof = Sha256::digest(format!("{nonce}|{}", request.pairing_code.expose()).as_bytes());
        let expected =
            Sha256::digest(format!("{nonce}|{}", self.config.expected_pairing_code).as_bytes());
        let computer = Self::peer_computer();
        let phone = Self::peer_phone(&request.device_id);
        let mut grants = BTreeMap::new();
        grants.insert(
            Direction::ComputerToPhone,
            Grants::only([PeerCapability::Input, PeerCapability::Clipboard]),
        );
        grants.insert(
            Direction::PhoneToComputer,
            Grants::only([PeerCapability::Observation, PeerCapability::Clipboard]),
        );
        let id = state
            .pairing
            .authenticate(
                &nonce,
                &computer,
                &computer,
                phone,
                &proof,
                &expected,
                VersionWindow {
                    major: request.version.major,
                    min_minor: request.version.min_minor,
                    max_minor: request.version.max_minor,
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0,
                },
                grants,
                MockKey::fixture(0x5a),
                now,
                300_000,
            )
            .map_err(|error| match error {
                mgo_peer::pairing::PairingError::IncompatibleVersion => {
                    IosError::VersionIncompatible
                }
                _ => IosError::PairingFailed,
            })?;
        state.pairing_id = Some(id.clone());
        state.session = None;
        state.human_grant = None;
        self.cancelled.store(false, Ordering::SeqCst);
        let record = state.pairing.get(&id).ok_or(IosError::BackendFailed)?;
        Ok(PairingChallenge {
            pairing_id: id,
            expires_at_ms: record.expires_at_ms,
            negotiated_version: Self::version_string(record.negotiated_version),
            state: "awaiting_confirmation".into(),
        })
    }

    fn confirm_pairing(
        &self,
        device_id: &str,
        pairing_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() || device_id != "ios-mock-1" {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let now = Self::tick(&mut state);
        let computer = Self::peer_computer();
        let phone = Self::peer_phone(device_id);
        state
            .pairing
            .confirm(pairing_id, &computer, now)
            .map_err(|_| IosError::PairingFailed)?;
        state
            .pairing
            .confirm(pairing_id, &phone, now)
            .map_err(|_| IosError::PairingFailed)?;
        Ok(())
    }

    fn connect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let negotiated = Self::active_pair(&state, device_id, pairing_id)?;
        if negotiated.major != version.major
            || negotiated.minor < version.min_minor
            || negotiated.minor > version.max_minor
        {
            return Err(IosError::VersionMismatch);
        }
        state.next_session = state.next_session.saturating_add(1);
        let session = IosSession {
            device_id: device_id.into(),
            session_id,
            generation: state.next_session,
            protocol_version: Self::version_string(negotiated),
            connected: true,
            screen_permission: PermissionState::NotRequested,
            accessibility_permission: PermissionState::NotRequested,
            input_permission: PermissionState::NotRequested,
            clipboard_permission: PermissionState::NotRequested,
        };
        state.session = Some(session.clone());
        self.cancelled.store(false, Ordering::SeqCst);
        Ok(session)
    }

    fn set_permission(
        &self,
        device_id: &str,
        session_id: u64,
        permission: Permission,
        decision: PermissionDecision,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        if self.config.failure == MockFailure::PermissionDenied
            && decision == PermissionDecision::Grant
        {
            return Err(IosError::PermissionDenied);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let session = Self::require_session(&mut state, device_id, session_id)?;
        let next = match decision {
            PermissionDecision::Grant => PermissionState::Granted,
            PermissionDecision::Deny => PermissionState::Denied,
            PermissionDecision::Revoke => PermissionState::Revoked,
        };
        match permission {
            Permission::ScreenRecording => session.screen_permission = next,
            Permission::Accessibility => session.accessibility_permission = next,
            Permission::DeviceInput => session.input_permission = next,
            Permission::Clipboard => session.clipboard_permission = next,
        }
        if decision == PermissionDecision::Grant {
            self.cancelled.store(false, Ordering::SeqCst);
        }
        Ok(session.clone())
    }

    fn observe(
        &self,
        binding: &LeaseBinding,
        kind: ObservationKind,
        timeout: Duration,
    ) -> Result<serde_json::Value, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let now = Self::tick(&mut state);
        let session = Self::require_session(&mut state, &binding.device_id, binding.session_id)?;
        if self.config.failure == MockFailure::TransportDisconnected {
            session.connected = false;
            return Err(IosError::TransportDisconnected);
        }
        match kind {
            ObservationKind::Frame => {
                if session.screen_permission != PermissionState::Granted {
                    return Err(IosError::PermissionDenied);
                }
                state.frame_sequence = state.frame_sequence.saturating_add(1);
                let frame = IosFrame {
                    sequence: state.frame_sequence,
                    width: 4,
                    height: 4,
                    encoding: "mock-rgba8".into(),
                    captured_at_ms: now,
                    bytes: [0x4d, 0x47, 0x4f, 0xff].repeat(16),
                };
                frame.validate()?;
                serde_json::to_value(frame).map_err(|_| IosError::InvalidData)
            }
            ObservationKind::UiTree => {
                if session.accessibility_permission != PermissionState::Granted {
                    return Err(IosError::PermissionDenied);
                }
                state.tree_revision = state.tree_revision.saturating_add(1);
                let tree = IosUiTree {
                    revision: state.tree_revision,
                    captured_at_ms: now,
                    nodes: vec![UiNode {
                        node_id: format!("mock-node-{}", state.tree_revision),
                        role: "button".into(),
                        bounds: [0, 0, 4, 4],
                        text: Some("Mock button".into()),
                        actionable: true,
                    }],
                };
                tree.validate()?;
                serde_json::to_value(tree).map_err(|_| IosError::InvalidData)
            }
        }
    }

    fn execute_device_input(
        &self,
        request: &DeviceInputRequest,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        validate_device_input(&request.action)?;
        checked_timeout(request.timeout_ms)?;
        if self.config.failure == MockFailure::InputTimeout {
            return Err(IosError::Timeout);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let (device_id, session_id) = match &request.authority {
            InputAuthority::AiLease(binding) => (&binding.device_id, binding.session_id),
            InputAuthority::HumanGrant {
                device_id,
                session_id,
                grant_id,
                fence,
            } => {
                if state
                    .human_grant
                    .as_ref()
                    .is_none_or(|(current_id, current_fence)| {
                        current_id != grant_id || *current_fence != *fence
                    })
                {
                    return Err(IosError::HumanActionNotAuthorized);
                }
                (device_id, *session_id)
            }
        };
        let session = Self::require_session(&mut state, device_id, session_id)?;
        Self::require_input_permission(session)?;
        if self.config.failure == MockFailure::TransportDisconnected {
            session.connected = false;
            return Err(IosError::TransportDisconnected);
        }
        let cancelled_before = self.cancelled.swap(false, Ordering::SeqCst);
        if cancelled_before && matches!(&request.authority, InputAuthority::AiLease(_)) {
            return Err(IosError::Cancelled);
        }
        state.last_action = Some(request.action.kind().into());
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(IosError::OutcomeUnknown);
        }
        Ok(())
    }

    fn clipboard_get(
        &self,
        binding: &LeaseBinding,
        timeout: Duration,
    ) -> Result<Option<String>, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let session = Self::require_session(&mut state, &binding.device_id, binding.session_id)?;
        if session.clipboard_permission != PermissionState::Granted {
            return Err(IosError::PermissionDenied);
        }
        Ok(Some(state.clipboard.clone()))
    }

    fn clipboard_set(
        &self,
        binding: &LeaseBinding,
        content: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() || content.len() > MAX_CLIPBOARD_BYTES {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let session = Self::require_session(&mut state, &binding.device_id, binding.session_id)?;
        if session.clipboard_permission != PermissionState::Granted {
            return Err(IosError::PermissionDenied);
        }
        state.clipboard = content.into();
        Ok(())
    }

    fn begin_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        fence: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        Self::require_session(&mut state, device_id, session_id)?;
        state.human_grant = Some((grant_id.into(), fence));
        self.cancelled.store(true, Ordering::SeqCst);
        if self.config.failure == MockFailure::HumanTakeoverBeginFailed {
            // Model an adapter that applied authority before its response was
            // lost. Runtime rollback must still clear this state.
            return Err(IosError::Timeout);
        }
        Ok(())
    }

    fn end_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        Self::require_session(&mut state, device_id, session_id)?;
        if state
            .human_grant
            .as_ref()
            .is_none_or(|(current_id, _)| current_id != grant_id)
        {
            return Err(IosError::HumanActionNotAuthorized);
        }
        state.human_grant = None;
        self.cancelled.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn clear_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        Self::require_session(&mut state, device_id, session_id)?;
        state.human_grant = None;
        self.cancelled.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn reconnect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.state.lock().unwrap();
        Self::ensure_live(&state)?;
        let negotiated = Self::active_pair(&state, device_id, pairing_id)?;
        if negotiated.major != version.major
            || negotiated.minor < version.min_minor
            || negotiated.minor > version.max_minor
        {
            return Err(IosError::VersionMismatch);
        }
        let previous = state.session.clone().ok_or(IosError::StaleSession)?;
        state.next_session = state.next_session.saturating_add(1);
        state.session = Some(IosSession {
            session_id,
            generation: previous.generation.saturating_add(1),
            connected: true,
            ..previous
        });
        state.human_grant = None;
        self.cancelled.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn current_session(&self, device_id: &str) -> Option<IosSession> {
        let state = self.state.lock().unwrap();
        if state.shutdown {
            return None;
        }
        state
            .session
            .as_ref()
            .filter(|s| s.device_id == device_id)
            .cloned()
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn clear_cancellation(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    fn shutdown(&self) -> Result<(), IosError> {
        self.state.lock().unwrap().shutdown = true;
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(test)]
pub struct MockHumanVerifier {
    expected_id: String,
    expected_proof: String,
    consumed: Mutex<HashSet<String>>,
}

#[cfg(test)]
impl MockHumanVerifier {
    pub fn fixture() -> Self {
        Self {
            expected_id: "human-fixture".into(),
            expected_proof: "human-fixture-proof".into(),
            consumed: Mutex::new(HashSet::new()),
        }
    }
}

#[cfg(test)]
impl crate::adapter::HumanTakeoverVerifier for MockHumanVerifier {
    fn verify_and_consume(
        &self,
        credential: &HumanCredential,
        scope: &crate::adapter::HumanCredentialScope,
    ) -> Result<(), IosError> {
        if scope.device_id.is_empty() || scope.session_id == 0 {
            return Err(IosError::HumanCredentialInvalid);
        }
        if credential.credential_id != self.expected_id
            || credential.proof.expose() != self.expected_proof
        {
            return Err(IosError::HumanCredentialInvalid);
        }
        let mut consumed = self.consumed.lock().unwrap();
        if !consumed.insert(credential.credential_id.clone()) {
            return Err(IosError::HumanCredentialReplayed);
        }
        Ok(())
    }
}

#[cfg(test)]
pub struct DenyAllHumanVerifier;
#[cfg(test)]
impl crate::adapter::HumanTakeoverVerifier for DenyAllHumanVerifier {
    fn verify_and_consume(
        &self,
        _: &HumanCredential,
        _: &crate::adapter::HumanCredentialScope,
    ) -> Result<(), IosError> {
        Err(IosError::BrokerUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use mgo_core::Action;

    use super::*;

    fn pair(adapter: &MockIosAdapter) -> (String, IosSession) {
        let timeout = Duration::from_millis(1000);
        let challenge = adapter
            .begin_pairing(
                &PairingRequest {
                    device_id: "ios-mock-1".into(),
                    pairing_code: SecretString::new("mgo-ios-mock-pair").unwrap(),
                    version: IosVersionWindow::default(),
                },
                timeout,
            )
            .unwrap();
        adapter
            .confirm_pairing("ios-mock-1", &challenge.pairing_id, timeout)
            .unwrap();
        let session = adapter
            .connect(
                "ios-mock-1",
                &challenge.pairing_id,
                7,
                IosVersionWindow::default(),
                timeout,
            )
            .unwrap();
        (challenge.pairing_id, session)
    }

    #[test]
    fn confirmation_rejects_an_unvalidated_device_identity() {
        let adapter = MockIosAdapter::deterministic();
        let (pairing_id, _) = pair(&adapter);
        assert_eq!(
            adapter.confirm_pairing("invalid|device", &pairing_id, Duration::from_millis(1000),),
            Err(IosError::InvalidRequest)
        );
    }

    #[test]
    fn reconnect_clears_the_previous_human_grant() {
        let adapter = MockIosAdapter::deterministic();
        let (pairing_id, session) = pair(&adapter);
        adapter
            .set_permission(
                &session.device_id,
                session.session_id,
                Permission::DeviceInput,
                PermissionDecision::Grant,
                Duration::from_millis(1000),
            )
            .unwrap();
        adapter
            .begin_human_takeover(
                &session.device_id,
                session.session_id,
                "old-grant",
                1,
                Duration::from_millis(1000),
            )
            .unwrap();
        assert_eq!(
            adapter.human_grant_for_test(),
            Some(("old-grant".to_owned(), 1)),
            "the mock must hold the human grant before the reconnect"
        );
        adapter
            .reconnect(
                &session.device_id,
                &pairing_id,
                session.session_id,
                IosVersionWindow::default(),
                Duration::from_millis(1000),
            )
            .unwrap();
        assert_eq!(
            adapter.human_grant_for_test(),
            None,
            "a reconnect must clear the previous human grant"
        );
        let request = DeviceInputRequest {
            authority: InputAuthority::HumanGrant {
                device_id: session.device_id.clone(),
                session_id: session.session_id,
                grant_id: "old-grant".into(),
                fence: 1,
            },
            action: Action::Tap { x: 1, y: 2 },
            timeout_ms: 1000,
            request_id: "mock-reconnect-human".into(),
            correlation_id: "mock-reconnect-human".into(),
        };
        assert_eq!(
            adapter.execute_device_input(&request, Duration::from_millis(1000)),
            Err(IosError::HumanActionNotAuthorized)
        );
    }
}
