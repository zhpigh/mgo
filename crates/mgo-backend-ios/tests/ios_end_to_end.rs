//! Mock end-to-end iPhone control and failure-recovery regressions.
//!
//! Each test installs the deterministic [`MockIosAdapter`] behind the daemon's
//! real `IosInputAdapter` and drives the real `SessionRuntime`
//! (`open_claimed_session` → `submit_ai` / `emergency_fence` →
//! `dispatch_next`). The shared `mgo-daemon` authority remains the only
//! claim/session/fence/idempotency owner; this crate contributes platform I/O
//! only, and the frozen `mgo-core` validators are used unchanged.
//!
//! Everything here is mock-only. No real iPhone, simulator, credential,
//! transport, account or external service is touched, and passing these tests
//! is never real-device evidence.
//!
//! This lives in the crate's `tests/` integration target rather than an inline
//! `#[cfg(test)]` module. `mgo-daemon` is a normal dependency of this crate and
//! a dev-dependency here, so the dev-dependency cycle `mgo-backend-ios ->
//! mgo-daemon -> mgo-backend-ios` makes the library unit-test target and the
//! daemon's normal dependency two distinct crate instances. Platform types from
//! one instance do not satisfy the adapter bounds of the other. The integration
//! target links a single build of this crate, so the real `IosInputAdapter`
//! over the real `MockIosAdapter` can be installed behind `SessionRuntime`.
//! (The Android and HarmonyOS regressions hit the same constraint and are also
//! integration targets.)

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use mgo_backend_ios::{
    CapabilityRecord, DeviceInputRequest, InputAuthority, IosAdapter, IosDeviceDescriptor,
    IosError, IosSession, IosVersionWindow, LeaseBinding, MockIosAdapter, ObservationKind,
    PairingChallenge, PairingRequest, Permission, PermissionDecision, SecretString,
};
use mgo_core::{
    Action,
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        action::{ActionEnvelope, ActionPayload, Deadline},
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState},
        capability::{EvidenceKind, EvidenceReference, Sha256},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::ErrorCode,
        human::{
            ActorIdentity, CredentialExpectation, EmergencyFenceDecision, EmergencyFenceRequest,
            HumanCredentialError, HumanTakeoverCredential, HumanTakeoverVerifier,
            VerifiedHumanIdentity,
        },
        idempotency::{IdempotencyAuthorityError, IdempotencyRetention},
        identity::{
            ActorId, BackendInstanceId, BootId, CapabilityRevision, ClaimId, CorrelationId,
            DaemonInstanceId, DeviceId, EvidenceId, FenceEpoch, IdempotencyKey, MonotonicMillis,
            OperationId, OsSessionId, OsUserId, RequestId, SessionGeneration, SessionId, TargetId,
            TargetLineageId, TimestampMs, TransportGeneration,
        },
        result::{OperationOutcome, OperationState, WasDispatched},
        session::{DeviceSession, DeviceSessionState},
        version::ProtocolVersion,
    },
};
use mgo_daemon::host_runtime::{
    audit::{AuditService, AuditSink, FenceJournal},
    claim::{
        ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig, ClaimLedgerSnapshot,
        ClaimLedgerStorage, ClaimRequest, HostClaimAuthority,
    },
    ios::{IOS_IO_TIMEOUT, IosInputAdapter},
    runtime::{AdmissionOutcome, RuntimeConfig, SessionRuntime},
    security::RemotePrincipalAuthenticator,
};

/// The only device the deterministic iOS mock validates.
const IOS_DEVICE: &str = "ios-mock-1";
const IOS_PAIRING_CODE: &str = "mgo-ios-mock-pair";
/// Deterministic number the daemon maps this runtime session to on the platform.
const IOS_PLATFORM_SESSION_ID: u64 = 41;
const IOS_ACTOR: &str = "actor-ios-1";

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Shared-authority test doubles.
//
// These implement the public `mgo-daemon` boundaries only. The daemon's own
// in-crate fixtures are not public, so each test crate supplies its own.
// ---------------------------------------------------------------------------

struct MemoryStorage {
    snapshot: Mutex<Option<ClaimLedgerSnapshot>>,
}

impl MemoryStorage {
    fn empty() -> Self {
        Self {
            snapshot: Mutex::new(Some(ClaimLedgerSnapshot::empty(
                IdempotencyRetention::DEFAULT,
            ))),
        }
    }
}

impl ClaimLedgerStorage for MemoryStorage {
    fn load(&self) -> Result<ClaimLedgerSnapshot, IdempotencyAuthorityError> {
        self.snapshot
            .lock()
            .unwrap()
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)
    }

    fn persist(&self, snapshot: &ClaimLedgerSnapshot) -> Result<(), IdempotencyAuthorityError> {
        *self.snapshot.lock().unwrap() = Some(snapshot.clone());
        Ok(())
    }
}

#[derive(Default)]
struct MemoryAudit {
    records: Mutex<Vec<AuditRecord>>,
}

impl MemoryAudit {
    fn records(&self) -> Vec<AuditRecord> {
        self.records.lock().unwrap().clone()
    }
}

impl AuditSink for MemoryAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        AuditSinkState::Available
    }
}

/// A fence journal that can be poisoned (a panic while its lock is held) or
/// marked unavailable. `append` uses the same poison-recovery policy as the
/// crate's `lock_unpoisoned` helper in `journal.rs`.
#[derive(Default)]
struct PoisonableJournal {
    records: Mutex<Vec<FenceJournalRecord>>,
    unavailable: AtomicBool,
}

impl PoisonableJournal {
    fn records(&self) -> Vec<FenceJournalRecord> {
        lock_unpoisoned(&self.records).clone()
    }

    fn mark_unavailable(&self) {
        self.unavailable.store(true, Ordering::SeqCst);
    }

    /// Leave the records mutex poisoned, exactly as a panic in another thread
    /// would. The journal must recover without losing the lock.
    fn poison_lock(journal: &Arc<Self>) {
        let journal = journal.clone();
        let _ = std::thread::spawn(move || {
            let _guard = journal.records.lock().unwrap();
            panic!("intentional fence-journal lock poison");
        })
        .join();
    }
}

impl FenceJournal for PoisonableJournal {
    fn append(&self, record: FenceJournalRecord) -> Result<(), ErrorCode> {
        if self.unavailable.load(Ordering::SeqCst) {
            return Err(ErrorCode::FenceJournalUnavailable);
        }
        lock_unpoisoned(&self.records).push(record);
        Ok(())
    }

    fn health(&self) -> FenceJournalState {
        if self.unavailable.load(Ordering::SeqCst) {
            FenceJournalState::Unavailable
        } else {
            FenceJournalState::Available
        }
    }
}

struct AllowClaimAuth;

impl ClaimAuthenticator for AllowClaimAuth {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

/// The iPhone end-to-end path never takes human authority in these tests, so
/// the shared verifier denies every credential instead of faking one.
struct DenyHumanVerifier;

impl HumanTakeoverVerifier for DenyHumanVerifier {
    fn verify_and_consume(
        &self,
        _credential: &HumanTakeoverCredential,
        _expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        Err(HumanCredentialError::BrokerUnavailable)
    }
}

struct DenyRemotePrincipals;

impl RemotePrincipalAuthenticator for DenyRemotePrincipals {
    fn attest(&self, _request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Err(PeerBridgeError::PolicyDenied)
    }
}

// ---------------------------------------------------------------------------
// Recording adapter.
//
// `MockIosAdapter` records the last action internally but does not expose it to
// an integration target. This thin `IosAdapter` wrapper records every input the
// platform port actually accepted, keeping only redacted payload shapes (never
// free text). All platform behavior is still the shipped mock.
// ---------------------------------------------------------------------------

/// Redacted action shape: the kind, plus tap coordinates when present. Text and
/// key payloads are never copied out of the request.
fn summarize_action(action: &Action) -> (&'static str, Option<(u32, u32)>) {
    match action {
        Action::Tap { x, y } => ("tap", Some((*x, *y))),
        Action::Swipe { .. } => ("swipe", None),
        Action::InputText { .. } => ("input_text", None),
        Action::PressKey { .. } => ("press_key", None),
    }
}

#[derive(Clone)]
struct RecordedInput {
    action_kind: &'static str,
    tap: Option<(u32, u32)>,
    device_id: String,
    session_id: u64,
    ai_lease: bool,
}

struct RecordingIosAdapter {
    inner: Arc<MockIosAdapter>,
    delivered: Mutex<Vec<RecordedInput>>,
}

impl RecordingIosAdapter {
    fn wrapping(inner: Arc<MockIosAdapter>) -> Self {
        Self {
            inner,
            delivered: Mutex::new(Vec::new()),
        }
    }

    fn delivered_inputs(&self) -> Vec<RecordedInput> {
        self.delivered.lock().unwrap().clone()
    }

    fn record(&self, request: &DeviceInputRequest) {
        let (device_id, session_id, ai_lease) = match &request.authority {
            InputAuthority::AiLease(binding) => {
                (binding.device_id.clone(), binding.session_id, true)
            }
            InputAuthority::HumanGrant {
                device_id,
                session_id,
                ..
            } => (device_id.clone(), *session_id, false),
        };
        let (action_kind, tap) = summarize_action(&request.action);
        self.delivered.lock().unwrap().push(RecordedInput {
            action_kind,
            tap,
            device_id,
            session_id,
            ai_lease,
        });
    }
}

impl IosAdapter for RecordingIosAdapter {
    fn is_mock(&self) -> bool {
        self.inner.is_mock()
    }

    fn capability_matrix(&self) -> Vec<CapabilityRecord> {
        self.inner.capability_matrix()
    }

    fn discover(&self, timeout: Duration) -> Result<Vec<IosDeviceDescriptor>, IosError> {
        self.inner.discover(timeout)
    }

    fn begin_pairing(
        &self,
        request: &PairingRequest,
        timeout: Duration,
    ) -> Result<PairingChallenge, IosError> {
        self.inner.begin_pairing(request, timeout)
    }

    fn confirm_pairing(
        &self,
        device_id: &str,
        pairing_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner.confirm_pairing(device_id, pairing_id, timeout)
    }

    fn connect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        self.inner
            .connect(device_id, pairing_id, session_id, version, timeout)
    }

    fn set_permission(
        &self,
        device_id: &str,
        session_id: u64,
        permission: Permission,
        decision: PermissionDecision,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        self.inner
            .set_permission(device_id, session_id, permission, decision, timeout)
    }

    fn observe(
        &self,
        binding: &LeaseBinding,
        kind: ObservationKind,
        timeout: Duration,
    ) -> Result<serde_json::Value, IosError> {
        self.inner.observe(binding, kind, timeout)
    }

    fn execute_device_input(
        &self,
        request: &DeviceInputRequest,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner.execute_device_input(request, timeout)?;
        // Record only after the platform accepted the input: a refused action
        // was not delivered and must leave the record empty.
        self.record(request);
        Ok(())
    }

    fn clipboard_get(
        &self,
        binding: &LeaseBinding,
        timeout: Duration,
    ) -> Result<Option<String>, IosError> {
        self.inner.clipboard_get(binding, timeout)
    }

    fn clipboard_set(
        &self,
        binding: &LeaseBinding,
        content: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner.clipboard_set(binding, content, timeout)
    }

    fn begin_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        fence: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner
            .begin_human_takeover(device_id, session_id, grant_id, fence, timeout)
    }

    fn end_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner
            .end_human_takeover(device_id, session_id, grant_id, timeout)
    }

    fn clear_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner
            .clear_human_takeover(device_id, session_id, timeout)
    }

    fn reconnect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<(), IosError> {
        self.inner
            .reconnect(device_id, pairing_id, session_id, version, timeout)
    }

    fn current_session(&self, device_id: &str) -> Option<IosSession> {
        self.inner.current_session(device_id)
    }

    fn cancel(&self) {
        self.inner.cancel();
    }

    fn clear_cancellation(&self) {
        self.inner.clear_cancellation();
    }

    fn shutdown(&self) -> Result<(), IosError> {
        self.inner.shutdown()
    }
}

// ---------------------------------------------------------------------------
// Fixture and request builders.
// ---------------------------------------------------------------------------

fn authority_scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-ios-1").unwrap(),
        target_id: TargetId::new("target-ios-1").unwrap(),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(DeviceId::new(IOS_DEVICE).unwrap()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new("evidence-ios-1").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-ios-test".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([1; 32]),
        interpretation: "mock-only end-to-end evidence".into(),
    }
}

fn claim_request(actor: &ActorIdentity) -> ClaimRequest {
    ClaimRequest {
        device_id: DeviceId::new(IOS_DEVICE).unwrap(),
        session_id: SessionId::new("ios-session-1").unwrap(),
        claim_id: ClaimId::new("ios-claim-1").unwrap(),
        actor_id: actor.actor_id.clone(),
        daemon_instance_id: DaemonInstanceId::new("daemon-ios-1").unwrap(),
        os_user_id: OsUserId::new("os-user-1").unwrap(),
        os_session_id: OsSessionId::new("login-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        fence_epoch: FenceEpoch::new(1),
        now: MonotonicMillis(100),
        backend_exclusivity: evidence(),
    }
}

fn operation(suffix: &str) -> OperationId {
    OperationId::new(format!("00000000-0000-4000-8000-{suffix}")).unwrap()
}

fn envelope(session: &DeviceSession, operation_id: OperationId, key: &str) -> ActionEnvelope {
    ActionEnvelope {
        operation_id,
        device_id: session.device_id.clone(),
        authority_scope: authority_scope(),
        target_id: TargetId::new("target-ios-1").unwrap(),
        surface_id: None,
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        fence_epoch: session.fence_epoch,
        actor: ActorIdentity::ai_or_untrusted_same_user(ActorId::new(IOS_ACTOR).unwrap()),
        action: ActionPayload::Tap { x: 1, y: 2 },
        preconditions: Vec::new(),
        wait_predicate: None,
        postconditions: Vec::new(),
        held_inputs: Vec::new(),
        deadline: Deadline {
            clock_id: session.daemon_boot_id.clone(),
            millis: MonotonicMillis(2_000),
        },
        timeout_ms: 500,
        idempotency_key: Some(IdempotencyKey::new(key).unwrap()),
        request_id: RequestId::new("request-ios-1").unwrap(),
        correlation_id: CorrelationId::new("correlation-ios-1").unwrap(),
        cancellation_token: None,
    }
}

fn emergency_request(session: &DeviceSession, actor: &ActorIdentity) -> EmergencyFenceRequest {
    EmergencyFenceRequest {
        actor: actor.clone(),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(3_000),
    }
}

/// A platform-local human-grant probe. This is handed straight to the mock, not
/// to the shared authority, and only observes the mock's own grant state.
fn human_grant_probe(session_id: u64) -> DeviceInputRequest {
    DeviceInputRequest {
        authority: InputAuthority::HumanGrant {
            device_id: IOS_DEVICE.into(),
            session_id,
            grant_id: "old-grant".into(),
            fence: 1,
        },
        action: Action::Tap { x: 3, y: 4 },
        timeout_ms: 500,
        request_id: "ios-human-grant-probe".into(),
        correlation_id: "ios-human-grant-probe".into(),
    }
}

struct IosFixture {
    mock: Arc<MockIosAdapter>,
    recorder: Arc<RecordingIosAdapter>,
    runtime: SessionRuntime<MemoryStorage, MemoryAudit, PoisonableJournal>,
    authority: Arc<HostClaimAuthority<MemoryStorage>>,
    audit_sink: Arc<MemoryAudit>,
    journal: Arc<PoisonableJournal>,
    pairing_id: String,
    session: DeviceSession,
    actor: ActorIdentity,
}

fn ios_fixture() -> IosFixture {
    let mock = Arc::new(MockIosAdapter::deterministic());
    let challenge = mock
        .begin_pairing(
            &PairingRequest {
                device_id: IOS_DEVICE.into(),
                pairing_code: SecretString::new(IOS_PAIRING_CODE).unwrap(),
                version: IosVersionWindow::default(),
            },
            IOS_IO_TIMEOUT,
        )
        .unwrap();
    mock.confirm_pairing(IOS_DEVICE, &challenge.pairing_id, IOS_IO_TIMEOUT)
        .unwrap();

    let recorder = Arc::new(RecordingIosAdapter::wrapping(mock.clone()));
    let adapter = Arc::new(
        IosInputAdapter::new(
            recorder.clone(),
            challenge.pairing_id.clone(),
            IOS_PLATFORM_SESSION_ID,
            IosVersionWindow::default(),
            IOS_IO_TIMEOUT,
        )
        .unwrap(),
    );

    let authority = Arc::new(HostClaimAuthority::new(
        Arc::new(MemoryStorage::empty()),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    let audit_sink = Arc::new(MemoryAudit::default());
    let journal = Arc::new(PoisonableJournal::default());
    let audit = Arc::new(AuditService::new(audit_sink.clone(), journal.clone()));
    let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new(IOS_ACTOR).unwrap());
    let runtime = SessionRuntime::new(
        RuntimeConfig {
            authority_scope: authority_scope(),
            daemon_boot_id: BootId::new("boot-ios-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-ios-1").unwrap(),
            protocol_version: ProtocolVersion::CURRENT,
        },
        authority.clone(),
        audit,
        adapter,
        Arc::new(DenyHumanVerifier),
        Arc::new(DenyRemotePrincipals),
    )
    .unwrap();
    let session = runtime
        .open_claimed_session(
            claim_request(&actor),
            SessionGeneration::new(1),
            CapabilityRevision::new(1),
            TimestampMs(1_000),
        )
        .unwrap();

    IosFixture {
        mock,
        recorder,
        runtime,
        authority,
        audit_sink,
        journal,
        pairing_id: challenge.pairing_id,
        session,
        actor,
    }
}

// ---------------------------------------------------------------------------
// Regressions.
// ---------------------------------------------------------------------------

/// The desktop template, adapted to the connected-phone path: one action goes
/// through the shared authority, reaches the platform mock exactly once, is
/// committed as a completed dispatch, and the authority retains one claim, one
/// session and one idempotency record. The device identity comes from the
/// claim, never from a synthesized target.
#[test]
fn ios_mock_end_to_end_control_dispatch_uses_the_shared_authority() {
    let fixture = ios_fixture();
    let device = DeviceId::new(IOS_DEVICE).unwrap();

    // The session identity is the claimed device, not a desktop-style `None`.
    assert_eq!(fixture.session.device_id, device);
    assert_eq!(
        fixture.session.claim_id,
        ClaimId::new("ios-claim-1").unwrap()
    );
    assert_eq!(fixture.session.state, DeviceSessionState::Ready);
    assert!(fixture.authority.claim_for(&device).is_some());

    let op = operation("000000000101");
    let request = envelope(&fixture.session, op.clone(), "idem-ios-1");
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request, MonotonicMillis(200), TimestampMs(2_000))
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));
    assert_eq!(fixture.runtime.queued_actions(), 1);

    let result = fixture
        .runtime
        .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
        .unwrap()
        .expect("the shared authority must dispatch the tap");
    assert_eq!(result.operation_id, op);
    assert_eq!(result.device_id, device);
    assert_eq!(result.session_id, fixture.session.session_id);
    assert_eq!(result.claim_id, fixture.session.claim_id);
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(result.outcome, OperationOutcome::Completed);
    assert_eq!(result.was_dispatched, WasDispatched::True);
    assert_eq!(result.error, None);

    // The platform port received exactly the submitted action, once.
    let recorded = fixture.recorder.delivered_inputs();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].action_kind, "tap");
    assert_eq!(recorded[0].tap, Some((1, 2)));
    assert_eq!(recorded[0].device_id.as_str(), IOS_DEVICE);
    assert_eq!(recorded[0].session_id, IOS_PLATFORM_SESSION_ID);
    assert!(recorded[0].ai_lease);
    assert_eq!(
        fixture.mock.current_session(IOS_DEVICE).unwrap().device_id,
        IOS_DEVICE
    );

    // No second dispatch and no second authority record.
    assert!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(202), TimestampMs(2_002))
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.recorder.delivered_inputs().len(), 1);

    let snapshot = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(fixture.runtime.queued_actions(), 0);
    let retained = fixture.runtime.session().expect("the retained session");
    assert_eq!(retained.session_id, fixture.session.session_id);
    assert_eq!(retained.device_id, device);
    assert_eq!(retained.claim_id, fixture.session.claim_id);
    let claim = snapshot
        .claims
        .get(&device)
        .expect("the durable claim opened for this device");
    assert_eq!(claim.session_id, fixture.session.session_id);
    assert_eq!(claim.lease.scope.device_id, device);

    // A request carrying a different device is refused before any dispatch.
    let mut foreign = envelope(&fixture.session, operation("000000000102"), "idem-ios-2");
    let foreign_device = DeviceId::new("ios-mock-2").unwrap();
    foreign.device_id = foreign_device.clone();
    foreign.authority_scope.device_id = Some(foreign_device);
    let refused = fixture
        .runtime
        .submit_ai(foreign, MonotonicMillis(203), TimestampMs(2_003))
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::StaleClaim);
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.recorder.delivered_inputs().len(), 1);
    let after = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(after.claims.len(), 1);
    assert_eq!(after.entries.len(), 1);
}

/// A confirmation for a device identity the platform never validated is
/// refused, and the refusal does not create a host audit event or disturb the
/// retained authority. The authority still admits and dispatches afterwards.
#[test]
fn ios_mock_unvalidated_confirmation_is_refused_without_touching_the_authority() {
    let fixture = ios_fixture();

    let first = envelope(&fixture.session, operation("000000000201"), "idem-ios-21");
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(first, MonotonicMillis(200), TimestampMs(2_000))
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
            .unwrap()
            .expect("the baseline action must dispatch")
            .state,
        OperationState::Completed
    );
    assert_eq!(fixture.recorder.delivered_inputs().len(), 1);

    let ledger_before = fixture.authority.ledger_snapshot().unwrap();
    let audit_before = fixture.audit_sink.records().len();
    let journal_before = fixture.journal.records().len();
    let session_before = fixture.runtime.session().expect("the retained session");

    // A pairing confirmation is only valid for the validated mock identity.
    assert_eq!(
        fixture
            .mock
            .confirm_pairing("invalid|device", &fixture.pairing_id, IOS_IO_TIMEOUT),
        Err(IosError::InvalidRequest)
    );

    // The refusal is platform-local: no host event, no authority mutation.
    assert_eq!(fixture.authority.ledger_snapshot().unwrap(), ledger_before);
    assert_eq!(fixture.audit_sink.records().len(), audit_before);
    assert_eq!(fixture.journal.records().len(), journal_before);
    assert_eq!(fixture.runtime.session().unwrap(), session_before);
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.recorder.delivered_inputs().len(), 1);

    // The authority remains usable after the refusal.
    let second = envelope(&fixture.session, operation("000000000202"), "idem-ios-22");
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(second, MonotonicMillis(202), TimestampMs(2_002))
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(203), TimestampMs(2_003))
            .unwrap()
            .expect("the follow-up action must dispatch")
            .state,
        OperationState::Completed
    );
    assert_eq!(fixture.recorder.delivered_inputs().len(), 2);
    let ledger_after = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(ledger_after.claims.len(), 1);
    assert_eq!(ledger_after.entries.len(), 2);
}

/// A reconnect clears the mock's previous human grant. An AI action queued
/// against the pre-reconnect platform session is then refused at the port
/// rather than delivered, and the authority surfaces the refusal as a terminal
/// (never-dispatched) outcome instead of hanging or completing.
#[test]
fn ios_mock_reconnect_clears_the_human_grant_and_refuses_the_queued_action() {
    let fixture = ios_fixture();
    fixture
        .mock
        .begin_human_takeover(
            IOS_DEVICE,
            IOS_PLATFORM_SESSION_ID,
            "old-grant",
            1,
            IOS_IO_TIMEOUT,
        )
        .unwrap();

    // The grant is live on the platform before the reconnect: the same probe
    // that fails below is accepted here. This stays platform-local and never
    // touches the shared authority.
    assert_eq!(
        fixture
            .mock
            .execute_device_input(&human_grant_probe(IOS_PLATFORM_SESSION_ID), IOS_IO_TIMEOUT),
        Ok(()),
        "the mock must hold the human grant before the reconnect"
    );

    let request = envelope(&fixture.session, operation("000000000301"), "idem-ios-31");
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));
    assert_eq!(fixture.runtime.queued_actions(), 1);
    assert!(fixture.recorder.delivered_inputs().is_empty());

    // The reconnect establishes a new platform session generation and drops
    // the grant. The AI action queued above still names the old generation.
    fixture
        .mock
        .reconnect(
            IOS_DEVICE,
            &fixture.pairing_id,
            IOS_PLATFORM_SESSION_ID + 1,
            IosVersionWindow::default(),
            IOS_IO_TIMEOUT,
        )
        .unwrap();
    assert_eq!(
        fixture.mock.execute_device_input(
            &human_grant_probe(IOS_PLATFORM_SESSION_ID + 1),
            IOS_IO_TIMEOUT
        ),
        Err(IosError::HumanActionNotAuthorized),
        "a reconnect must clear the previous human grant"
    );
    assert_eq!(
        fixture.mock.current_session(IOS_DEVICE).unwrap().session_id,
        IOS_PLATFORM_SESSION_ID + 1
    );

    let error = fixture
        .runtime
        .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert!(
        fixture.recorder.delivered_inputs().is_empty(),
        "the queued action must be refused by the platform, not dispatched"
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);

    // The refusal is terminal and observable, not an infinite retry.
    let terminal = fixture
        .runtime
        .submit_ai(request, MonotonicMillis(202), TimestampMs(2_002))
        .unwrap();
    assert!(matches!(
        terminal,
        AdmissionOutcome::DuplicateTerminal { result }
            if result.state == OperationState::OutcomeUnknown
    ));
    let snapshot = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(
        fixture
            .runtime
            .session()
            .expect("the retained session")
            .device_id,
        fixture.session.device_id
    );
}

/// A poisoned fence-journal lock must still accept the fence record, and an
/// unavailable journal must fail closed with a terminal degraded decision. In
/// both cases the call returns; nothing hangs.
#[test]
fn ios_mock_poisoned_journal_recovers_and_fails_closed_end_to_end() {
    let fixture = ios_fixture();
    PoisonableJournal::poison_lock(&fixture.journal);

    let session = fixture.runtime.session().expect("the retained session");
    let decision = fixture.runtime.emergency_fence(
        emergency_request(&session, &fixture.actor),
        MonotonicMillis(300),
    );
    match decision {
        EmergencyFenceDecision::Fenced {
            previous_fence_epoch,
            fence_epoch,
            journaled,
            ..
        } => {
            assert_eq!(previous_fence_epoch, FenceEpoch::new(1));
            assert_eq!(fence_epoch, FenceEpoch::new(2));
            assert!(journaled);
        }
        other => panic!("the poisoned fence journal must recover and fence: {other:?}"),
    }
    assert_eq!(
        fixture.journal.records().len(),
        1,
        "recovering a poisoned lock must not lose the fence record"
    );
    let fenced = fixture.runtime.session().expect("the fenced session");
    assert_eq!(fenced.state, DeviceSessionState::Fenced);
    assert_eq!(fenced.fence_epoch, FenceEpoch::new(2));
    assert_eq!(fixture.runtime.queued_actions(), 0);

    let unavailable = ios_fixture();
    unavailable.journal.mark_unavailable();
    let session = unavailable.runtime.session().expect("the retained session");
    let decision = unavailable.runtime.emergency_fence(
        emergency_request(&session, &unavailable.actor),
        MonotonicMillis(300),
    );
    match decision {
        EmergencyFenceDecision::Degraded {
            error,
            fence_advanced,
        } => {
            assert_eq!(error, ErrorCode::FenceJournalUnavailable);
            assert!(fence_advanced);
        }
        other => panic!("an unavailable fence journal must fail closed: {other:?}"),
    }
    assert!(unavailable.journal.records().is_empty());
    let fenced = unavailable.runtime.session().expect("the fenced session");
    assert_eq!(fenced.state, DeviceSessionState::Fenced);
    assert_eq!(fenced.fence_epoch, FenceEpoch::new(2));
    assert_eq!(unavailable.runtime.queued_actions(), 0);
}
