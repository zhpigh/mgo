//! Mock end-to-end Android control and failure-recovery regressions.
//!
//! The platform crate contributes its deterministic `MockAndroidTransport`; the
//! real `SessionRuntime` in `mgo-daemon` remains the only claim, session, fence,
//! idempotency, audit and human authority. No test here constructs a second
//! authority, inspects frame bytes, or touches a real device, ADB server, or
//! host input API.
//!
//! The platform crate's high-level `mock.rs`/`adb.rs`/`human.rs`/`journal.rs`
//! modules are inactive reference material in this integration tree (they are
//! not declared in `lib.rs`), so the daemon-facing boundary exercised here is
//! the one the daemon actually installs: `AndroidInputAdapter` over
//! `MockAndroidTransport`. The unverified-human regression therefore drives the
//! runtime's injected `HumanTakeoverVerifier` seam, which is the authority seam
//! the daemon uses, rather than the inactive platform grant registry.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use mgo_core::{
    Action,
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        action::{ActionEnvelope, ActionPayload, Deadline, DispatchAcceptance, SensitiveText},
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState},
        capability::{EvidenceKind, EvidenceReference, Sha256},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::{ErrorCode, ProtocolError},
        human::{
            ActorIdentity, CredentialExpectation, CredentialProof, HumanActionKind,
            HumanActionRequest, HumanActionScope, HumanCredentialError, HumanTakeoverCredential,
            HumanTakeoverDecision, HumanTakeoverRequest, HumanTakeoverVerifier,
            VerifiedHumanIdentity,
        },
        idempotency::{
            DispatchIntent, IdempotencyAuthorityError, IdempotencyRecordState, IdempotencyRetention,
        },
        identity::{
            ActorId, BackendInstanceId, BootId, CapabilityRevision, ClaimEpoch, ClaimId,
            CorrelationId, CredentialId, DaemonInstanceId, DeviceId, EvidenceId, FenceEpoch,
            GrantId, IdempotencyKey, MonotonicMillis, Nonce, OperationId, OsSessionId, OsUserId,
            RequestId, SessionGeneration, SessionId, TargetId, TargetLineageId, TimestampMs,
            TransportGeneration,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        session::{DeviceSession, DeviceSessionState},
        version::ProtocolVersion,
    },
};
use mgo_daemon::host_runtime::{
    android::{ANDROID_IO_TIMEOUT, AndroidInputAdapter},
    audit::{AuditService, AuditSink, FenceJournal},
    claim::{
        ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig, ClaimLedgerSnapshot,
        ClaimLedgerStorage, ClaimRequest, HostClaimAuthority,
    },
    runtime::{AdmissionOutcome, HumanActionSubmission, RuntimeConfig, SessionRuntime},
    security::RemotePrincipalAuthenticator,
};

use mgo_backend_android::{
    ANDROID_PROTOCOL_VERSION, AndroidConnectRequest, AndroidDeviceDescriptor, AndroidError,
    AndroidFrame, AndroidTransport, AndroidUiTree, MOCK_DEVICE_ID, MockAndroidTransport,
    MockFailure, TransportKind, TrustState,
};

const OP_1: &str = "00000000-0000-4000-8000-000000000001";
const OP_FOREIGN: &str = "00000000-0000-4000-8000-000000000002";
const OP_PERMISSION: &str = "00000000-0000-4000-8000-000000000003";
const OP_TRANSPORT: &str = "00000000-0000-4000-8000-000000000004";
const OP_HUMAN: &str = "00000000-0000-4000-8000-000000000005";

type TestRuntime = SessionRuntime<MemoryStorage, AvailableAudit, AvailableJournal>;

fn device() -> DeviceId {
    DeviceId::new(MOCK_DEVICE_ID).unwrap()
}

fn actor() -> ActorId {
    ActorId::new("actor-android-1").unwrap()
}

fn scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-android-1").unwrap(),
        target_id: TargetId::new("target-android-1").unwrap(),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(device()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        authority_scope: scope(),
        daemon_boot_id: BootId::new("boot-android-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-android-1").unwrap(),
        protocol_version: ProtocolVersion::CURRENT,
    }
}

fn connect_request() -> AndroidConnectRequest {
    AndroidConnectRequest {
        device_id: MOCK_DEVICE_ID.into(),
        transport: TransportKind::Mock,
        endpoint: None,
        expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
    }
}

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new("evidence-android-1").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "android-mock-e2e".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([1; 32]),
        interpretation: "deterministic Android mock evidence".into(),
    }
}

fn claim_request() -> ClaimRequest {
    ClaimRequest {
        device_id: device(),
        session_id: SessionId::new("android-session-1").unwrap(),
        claim_id: ClaimId::new("android-claim-1").unwrap(),
        actor_id: actor(),
        daemon_instance_id: DaemonInstanceId::new("daemon-android-1").unwrap(),
        os_user_id: OsUserId::new("os-user-1").unwrap(),
        os_session_id: OsSessionId::new("os-session-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        fence_epoch: FenceEpoch::new(1),
        now: MonotonicMillis(100),
        backend_exclusivity: evidence(),
    }
}

fn envelope(session: &DeviceSession, operation_id: &str, key: &str) -> ActionEnvelope {
    let authority = scope();
    ActionEnvelope {
        operation_id: OperationId::new(operation_id).unwrap(),
        device_id: session.device_id.clone(),
        authority_scope: authority.clone(),
        target_id: authority.target_id,
        surface_id: None,
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        fence_epoch: session.fence_epoch,
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        action: ActionPayload::Tap { x: 3, y: 4 },
        preconditions: Vec::new(),
        wait_predicate: None,
        postconditions: Vec::new(),
        held_inputs: Vec::new(),
        deadline: Deadline {
            clock_id: session.daemon_boot_id.clone(),
            millis: MonotonicMillis(600),
        },
        timeout_ms: 500,
        idempotency_key: Some(IdempotencyKey::new(key).unwrap()),
        request_id: RequestId::new("request-android-1").unwrap(),
        correlation_id: CorrelationId::new("correlation-android-1").unwrap(),
        cancellation_token: None,
    }
}

fn human_credential(session: &DeviceSession) -> HumanTakeoverCredential {
    HumanTakeoverCredential {
        credential_id: CredentialId::new("android-credential-1").unwrap(),
        issuer: "mock-broker".into(),
        subject_actor_id: ActorId::new("human-1").unwrap(),
        nonce: Nonce::new("nonce-android-0001").unwrap(),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        os_user_id: OsUserId::new("os-user-1").unwrap(),
        os_session_id: OsSessionId::new("os-session-1").unwrap(),
        issued_at: TimestampMs(1_000),
        expires_at: TimestampMs(10_000),
        scope: HumanActionScope::new(vec![HumanActionKind::Tap]).unwrap(),
        proof: CredentialProof::OsAttestation {
            method: "mock".into(),
            attestation: SensitiveText::new("secret-proof"),
        },
    }
}

struct MemoryStorage {
    snapshot: Mutex<Option<ClaimLedgerSnapshot>>,
}

impl MemoryStorage {
    fn new() -> Self {
        Self {
            snapshot: Mutex::new(Some(ClaimLedgerSnapshot::empty(
                IdempotencyRetention::DEFAULT,
            ))),
        }
    }

    fn retained(&self) -> ClaimLedgerSnapshot {
        self.snapshot
            .lock()
            .unwrap()
            .clone()
            .expect("the test ledger retains its snapshot")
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

struct AvailableAudit;

impl AuditSink for AvailableAudit {
    fn append(&self, _record: AuditRecord) -> Result<(), ErrorCode> {
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        AuditSinkState::Available
    }
}

struct AvailableJournal;

impl FenceJournal for AvailableJournal {
    fn append(&self, _record: FenceJournalRecord) -> Result<(), ErrorCode> {
        Ok(())
    }

    fn health(&self) -> FenceJournalState {
        FenceJournalState::Available
    }
}

struct AllowClaimAuthenticator;

impl ClaimAuthenticator for AllowClaimAuthenticator {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

struct NoRemotePrincipals;

impl RemotePrincipalAuthenticator for NoRemotePrincipals {
    fn attest(&self, _request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Err(PeerBridgeError::Internal)
    }
}

/// Models an absent or revoked broker verifier: every human credential is
/// rejected, so no grant can ever be issued.
struct RejectingHumanVerifier;

impl HumanTakeoverVerifier for RejectingHumanVerifier {
    fn verify_and_consume(
        &self,
        _credential: &HumanTakeoverCredential,
        _expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        Err(HumanCredentialError::BrokerUnavailable)
    }
}

struct Fixture<T: AndroidTransport> {
    runtime: TestRuntime,
    storage: Arc<MemoryStorage>,
    transport: Arc<T>,
}

impl<T: AndroidTransport + 'static> Fixture<T> {
    fn new(transport: Arc<T>) -> Self {
        let storage = Arc::new(MemoryStorage::new());
        let authority = Arc::new(HostClaimAuthority::new(
            storage.clone(),
            Arc::new(AllowClaimAuthenticator),
            ClaimAuthorityConfig::default(),
        ));
        let audit = Arc::new(AuditService::new(
            Arc::new(AvailableAudit),
            Arc::new(AvailableJournal),
        ));
        let adapter = Arc::new(
            AndroidInputAdapter::new(transport.clone(), connect_request(), ANDROID_IO_TIMEOUT)
                .unwrap(),
        );
        let runtime = SessionRuntime::new(
            runtime_config(),
            authority,
            audit,
            adapter,
            Arc::new(RejectingHumanVerifier),
            Arc::new(NoRemotePrincipals),
        )
        .unwrap();
        Self {
            runtime,
            storage,
            transport,
        }
    }

    fn open(&self) -> Result<DeviceSession, ProtocolError> {
        self.runtime.open_claimed_session(
            claim_request(),
            SessionGeneration::new(1),
            CapabilityRevision::new(1),
            TimestampMs(1_000),
        )
    }

    fn open_ready(&self) -> DeviceSession {
        self.open().expect("the mock device must bind the claim")
    }

    fn submit(
        &self,
        envelope: ActionEnvelope,
        now: u64,
        at: u64,
    ) -> Result<AdmissionOutcome, ProtocolError> {
        self.runtime
            .submit_ai(envelope, MonotonicMillis(now), TimestampMs(at))
    }

    fn dispatch(&self, now: u64, at: u64) -> Result<Option<OperationResult>, ProtocolError> {
        self.runtime
            .dispatch_next(MonotonicMillis(now), TimestampMs(at))
    }

    fn retained(&self) -> ClaimLedgerSnapshot {
        self.storage.retained()
    }
}

/// Deterministic Android device whose ADB trust can be revoked. It records a
/// host event only after the permission gate has allowed the device input.
struct PermissionTransport {
    revoked: AtomicBool,
    host_events: AtomicU64,
}

impl PermissionTransport {
    fn granted() -> Self {
        Self {
            revoked: AtomicBool::new(false),
            host_events: AtomicU64::new(0),
        }
    }

    fn revoked() -> Self {
        Self {
            revoked: AtomicBool::new(true),
            host_events: AtomicU64::new(0),
        }
    }

    fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
    }

    fn host_events(&self) -> u64 {
        self.host_events.load(Ordering::SeqCst)
    }

    fn descriptor(&self, online: bool) -> AndroidDeviceDescriptor {
        AndroidDeviceDescriptor {
            device_id: MOCK_DEVICE_ID.into(),
            transport: TransportKind::Mock,
            online,
            trust: if self.revoked.load(Ordering::SeqCst) {
                TrustState::Revoked
            } else {
                TrustState::Trusted
            },
            protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        }
    }
}

impl AndroidTransport for PermissionTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Mock
    }

    fn discover(&self, _timeout: Duration) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        Ok(vec![self.descriptor(!self.revoked.load(Ordering::SeqCst))])
    }

    fn connect(
        &self,
        request: &AndroidConnectRequest,
        _timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        if request.transport != TransportKind::Mock
            || request.device_id != MOCK_DEVICE_ID
            || request.expected_protocol_version != ANDROID_PROTOCOL_VERSION
        {
            return Err(AndroidError::InvalidRequest);
        }
        if self.revoked.load(Ordering::SeqCst) {
            return Err(AndroidError::TrustRevoked);
        }
        Ok(self.descriptor(true))
    }

    fn capture_frame(&self, _timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn snapshot_ui_tree(&self, _timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn execute_device_input(
        &self,
        _action: &Action,
        _timeout: Duration,
    ) -> Result<(), AndroidError> {
        // A revoked device permission refuses before any host/device event.
        if self.revoked.load(Ordering::SeqCst) {
            return Err(AndroidError::TrustRevoked);
        }
        self.host_events.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        Ok(())
    }
}

#[test]
fn android_mock_end_to_end_control_dispatch_uses_the_shared_authority() {
    let transport = Arc::new(MockAndroidTransport::new(MockFailure::None, Duration::ZERO));
    let fixture = Fixture::new(transport.clone());
    let session = fixture.open_ready();
    assert_eq!(session.device_id, device());
    assert_eq!(session.claim_epoch, ClaimEpoch::new(1));
    assert_eq!(session.fence_epoch, FenceEpoch::new(1));

    let admission = fixture
        .submit(envelope(&session, OP_1, "android-key-1"), 101, 1_001)
        .unwrap();
    assert!(matches!(admission, AdmissionOutcome::Admitted { .. }));
    let result = fixture
        .dispatch(102, 1_002)
        .unwrap()
        .expect("the shared authority must dispatch the tap");
    assert_eq!(result.operation_id.as_str(), OP_1);
    assert_eq!(result.device_id, session.device_id);
    assert_eq!(result.session_id, session.session_id);
    assert_eq!(result.claim_id, session.claim_id);
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(result.outcome, OperationOutcome::Completed);
    assert_eq!(result.was_dispatched, WasDispatched::True);
    assert_eq!(result.error, None);

    assert_eq!(transport.calls(), 1);
    assert_eq!(transport.last_action().as_deref(), Some("tap"));

    let snapshot = fixture.retained();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.claims.keys().next(), Some(&session.device_id));
    let record = snapshot
        .entries
        .values()
        .next()
        .expect("the retained idempotency record")
        .record
        .clone();
    assert_eq!(record.state, IdempotencyRecordState::Terminal);
    assert_eq!(record.device_id, Some(session.device_id.clone()));
    assert_eq!(record.dispatch_intent, DispatchIntent::Recorded);
    let terminal = record
        .terminal_result
        .as_ref()
        .expect("a committed terminal result");
    assert_eq!(terminal.state, OperationState::Completed);
    assert_eq!(terminal.outcome, OperationOutcome::Completed);
    assert_eq!(terminal.was_dispatched, WasDispatched::True);
    assert_eq!(terminal.error, None);

    let retained_session = fixture
        .runtime
        .session()
        .expect("the authority retains exactly one session");
    assert_eq!(retained_session.session_id, session.session_id);
    assert_eq!(retained_session.device_id, session.device_id);
    assert_eq!(retained_session.state, DeviceSessionState::Ready);

    // A device identity is never synthesized. The session keeps the device
    // the claim was opened for, and a request naming another device is
    // refused before any idempotency reservation or host event.
    let mut foreign = envelope(&session, OP_FOREIGN, "android-key-foreign");
    foreign.device_id = DeviceId::new("android-mock-2").unwrap();
    let refused = fixture.submit(foreign, 103, 1_003).unwrap_err();
    assert_eq!(refused.code, ErrorCode::StaleClaim);
    assert_eq!(transport.calls(), 1);
    assert_eq!(fixture.retained().entries.len(), 1);
}

#[test]
fn android_mock_end_to_end_denied_permission_and_unverified_human_fail_closed() {
    // An absent or revoked ADB trust prevents the claim from binding a
    // session at all. The retained session is fenced, no action is admitted,
    // and no host event reaches the device.
    let denied = Fixture::new(Arc::new(PermissionTransport::revoked()));
    let error = denied
        .open()
        .expect_err("a revoked device permission must fail closed");
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    let fenced = denied
        .runtime
        .session()
        .expect("the fail-closed session is retained");
    assert_eq!(fenced.state, DeviceSessionState::Fenced);
    assert_eq!(fenced.device_id, device());
    assert_eq!(denied.transport.host_events(), 0);
    assert!(denied.retained().entries.is_empty());
    // The failed claim bind leaves no usable lease, so the action is
    // refused at admission rather than reaching the device.
    let refused = denied
        .submit(
            envelope(&fenced, OP_PERMISSION, "android-key-denied"),
            101,
            1_001,
        )
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::StaleClaim);
    assert_eq!(denied.transport.host_events(), 0);

    // A permission revoked after binding refuses the dispatch. The shared
    // authority never claims a no-effect success: it commits the retained
    // outcome as unknown, and no host event is recorded.
    let transport = Arc::new(PermissionTransport::granted());
    let fixture = Fixture::new(transport.clone());
    let session = fixture.open_ready();
    assert!(matches!(
        fixture
            .submit(
                envelope(&session, OP_PERMISSION, "android-key-revoked"),
                101,
                1_001
            )
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));
    transport.revoke();
    let error = fixture.dispatch(102, 1_002).unwrap_err();
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(transport.host_events(), 0);
    let snapshot = fixture.retained();
    let record = snapshot
        .entries
        .values()
        .next()
        .expect("the retained idempotency record")
        .record
        .clone();
    assert_eq!(record.state, IdempotencyRecordState::Terminal);
    assert_eq!(record.dispatch_intent, DispatchIntent::Recorded);
    let terminal = record
        .terminal_result
        .as_ref()
        .expect("the refusal is retained as a terminal result");
    assert_eq!(terminal.state, OperationState::OutcomeUnknown);
    assert_eq!(terminal.outcome, OperationOutcome::Unknown);
    assert_eq!(terminal.was_dispatched, WasDispatched::Unknown);
    assert_eq!(terminal.error, Some(ErrorCode::OutcomeUnknown));
    assert_eq!(fixture.dispatch(103, 1_003).unwrap(), None);
    assert_eq!(transport.host_events(), 0);

    // Human takeover without a verifiable broker never issues a grant, so
    // the human action is refused at the shared admission boundary and
    // never reaches the Android device.
    let transport = Arc::new(MockAndroidTransport::new(MockFailure::None, Duration::ZERO));
    let fixture = Fixture::new(transport.clone());
    let session = fixture.open_ready();
    let credential = human_credential(&session);
    let decision = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential: credential.clone(),
            requested_at: TimestampMs(1_001),
        },
        MonotonicMillis(110),
    );
    match decision {
        HumanTakeoverDecision::Rejected {
            error,
            credential_id,
        } => {
            assert_eq!(error, ErrorCode::BrokerUnavailable);
            assert_eq!(credential_id, Some(credential.credential_id.clone()));
        }
        HumanTakeoverDecision::Accepted { .. } => {
            panic!("an unverified human takeover must be refused");
        }
    }
    let grant_id = GrantId::new("android-human-grant-1").unwrap();
    assert!(fixture.runtime.human_grant(&grant_id).is_none());
    let submission = HumanActionSubmission {
        operation_id: OperationId::new(OP_HUMAN).unwrap(),
        idempotency_key: IdempotencyKey::new("android-human-key-1").unwrap(),
        request: HumanActionRequest {
            grant_id,
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            action: ActionPayload::Tap { x: 5, y: 6 },
            expected_fence_epoch: session.fence_epoch,
        },
    };
    let error = fixture
        .runtime
        .submit_human(submission, TimestampMs(1_002), MonotonicMillis(111))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::HumanActionNotAuthorized);
    assert_eq!(transport.calls(), 0);
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        session.fence_epoch
    );
    assert!(fixture.retained().entries.is_empty());
}

#[test]
fn android_mock_end_to_end_transport_failure_never_redispatches() {
    let transport = Arc::new(MockAndroidTransport::new(MockFailure::None, Duration::ZERO));
    let fixture = Fixture::new(transport.clone());
    let session = fixture.open_ready();
    // The mock device is bound, then its transport drops before the action
    // is dispatched. This is a deterministic transport failure, not a
    // permission or contract refusal.
    transport.shutdown().unwrap();
    assert!(matches!(
        fixture
            .submit(
                envelope(&session, OP_TRANSPORT, "android-key-transport"),
                101,
                1_001
            )
            .unwrap(),
        AdmissionOutcome::Admitted { .. }
    ));

    let error = fixture.dispatch(102, 1_002).unwrap_err();
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(transport.calls(), 1);
    assert_eq!(transport.last_action().as_deref(), Some("tap"));

    let snapshot = fixture.retained();
    assert_eq!(snapshot.entries.len(), 1);
    let record = snapshot
        .entries
        .values()
        .next()
        .expect("the retained idempotency record")
        .record
        .clone();
    assert_eq!(record.state, IdempotencyRecordState::Terminal);
    assert_eq!(record.dispatch_intent, DispatchIntent::Recorded);
    let receipt = record
        .backend_receipt
        .as_ref()
        .expect("a dispatch receipt is retained");
    assert_eq!(receipt.acceptance, DispatchAcceptance::Unknown);
    let terminal = record
        .terminal_result
        .as_ref()
        .expect("the ambiguous outcome is retained as a terminal result");
    assert_eq!(terminal.state, OperationState::OutcomeUnknown);
    assert_eq!(terminal.outcome, OperationOutcome::Unknown);
    assert_eq!(terminal.was_dispatched, WasDispatched::Unknown);
    assert_eq!(terminal.error, Some(ErrorCode::OutcomeUnknown));

    // The failed action left the queue, so a second dispatch has nothing to
    // send and never retries the ambiguous transport call.
    assert_eq!(fixture.dispatch(103, 1_003).unwrap(), None);
    assert_eq!(transport.calls(), 1);
}
