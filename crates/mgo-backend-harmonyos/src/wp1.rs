//! Additive WP1 credential/fence adapter for the HarmonyOS mock.
//!
//! WP3/claim authority owns durable session/claim state and production audit.
//! This module does not issue authority on its own: the caller supplies the
//! current `DeviceSession` and the frozen human broker verifier. No credential
//! proof is copied into adapter state or events.

use mgo_core::{
    Action, ControlError,
    phase1::{
        ClaimScope, DeviceSession, DeviceSessionState, ErrorCode, HumanActionGrant,
        HumanActionRequest, HumanActionScope, HumanGrantState, HumanTakeoverCredential,
        HumanTakeoverDecision, HumanTakeoverRequest, HumanTakeoverVerifier,
        TakeoverFenceTransition, TimestampMs, validate_human_action, validate_takeover_decision,
        validate_takeover_transition,
    },
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{HarmonyControlSession, SessionState};

/// Errors remain inside the closed WP1 error taxonomy at this boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeoverAdapterError {
    Control(ControlError),
    Credential(HumanCredentialFailure),
    Contract(ErrorCode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanCredentialFailure {
    Invalid,
    Expired,
    Replayed,
    WrongScope,
    BrokerUnavailable,
    Revoked,
}

impl From<TakeoverAdapterError> for ErrorCode {
    fn from(value: TakeoverAdapterError) -> Self {
        match value {
            TakeoverAdapterError::Control(error) => match error {
                ControlError::InvalidLease => Self::InvalidLease,
                ControlError::HumanOwnsControl => Self::HumanActionNotAuthorized,
                ControlError::BackendUnavailable => Self::BackendError,
                ControlError::Timeout => Self::BackendTimeout,
                ControlError::DeadlineExceeded => Self::DeadlineExceeded,
                ControlError::BackendFailed => Self::BackendError,
                ControlError::Disconnected => Self::BackendDisconnected,
                ControlError::Paused => Self::InvalidRequest,
                ControlError::InvalidAction => Self::InvalidRequest,
                ControlError::ActorMismatch => Self::ActorMismatch,
            },
            TakeoverAdapterError::Credential(error) => error.into(),
            TakeoverAdapterError::Contract(error) => error,
        }
    }
}

impl From<HumanCredentialFailure> for ErrorCode {
    fn from(value: HumanCredentialFailure) -> Self {
        match value {
            Self::Invalid | Self::Expired | Self::Revoked => ErrorCode::HumanCredentialInvalid,
            Self::Replayed => ErrorCode::HumanCredentialReplayed,
            Self::WrongScope => ErrorCode::HumanCredentialWrongScope,
            Self::BrokerUnavailable => ErrorCode::BrokerUnavailable,
        }
    }
}

/// A durable journal sink must append the complete, redacted record before the
/// caller may acknowledge a takeover. Implementations must not retain proof.
pub trait TakeoverJournal: Send + Sync {
    fn append_transition(
        &self,
        request: &HumanTakeoverRequest,
        transition: &TakeoverFenceTransition,
    ) -> Result<(), ErrorCode>;
    fn append_decision(&self, decision: &HumanTakeoverDecision) -> Result<(), ErrorCode>;
}

/// Deterministic test journal; deliberately not represented as durable storage.
#[derive(Debug)]
pub struct MockTakeoverJournal {
    records: Mutex<Vec<TakeoverFenceTransition>>,
    decisions: Mutex<Vec<HumanTakeoverDecision>>,
    fail: Mutex<bool>,
}

impl Default for MockTakeoverJournal {
    fn default() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            fail: Mutex::new(false),
        }
    }
}

impl MockTakeoverJournal {
    pub fn set_failure(&self, fail: bool) {
        *self.fail.lock().expect("journal failure lock") = fail;
    }

    pub fn records(&self) -> Vec<TakeoverFenceTransition> {
        self.records.lock().expect("journal lock").clone()
    }

    pub fn decisions(&self) -> Vec<HumanTakeoverDecision> {
        self.decisions
            .lock()
            .expect("journal decisions lock")
            .clone()
    }
}

impl TakeoverJournal for MockTakeoverJournal {
    fn append_transition(
        &self,
        request: &HumanTakeoverRequest,
        transition: &TakeoverFenceTransition,
    ) -> Result<(), ErrorCode> {
        if *self.fail.lock().expect("journal failure lock") {
            return Err(ErrorCode::AuditUnavailable);
        }
        validate_takeover_decision(
            &HumanTakeoverDecision::Accepted {
                transition: transition.clone(),
            },
            request,
        )
        .map_err(|_| ErrorCode::InvalidRequest)?;
        self.records
            .lock()
            .expect("journal lock")
            .push(transition.clone());
        Ok(())
    }

    fn append_decision(&self, decision: &HumanTakeoverDecision) -> Result<(), ErrorCode> {
        if *self.fail.lock().expect("journal failure lock") {
            return Err(ErrorCode::AuditUnavailable);
        }
        self.decisions
            .lock()
            .expect("journal decisions lock")
            .push(decision.clone());
        Ok(())
    }
}

/// Mock broker verifier with atomic compare-and-consume. Production must use
/// the broker implementation with the same atomic contract, never this fixture.
#[derive(Debug, Default)]
pub struct MockHumanTakeoverVerifier {
    consumed: Mutex<std::collections::BTreeSet<String>>,
}

impl MockHumanTakeoverVerifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn consumed_count(&self) -> usize {
        self.consumed.lock().expect("nonce lock").len()
    }
}

impl HumanTakeoverVerifier for MockHumanTakeoverVerifier {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &mgo_core::phase1::CredentialExpectation,
    ) -> Result<mgo_core::phase1::VerifiedHumanIdentity, mgo_core::phase1::HumanCredentialError>
    {
        use mgo_core::phase1::HumanCredentialError;
        credential
            .validate()
            .map_err(|_| HumanCredentialError::Invalid)?;
        if expected.now < credential.issued_at || expected.now >= credential.expires_at {
            return Err(HumanCredentialError::Expired);
        }
        if expected.actor_id != credential.subject_actor_id
            || expected.device_id != credential.device_id
            || expected.session_id != credential.session_id
            || expected.claim_id != credential.claim_id
            || expected.claim_epoch != credential.claim_epoch
            || expected.os_user_id != credential.os_user_id
            || expected.os_session_id != credential.os_session_id
        {
            return Err(HumanCredentialError::Invalid);
        }
        let key = format!(
            "{}:{}:{}",
            credential.credential_id, credential.device_id, credential.session_id
        );
        let mut consumed = self.consumed.lock().expect("nonce lock");
        if !consumed.insert(key) {
            return Err(HumanCredentialError::Replayed);
        }
        Ok(mgo_core::phase1::VerifiedHumanIdentity {
            actor_id: credential.subject_actor_id.clone(),
            credential_id: credential.credential_id.clone(),
            actor_class: mgo_core::phase1::ActorClass::HumanBrokerVerified,
        })
    }
}

/// Adapter-local WP1 integration facade. It consumes the existing authority
/// types; it does not create peer pairing, remote leases, or platform authority.
pub struct Wp1HarmonySession<T: crate::HarmonyTransport> {
    control: HarmonyControlSession<T>,
    session: DeviceSession,
    claim_scope: ClaimScope,
    verifier: Arc<dyn HumanTakeoverVerifier>,
    journal: Arc<dyn TakeoverJournal>,
    grants: BTreeMap<String, HumanActionGrant>,
    grant_for_credential: BTreeMap<String, String>,
    next_grant: u64,
}

impl<T: crate::HarmonyTransport> Wp1HarmonySession<T> {
    pub fn new(
        mut control: HarmonyControlSession<T>,
        session: DeviceSession,
        claim_scope: ClaimScope,
        verifier: Arc<dyn HumanTakeoverVerifier>,
        journal: Arc<dyn TakeoverJournal>,
    ) -> Result<Self, TakeoverAdapterError> {
        session.validate().map_err(map_contract)?;
        control
            .initialize_fence_for_wp1(session.fence_epoch.get())
            .map_err(TakeoverAdapterError::Control)?;
        if session.device_id != claim_scope.device_id
            || session.claim_id != claim_scope.claim_id
            || session.claim_epoch != claim_scope.claim_epoch
        {
            return Err(contract_error(ErrorCode::StaleClaim));
        }
        Ok(Self {
            control,
            session,
            claim_scope,
            verifier,
            journal,
            grants: BTreeMap::new(),
            grant_for_credential: BTreeMap::new(),
            next_grant: 1,
        })
    }

    pub fn control(&self) -> &HarmonyControlSession<T> {
        &self.control
    }

    /// Test/bootstrap escape hatch only. Runtime callers use the guarded lifecycle
    /// methods below so recovery cannot leave the WP1 session view stale.
    #[cfg(test)]
    pub fn control_mut(&mut self) -> &mut HarmonyControlSession<T> {
        &mut self.control
    }

    pub fn discover(
        &mut self,
        timeout: Duration,
    ) -> Result<Vec<crate::DiscoveredDevice>, TakeoverAdapterError> {
        self.control
            .discover(timeout)
            .map_err(TakeoverAdapterError::Control)
    }

    pub fn connect(
        &mut self,
        device: crate::DiscoveredDevice,
        timeout: Duration,
    ) -> Result<(), TakeoverAdapterError> {
        self.control
            .connect(device, timeout)
            .map_err(TakeoverAdapterError::Control)?;
        // Reconnect does not manufacture a new wall-clock observation. The
        // authority that created the session owns last_seen_at updates.
        self.session.state = DeviceSessionState::Ready;
        Ok(())
    }

    pub fn grant_permission(&mut self, timeout: Duration) -> Result<(), TakeoverAdapterError> {
        self.control
            .grant_permission(timeout)
            .map_err(TakeoverAdapterError::Control)
    }

    pub fn pair_after_local_confirmation(
        &mut self,
        confirmed: bool,
    ) -> Result<(), TakeoverAdapterError> {
        self.control
            .pair_after_local_confirmation(confirmed)
            .map_err(TakeoverAdapterError::Control)
    }

    pub fn disconnect(&mut self, timeout: Duration) {
        self.control.disconnect(timeout);
        self.session.state = DeviceSessionState::Closed;
        self.session.fence_epoch = mgo_core::phase1::FenceEpoch::new(self.control.fence());
        self.revoke_active_grants();
    }

    pub fn permission_lost(&mut self) {
        self.session.state = DeviceSessionState::Fenced;
        self.revoke_active_grants();
    }

    fn revoke_active_grants(&mut self) {
        for grant in self.grants.values_mut() {
            if grant.state == HumanGrantState::Active {
                grant.state = HumanGrantState::Fenced;
            }
        }
    }

    pub fn session(&self) -> &DeviceSession {
        &self.session
    }

    /// Verify and consume first, then fence before issuing the grant. On journal
    /// failure the fence has already advanced: fail closed and require recovery.
    /// The journal is append-only; retries of an accepted transition are rejected
    /// by the session state rather than issuing a second grant.
    pub fn takeover(
        &mut self,
        request: &HumanTakeoverRequest,
    ) -> Result<HumanTakeoverDecision, TakeoverAdapterError> {
        request.actor.validate().map_err(map_contract)?;
        request.credential.validate().map_err(map_contract)?;
        if self.control.state() != SessionState::PermissionGranted {
            return Err(contract_error(ErrorCode::StaleSession));
        }
        if self.session.state != DeviceSessionState::Ready
            && self.session.state != DeviceSessionState::Degraded
        {
            return Ok(rejected(ErrorCode::StaleSession, &request.credential));
        }
        if request.actor.actor_class != mgo_core::phase1::ActorClass::HumanBrokerVerified
            || request.actor.actor_id != request.credential.subject_actor_id
            || request.actor.os_user_id.as_ref() != Some(&request.credential.os_user_id)
            || request.actor.os_session_id.as_ref() != Some(&request.credential.os_session_id)
        {
            return Ok(rejected(
                ErrorCode::HumanCredentialInvalid,
                &request.credential,
            ));
        }
        let expected = mgo_core::phase1::CredentialExpectation {
            actor_id: request.actor.actor_id.clone(),
            device_id: request.credential.device_id.clone(),
            session_id: request.credential.session_id.clone(),
            claim_id: request.credential.claim_id.clone(),
            claim_epoch: request.credential.claim_epoch,
            os_user_id: request.credential.os_user_id.clone(),
            os_session_id: request.credential.os_session_id.clone(),
            now: request.requested_at,
        };
        let identity = self
            .verifier
            .verify_and_consume(&request.credential, &expected)
            .map_err(|error| {
                TakeoverAdapterError::Credential(match error {
                    mgo_core::phase1::HumanCredentialError::Invalid => {
                        HumanCredentialFailure::Invalid
                    }
                    mgo_core::phase1::HumanCredentialError::Expired => {
                        HumanCredentialFailure::Expired
                    }
                    mgo_core::phase1::HumanCredentialError::Replayed => {
                        HumanCredentialFailure::Replayed
                    }
                    mgo_core::phase1::HumanCredentialError::WrongScope => {
                        HumanCredentialFailure::WrongScope
                    }
                    mgo_core::phase1::HumanCredentialError::BrokerUnavailable => {
                        HumanCredentialFailure::BrokerUnavailable
                    }
                    mgo_core::phase1::HumanCredentialError::Revoked => {
                        HumanCredentialFailure::Revoked
                    }
                })
            })?;
        if identity.actor_id != request.actor.actor_id
            || identity.credential_id != request.credential.credential_id
        {
            return Err(contract_error(ErrorCode::HumanCredentialInvalid));
        }
        let previous = self.session.fence_epoch;
        let fence = previous.next().map_err(map_contract)?;
        // Commit in the existing device adapter before constructing any grant.
        self.control.advance_fence_for_wp1(fence.get())?;
        self.session.fence_epoch = fence;
        self.session.state = DeviceSessionState::Degraded;
        let committed_at = request.requested_at;
        let grant = HumanActionGrant {
            grant_id: mgo_core::phase1::GrantId::new(format!("mock-grant-{}", self.next_grant))
                .map_err(map_contract)?,
            credential_id: request.credential.credential_id.clone(),
            actor_id: identity.actor_id,
            device_id: request.credential.device_id.clone(),
            session_id: request.credential.session_id.clone(),
            claim_id: request.credential.claim_id.clone(),
            claim_epoch: request.credential.claim_epoch,
            fence_epoch: fence,
            os_user_id: request.credential.os_user_id.clone(),
            os_session_id: request.credential.os_session_id.clone(),
            issued_at: committed_at,
            expires_at: request.credential.expires_at,
            scope: request.credential.scope.clone(),
            state: HumanGrantState::Active,
            revoked_at: None,
        };
        grant.validate().map_err(map_contract)?;
        self.next_grant = self
            .next_grant
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)
            .map_err(contract_error)?;
        let transition = TakeoverFenceTransition {
            credential_id: request.credential.credential_id.clone(),
            actor: request.actor.clone(),
            previous_fence_epoch: previous,
            fence_epoch: fence,
            queued_ai_removed: 0,
            cancellation_requested: true,
            committed_at,
            grant: grant.clone(),
        };
        validate_takeover_transition(&transition).map_err(map_contract)?;
        let decision = HumanTakeoverDecision::Accepted {
            transition: transition.clone(),
        };
        validate_takeover_decision(&decision, request).map_err(map_contract)?;
        // The production journal append must complete before acknowledgement.
        self.journal
            .append_transition(request, &transition)
            .map_err(contract_error)?;
        self.journal
            .append_decision(&decision)
            .map_err(contract_error)?;
        let key = grant.grant_id.as_str().to_owned();
        self.grant_for_credential
            .insert(grant.credential_id.as_str().to_owned(), key.clone());
        self.grants.insert(key, grant);
        Ok(decision)
    }

    pub fn grant(&self, grant_id: &str) -> Option<&HumanActionGrant> {
        self.grants.get(grant_id)
    }

    /// Admission is revalidated against the current claim/session/fence and the
    /// frozen `validate_human_action`; the platform port receives only device actions.
    pub fn human_input(
        &mut self,
        request: &HumanActionRequest,
        now: TimestampMs,
        timeout: Duration,
    ) -> Result<(), TakeoverAdapterError> {
        let grant = self
            .grants
            .get(request.grant_id.as_str())
            .cloned()
            .ok_or(ErrorCode::HumanActionNotAuthorized)
            .map_err(contract_error)?;
        validate_human_action(request, &grant, &self.session, &self.claim_scope, now)
            .map_err(|error| contract_error(error.into()))?;
        let action = to_device_action(&request.action)?;
        self.control
            .human_input_for_wp1(&action, timeout)
            .map_err(TakeoverAdapterError::Control)
    }

    /// Fence and revoke all outstanding grants. Releasing does not reuse a grant.
    pub fn release_human(&mut self) -> Result<(), TakeoverAdapterError> {
        self.control
            .release_human()
            .map_err(TakeoverAdapterError::Control)?;
        let fence = mgo_core::phase1::FenceEpoch::new(self.control.fence());
        self.session.fence_epoch = fence;
        self.session.state = DeviceSessionState::Ready;
        self.revoke_active_grants();
        Ok(())
    }
}

fn map_contract(error: mgo_core::phase1::ContractError) -> TakeoverAdapterError {
    match error {
        mgo_core::phase1::ContractError::StaleFence => contract_error(ErrorCode::StaleFence),
        mgo_core::phase1::ContractError::InvalidScope => contract_error(ErrorCode::InvalidScope),
        _ => contract_error(ErrorCode::InvalidRequest),
    }
}

fn contract_error(error: ErrorCode) -> TakeoverAdapterError {
    TakeoverAdapterError::Contract(error)
}

fn rejected(error: ErrorCode, credential: &HumanTakeoverCredential) -> HumanTakeoverDecision {
    HumanTakeoverDecision::Rejected {
        error,
        credential_id: Some(credential.credential_id.clone()),
    }
}

fn to_device_action(
    action: &mgo_core::phase1::ActionPayload,
) -> Result<Action, TakeoverAdapterError> {
    use mgo_core::phase1::ActionPayload;
    Ok(match action {
        ActionPayload::Tap { x, y } => Action::Tap { x: *x, y: *y },
        ActionPayload::Swipe { x1, y1, x2, y2 } => Action::Swipe {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        },
        ActionPayload::InputText { text } => Action::InputText {
            text: text.expose_to_authenticated_adapter().to_owned(),
        },
        ActionPayload::PressKey { key } => Action::PressKey {
            key: key.expose_to_authenticated_adapter().to_owned(),
        },
        ActionPayload::UiReference { .. } | ActionPayload::LaunchApp { .. } => {
            return Err(contract_error(ErrorCode::UnsupportedCapability));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        ActionPayload, ActorClass, ActorIdentity, BackendInstanceId, BootId, CapabilityRevision,
        CapabilitySnapshot, ClaimEpoch, ClaimId, CredentialProof, DaemonInstanceId, DeviceId,
        FenceEpoch, HumanActionKind, Nonce, OsSessionId, OsUserId,
        ProtocolVersion as Wp1ProtocolVersion, SensitiveText, SessionGeneration, SessionId,
        TransportGeneration,
    };
    use std::collections::BTreeMap;

    const DEVICE: &str = "harmonyos-mock-device";
    const SESSION: &str = "harmonyos-mock-session";
    const CLAIM: &str = "harmonyos-mock-claim";

    fn request() -> HumanTakeoverRequest {
        let scope = HumanActionScope::new(vec![HumanActionKind::Tap]).unwrap();
        HumanTakeoverRequest {
            actor: ActorIdentity {
                actor_id: mgo_core::phase1::ActorId::new("human-1").unwrap(),
                actor_class: ActorClass::HumanBrokerVerified,
                os_user_id: Some(OsUserId::new("user-1").unwrap()),
                os_session_id: Some(OsSessionId::new("os-session-1").unwrap()),
                harness: None,
            },
            credential: HumanTakeoverCredential {
                credential_id: mgo_core::phase1::CredentialId::new("credential-1").unwrap(),
                issuer: "mock-broker".into(),
                subject_actor_id: mgo_core::phase1::ActorId::new("human-1").unwrap(),
                nonce: Nonce::new("nonce-0000000000000001").unwrap(),
                device_id: DeviceId::new(DEVICE).unwrap(),
                session_id: SessionId::new(SESSION).unwrap(),
                claim_id: ClaimId::new(CLAIM).unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                os_user_id: OsUserId::new("user-1").unwrap(),
                os_session_id: OsSessionId::new("os-session-1").unwrap(),
                issued_at: TimestampMs(1_000),
                expires_at: TimestampMs(10_000),
                scope,
                proof: CredentialProof::BrokerSignature {
                    key_id: "mock-key".into(),
                    signature: SensitiveText::new("mock-proof-not-retained"),
                },
            },
            requested_at: TimestampMs(2_000),
        }
    }

    fn fixture() -> (
        Wp1HarmonySession<crate::MockHarmonyTransport>,
        Arc<MockTakeoverJournal>,
        Arc<MockHumanTakeoverVerifier>,
    ) {
        let control = crate::HarmonyControlSession::new(crate::MockHarmonyTransport::new(
            crate::TransportFailure::None,
        ));
        let device_id = DeviceId::new(DEVICE).unwrap();
        let session_id = SessionId::new(SESSION).unwrap();
        let session = DeviceSession {
            session_id: session_id.clone(),
            device_id: device_id.clone(),
            daemon_boot_id: BootId::new("boot-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
            claim_id: ClaimId::new(CLAIM).unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            session_generation: SessionGeneration::new(1),
            protocol_version: Wp1ProtocolVersion::CURRENT,
            capabilities: CapabilitySnapshot {
                device_id: device_id.clone(),
                session_id,
                revision: CapabilityRevision::new(1),
                records: BTreeMap::new(),
            },
            fence_epoch: FenceEpoch::new(1),
            created_at: TimestampMs(1),
            last_seen_at: TimestampMs(1),
            state: DeviceSessionState::Ready,
        };
        let claim_scope = ClaimScope {
            device_id,
            claim_id: ClaimId::new(CLAIM).unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
            os_user_id: OsUserId::new("user-1").unwrap(),
            os_session_id: OsSessionId::new("os-session-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
        };
        let verifier = Arc::new(MockHumanTakeoverVerifier::new());
        let journal = Arc::new(MockTakeoverJournal::default());
        let session = Wp1HarmonySession::new(
            control,
            session,
            claim_scope,
            verifier.clone(),
            journal.clone(),
        )
        .unwrap();
        (session, journal, verifier)
    }

    fn permission(session: &mut Wp1HarmonySession<crate::MockHarmonyTransport>) {
        let timeout = Duration::from_secs(1);
        let device = session.control_mut().discover(timeout).unwrap().remove(0);
        session
            .control_mut()
            .pair_after_local_confirmation(true)
            .unwrap();
        session.control_mut().connect(device, timeout).unwrap();
        session.control_mut().grant_permission(timeout).unwrap();
    }

    #[test]
    fn wp1_takeover_verifies_consumes_fences_then_issues_grant() {
        let (mut session, journal, verifier) = fixture();
        permission(&mut session);
        let request = request();
        let decision = session.takeover(&request).unwrap();
        let HumanTakeoverDecision::Accepted { transition } = &decision else {
            panic!("expected accepted decision");
        };
        assert_eq!(transition.previous_fence_epoch, FenceEpoch::new(1));
        assert_eq!(transition.fence_epoch, FenceEpoch::new(2));
        assert_eq!(transition.grant.issued_at, transition.committed_at);
        assert_eq!(verifier.consumed_count(), 1);
        assert_eq!(journal.records().len(), 1);
        assert_eq!(journal.decisions().len(), 1);
        assert!(!format!("{journal:?}").contains("mock-proof-not-retained"));
        let context = crate::RequestContext {
            request_id: "ai-after-takeover".into(),
            correlation_id: "ai-after-takeover".into(),
            idempotency_key: None,
        };
        assert_eq!(
            session.control_mut().input(
                &context,
                &Action::Tap { x: 1, y: 2 },
                Duration::from_secs(1)
            ),
            Err(ControlError::HumanOwnsControl)
        );
        let grant_id = transition.grant.grant_id.clone();
        let human = HumanActionRequest {
            grant_id: grant_id.clone(),
            actor: request.actor.clone(),
            action: ActionPayload::Tap { x: 7, y: 8 },
            expected_fence_epoch: FenceEpoch::new(2),
        };
        session
            .human_input(&human, TimestampMs(2_001), Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            session.human_input(&human, TimestampMs(2_002), Duration::from_secs(1)),
            Err(TakeoverAdapterError::Control(ControlError::InvalidLease))
        );
        session.release_human().unwrap();
        assert_eq!(
            session.grant(grant_id.as_str()).unwrap().state,
            HumanGrantState::Fenced
        );
        assert_eq!(
            session.takeover(&request).unwrap_err(),
            TakeoverAdapterError::Credential(HumanCredentialFailure::Replayed)
        );
        assert!(!format!("{request:?}").contains("mock-proof-not-retained"));
    }

    #[test]
    fn journal_failure_fences_without_acknowledging_a_grant() {
        let (mut session, journal, _) = fixture();
        permission(&mut session);
        journal.set_failure(true);
        assert_eq!(
            session.takeover(&request()),
            Err(TakeoverAdapterError::Contract(ErrorCode::AuditUnavailable))
        );
        assert_eq!(session.control().state(), SessionState::HumanOwnsControl);
        assert!(journal.decisions().is_empty());
        let context = crate::RequestContext {
            request_id: "after-journal-failure".into(),
            correlation_id: "after-journal-failure".into(),
            idempotency_key: None,
        };
        assert_eq!(
            session.control_mut().input(
                &context,
                &Action::Tap { x: 1, y: 2 },
                Duration::from_secs(1)
            ),
            Err(ControlError::HumanOwnsControl)
        );
    }

    #[test]
    fn stale_scope_is_rejected_before_any_fence_or_grant() {
        let (mut session, journal, verifier) = fixture();
        permission(&mut session);
        let mut wrong = request();
        wrong.credential.device_id = DeviceId::new("another-device").unwrap();
        assert_eq!(
            session.takeover(&wrong),
            Err(TakeoverAdapterError::Credential(
                HumanCredentialFailure::Invalid
            ))
        );
        assert_eq!(session.control().fence(), 1);
        assert_eq!(verifier.consumed_count(), 0);
        assert!(journal.records().is_empty());
    }
}
