//! Mock end-to-end control and failure-recovery regressions for HarmonyOS.
//!
//! These regressions drive the platform mock through the *real* daemon
//! authority (`mgo_daemon::host_runtime::runtime::SessionRuntime`): an action is
//! admitted with `open_claimed_session` -> `submit_ai` -> `dispatch_next`, never
//! through a side channel. The daemon crate owns claims, sessions, leases,
//! fences, idempotency, audit, and human grants; this crate contributes only the
//! `HarmonyControlSession` / `MockHarmonyTransport` I/O seam.
//!
//! Everything here is deterministic and mock-only. No HarmonyOS IPC, network,
//! device, simulator, credential, or account is touched, and no real-device
//! support is claimed: `MockHarmonyTransport` is a transport test double.
//!
//! Observing the mock action stream: `MockHarmonyTransport` has no action log of
//! its own and the daemon adapter owns the `HarmonyControlSession` by value, so
//! `HarmonyControlSession::events()` cannot be read after installation. The
//! tests therefore wrap the real `MockHarmonyTransport` in a pass-through
//! recorder that delegates every trait method to it and records accepted
//! `input` calls. All platform behavior is still the shipped mock.
//!
//! This lives in a `tests/` integration target rather than an inline
//! `#[cfg(test)]` module. `mgo-daemon` depends on this crate normally, so the
//! test must link the one normal build of `mgo-backend-harmonyos`; a
//! `#[cfg(test)]` module is a second, distinct crate instance, and the platform
//! types it defines would not satisfy the daemon's `HarmonyTransport` bounds.

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use mgo_backend_harmonyos::{
    DiscoveredDevice, HarmonyControlSession, HarmonyTransport, MockHarmonyTransport,
    ObservationFrame, ProtocolVersion, TransportFailure,
};
use mgo_core::{
    Action, ControlError,
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        action::{ActionEnvelope, ActionPayload, Deadline, SensitiveText},
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState},
        capability::{EvidenceKind, EvidenceReference, Sha256},
        claim::ClaimLease,
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::ErrorCode,
        human::{
            ActorClass, ActorIdentity, CredentialExpectation, CredentialProof, HumanActionKind,
            HumanActionScope, HumanCredentialError, HumanTakeoverCredential, HumanTakeoverDecision,
            HumanTakeoverRequest, HumanTakeoverVerifier, VerifiedHumanIdentity,
        },
        idempotency::{IdempotencyAuthorityError, IdempotencyRecordState, IdempotencyRetention},
        identity::{
            ActorId, BackendInstanceId, BootId, CapabilityRevision, ClaimId, CorrelationId,
            CredentialId, DaemonInstanceId, DeviceId, EvidenceId, FenceEpoch, GrantId,
            IdempotencyKey, MonotonicMillis, Nonce, OperationId, OsSessionId, OsUserId, RequestId,
            SessionGeneration, SessionId, TargetId, TargetLineageId, TimestampMs,
            TransportGeneration,
        },
        result::{OperationOutcome, OperationState, WasDispatched},
        session::{DeviceSession, DeviceSessionState},
    },
};

use mgo_daemon::host_runtime::{
    audit::{AuditService, AuditSink, FenceJournal},
    claim::{
        ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig, ClaimLedgerSnapshot,
        ClaimLedgerStorage, ClaimRequest, HostClaimAuthority,
    },
    harmonyos::HarmonyOsInputAdapter,
    runtime::{AdmissionOutcome, InputAdapter, RuntimeConfig, SessionRuntime},
    security::RemotePrincipalAuthenticator,
};

/// The device identity the mock transport reports from discovery. A claim is
/// only bindable when it is opened for exactly this identity.
const MOCK_DEVICE_ID: &str = "mock-harmony-1";

fn device() -> DeviceId {
    DeviceId::new(MOCK_DEVICE_ID).unwrap()
}

fn actor() -> ActorId {
    ActorId::new("actor-harmony-1").unwrap()
}

fn scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-harmony-1").unwrap(),
        target_id: TargetId::new("target-harmony-1").unwrap(),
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

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new("evidence-harmony-1").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "harmonyos-mock-e2e".to_string(),
        source_version: "1".to_string(),
        observed_at: TimestampMs(100),
        hash: Sha256::from_bytes([1; 32]),
        interpretation: "deterministic mock-only evidence".to_string(),
    }
}

fn runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        authority_scope: scope(),
        daemon_boot_id: BootId::new("boot-harmony-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-harmony-1").unwrap(),
        protocol_version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
    }
}

fn claim_request() -> ClaimRequest {
    ClaimRequest {
        device_id: device(),
        session_id: SessionId::new("session-harmony-1").unwrap(),
        claim_id: ClaimId::new("claim-harmony-1").unwrap(),
        actor_id: actor(),
        daemon_instance_id: DaemonInstanceId::new("daemon-harmony-1").unwrap(),
        os_user_id: OsUserId::new("os-user-harmony-1").unwrap(),
        os_session_id: OsSessionId::new("os-session-harmony-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        fence_epoch: FenceEpoch::new(1),
        now: MonotonicMillis(100),
        backend_exclusivity: evidence(),
    }
}

fn envelope(session: &DeviceSession, operation: &str, key: &str, deadline: u64) -> ActionEnvelope {
    ActionEnvelope {
        operation_id: OperationId::new(operation).unwrap(),
        device_id: session.device_id.clone(),
        authority_scope: scope(),
        target_id: scope().target_id,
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
            millis: MonotonicMillis(deadline),
        },
        timeout_ms: 500,
        idempotency_key: Some(IdempotencyKey::new(key).unwrap()),
        request_id: RequestId::new("request-harmony-1").unwrap(),
        correlation_id: CorrelationId::new("correlation-harmony-1").unwrap(),
        cancellation_token: None,
    }
}

fn human_credential(session: &DeviceSession, lease: &ClaimLease) -> HumanTakeoverCredential {
    HumanTakeoverCredential {
        credential_id: CredentialId::new("credential-harmony-1").unwrap(),
        issuer: "mock-harmony-broker".to_string(),
        subject_actor_id: ActorId::new("human-harmony-1").unwrap(),
        nonce: Nonce::new("nonce-0123456789").unwrap(),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        os_user_id: lease.scope.os_user_id.clone(),
        os_session_id: lease.scope.os_session_id.clone(),
        issued_at: TimestampMs(1_000),
        expires_at: TimestampMs(10_000),
        scope: HumanActionScope::new(vec![HumanActionKind::Tap]).unwrap(),
        proof: CredentialProof::OsAttestation {
            method: "mock".to_string(),
            attestation: SensitiveText::new("mock-secret-proof"),
        },
    }
}

/// Pass-through recorder over the platform mock. It changes no behavior; it
/// only makes accepted input calls observable to the regression.
struct RecordingTransport {
    inner: MockHarmonyTransport,
    actions: Arc<Mutex<Vec<Action>>>,
}

impl RecordingTransport {
    fn new(failure: TransportFailure) -> Self {
        Self {
            inner: MockHarmonyTransport::new(failure),
            actions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn action_log(&self) -> Arc<Mutex<Vec<Action>>> {
        self.actions.clone()
    }
}

impl HarmonyTransport for RecordingTransport {
    fn discover(&mut self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, ControlError> {
        self.inner.discover(timeout)
    }

    fn connect(
        &mut self,
        device: &DiscoveredDevice,
        timeout: Duration,
    ) -> Result<ProtocolVersion, ControlError> {
        self.inner.connect(device, timeout)
    }

    fn request_permission(&mut self, timeout: Duration) -> Result<(), ControlError> {
        self.inner.request_permission(timeout)
    }

    fn observe(
        &mut self,
        generation: u64,
        sequence: u64,
        timeout: Duration,
    ) -> Result<ObservationFrame, ControlError> {
        self.inner.observe(generation, sequence, timeout)
    }

    fn input(&mut self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        let result = self.inner.input(action, timeout);
        if result.is_ok() {
            self.actions.lock().unwrap().push(action.clone());
        }
        result
    }

    fn cancel_and_confirm(&mut self, fence: u64, timeout: Duration) -> Result<(), ControlError> {
        self.inner.cancel_and_confirm(fence, timeout)
    }

    fn close(&mut self, timeout: Duration) {
        self.inner.close(timeout);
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

/// Main audit sink never fails in these regressions; journal failure is modeled
/// separately because admission consults health while the fence write uses
/// append.
struct MemoryAudit;

impl AuditSink for MemoryAudit {
    fn append(&self, _record: AuditRecord) -> Result<(), ErrorCode> {
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        AuditSinkState::Available
    }
}

/// Fence journal whose health can stay available while appends fail, which is
/// the only persistent state in which a takeover fence advances and then finds
/// the crash-durable journal write unavailable.
struct MemoryJournal {
    fail_append: AtomicBool,
}

impl MemoryJournal {
    fn available() -> Self {
        Self {
            fail_append: AtomicBool::new(false),
        }
    }
}

impl FenceJournal for MemoryJournal {
    fn append(&self, _record: FenceJournalRecord) -> Result<(), ErrorCode> {
        if self.fail_append.load(Ordering::SeqCst) {
            Err(ErrorCode::FenceJournalUnavailable)
        } else {
            Ok(())
        }
    }

    fn health(&self) -> FenceJournalState {
        FenceJournalState::Available
    }
}

struct AllowClaimAuth;

impl ClaimAuthenticator for AllowClaimAuth {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

#[derive(Default)]
struct MockVerifier {
    consumed: Mutex<BTreeSet<CredentialId>>,
}

impl HumanTakeoverVerifier for MockVerifier {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        if credential.subject_actor_id != expected.actor_id
            || credential.device_id != expected.device_id
            || credential.session_id != expected.session_id
            || credential.claim_id != expected.claim_id
            || credential.claim_epoch != expected.claim_epoch
            || credential.os_user_id != expected.os_user_id
            || credential.os_session_id != expected.os_session_id
            || expected.now < credential.issued_at
            || expected.now >= credential.expires_at
        {
            return Err(HumanCredentialError::WrongScope);
        }
        if !self
            .consumed
            .lock()
            .unwrap()
            .insert(credential.credential_id.clone())
        {
            return Err(HumanCredentialError::Replayed);
        }
        Ok(VerifiedHumanIdentity {
            actor_id: credential.subject_actor_id.clone(),
            credential_id: credential.credential_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
        })
    }
}

struct MockRemotePrincipals;

impl RemotePrincipalAuthenticator for MockRemotePrincipals {
    fn attest(&self, request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Ok(ActorIdentity::ai_or_untrusted_same_user(
            ActorId::new(format!(
                "attested-{}",
                request.session.remote_principal_id.as_str()
            ))
            .map_err(|_| PeerBridgeError::Internal)?,
        ))
    }
}

struct Fixture {
    authority: Arc<HostClaimAuthority<MemoryStorage>>,
    journal: Arc<MemoryJournal>,
    runtime: SessionRuntime<MemoryStorage, MemoryAudit, MemoryJournal>,
    adapter: Arc<HarmonyOsInputAdapter<RecordingTransport>>,
    actions: Arc<Mutex<Vec<Action>>>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_transport(TransportFailure::None)
    }

    fn with_transport(failure: TransportFailure) -> Self {
        let authority = Arc::new(HostClaimAuthority::new(
            Arc::new(MemoryStorage::new()),
            Arc::new(AllowClaimAuth),
            ClaimAuthorityConfig::default(),
        ));
        let journal = Arc::new(MemoryJournal::available());
        let audit = Arc::new(AuditService::new(Arc::new(MemoryAudit), journal.clone()));

        let transport = RecordingTransport::new(failure);
        let actions = transport.action_log();
        let mut control = HarmonyControlSession::new(transport);
        let timeout = Duration::from_secs(1);
        let device = control
            .discover(timeout)
            .expect("the mock transport must discover its device")
            .into_iter()
            .next()
            .expect("one mock device");
        control
            .pair_after_local_confirmation(true)
            .expect("explicit local pairing");
        let connected = control.connect(device, timeout);
        let permitted = control.grant_permission(timeout);
        if failure == TransportFailure::None {
            connected.expect("the healthy mock must connect");
            permitted.expect("the healthy mock must grant permission");
        }

        let adapter = Arc::new(HarmonyOsInputAdapter::new(control));
        let runtime: SessionRuntime<MemoryStorage, MemoryAudit, MemoryJournal> =
            SessionRuntime::new(
                runtime_config(),
                authority.clone(),
                audit,
                adapter.clone(),
                Arc::new(MockVerifier::default()),
                Arc::new(MockRemotePrincipals),
            )
            .expect("runtime accepts the harmony authority scope");
        Self {
            authority,
            journal,
            runtime,
            adapter,
            actions,
        }
    }

    fn actions(&self) -> Vec<Action> {
        self.actions.lock().unwrap().clone()
    }

    fn open(&self) -> DeviceSession {
        self.runtime
            .open_claimed_session(
                claim_request(),
                SessionGeneration::new(1),
                CapabilityRevision::new(1),
                TimestampMs(1_000),
            )
            .expect("the mock device claim must open a ready session")
    }
}

/// An action admitted through the shared authority reaches the HarmonyOS mock
/// exactly once and commits a completed terminal result, while retaining one
/// claim, one session, and one idempotency record for the real device identity.
#[test]
fn mock_end_to_end_control_dispatch_uses_the_shared_authority() {
    let fixture = Fixture::new();
    let session = fixture.open();

    // Identity is taken from the claim, never synthesized: the retained session
    // carries exactly the device the claim was opened for.
    assert_eq!(session.device_id, device());
    assert_eq!(session.state, DeviceSessionState::Ready);

    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000001",
        "idem-harmony-1",
        2_000,
    );
    let admission = fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .expect("the shared authority admits the AI action");
    assert!(matches!(admission, AdmissionOutcome::Admitted { .. }));

    let dispatched = fixture
        .runtime
        .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
        .expect("dispatch does not fail closed")
        .expect("one action was queued");
    assert_eq!(dispatched.state, OperationState::Completed);
    assert_eq!(dispatched.outcome, OperationOutcome::Completed);
    assert_eq!(dispatched.was_dispatched, WasDispatched::True);
    assert_eq!(dispatched.error, None);

    // The platform mock received exactly the submitted action, once.
    assert_eq!(fixture.actions(), vec![Action::Tap { x: 3, y: 4 }]);

    // The terminal result is durably committed by the authority, not merely
    // returned by the adapter: re-submitting the same operation projects it.
    let duplicate = fixture
        .runtime
        .submit_ai(request, MonotonicMillis(202), TimestampMs(2_002))
        .expect("the duplicate is resolved, not rejected");
    let AdmissionOutcome::DuplicateTerminal { result } = duplicate else {
        panic!("the committed terminal result must be retained");
    };
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(result.outcome, OperationOutcome::Completed);
    assert_eq!(result.was_dispatched, WasDispatched::True);
    assert_eq!(result.error, None);

    // Retained authority: exactly one claim, one session, one idempotency record.
    let snapshot = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.entries.len(), 1);
    assert!(snapshot.claims.contains_key(&device()));
    let entry = snapshot.entries.values().next().expect("one ledger entry");
    assert_eq!(entry.record.device_id, Some(device()));
    assert_eq!(entry.record.state, IdempotencyRecordState::Terminal);
    let retained = fixture.runtime.session().expect("one retained session");
    assert_eq!(retained.session_id, session.session_id);
    assert_eq!(retained.device_id, device());

    // A request carrying a different device is refused before it can reach the
    // transport; the device identity is never invented.
    let mut foreign = envelope(
        &session,
        "00000000-0000-4000-8000-000000000002",
        "idem-harmony-foreign",
        2_000,
    );
    foreign.device_id = DeviceId::new("mock-harmony-other").unwrap();
    assert_eq!(
        fixture
            .runtime
            .submit_ai(foreign, MonotonicMillis(203), TimestampMs(2_003))
            .unwrap_err()
            .code,
        ErrorCode::StaleClaim
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.actions(), vec![Action::Tap { x: 3, y: 4 }]);
}

/// The adapter adopts the runtime fence, a fence removes queued AI work without
/// dispatching it, and a later action carrying a skipped or stale epoch is
/// refused at both the runtime admission and the adapter seam.
#[test]
fn emergency_fence_is_adopted_and_queued_ai_is_refused_without_an_event() {
    use mgo_core::phase1::human::{EmergencyFenceDecision, EmergencyFenceRequest};

    let fixture = Fixture::new();
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000010",
        "idem-harmony-fence",
        2_000,
    );
    let operation = request.operation_id.clone();
    fixture
        .runtime
        .submit_ai(request, MonotonicMillis(200), TimestampMs(2_000))
        .expect("queued before the fence");
    assert_eq!(fixture.runtime.queued_actions(), 1);

    let decision = fixture.runtime.emergency_fence(
        EmergencyFenceRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            requested_at: TimestampMs(2_001),
        },
        MonotonicMillis(201),
    );
    let EmergencyFenceDecision::Fenced {
        previous_fence_epoch,
        fence_epoch,
        queued_ai_removed,
        cancellation_requested,
        journaled,
        ..
    } = decision
    else {
        panic!("a journal-backed emergency fence must commit");
    };
    assert_eq!(previous_fence_epoch, FenceEpoch::new(1));
    assert_eq!(fence_epoch, FenceEpoch::new(2));
    assert_eq!(queued_ai_removed, 1);
    assert!(cancellation_requested);
    assert!(journaled);

    // The queued action was terminalized as not dispatched, and the platform
    // mock recorded no event.
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert!(fixture.actions().is_empty());
    let snapshot = fixture.authority.ledger_snapshot().unwrap();
    let entry = snapshot
        .entries
        .values()
        .find(|entry| entry.record.operation_id == operation)
        .expect("the fenced action keeps its durable key");
    assert_eq!(entry.record.state, IdempotencyRecordState::Terminal);
    let terminal = entry
        .record
        .terminal_result
        .as_ref()
        .expect("a committed terminal result");
    assert_eq!(terminal.state, OperationState::Fenced);
    assert_eq!(terminal.outcome, OperationOutcome::NotDispatched);

    // The adapter adopted exactly the runtime fence and never skips an epoch.
    assert_eq!(fixture.adapter.fence(), 2);
    assert_eq!(fixture.adapter.generation(), 1);

    // Recovery keeps the adopted fence, so a stale-fence action is still refused.
    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_002))
        .expect("journaled fence cleanup");
    let current = fixture.runtime.session().expect("retained session");
    assert_eq!(current.state, DeviceSessionState::Ready);
    assert_eq!(current.fence_epoch, FenceEpoch::new(2));

    let mut stale = envelope(
        &current,
        "00000000-0000-4000-8000-000000000011",
        "idem-harmony-stale",
        3_000,
    );
    stale.fence_epoch = FenceEpoch::new(1);
    assert_eq!(
        fixture
            .runtime
            .submit_ai(stale, MonotonicMillis(202), TimestampMs(2_003))
            .unwrap_err()
            .code,
        ErrorCode::StaleFence
    );
    assert!(fixture.actions().is_empty());

    // The adapter seam itself rejects a skipped epoch, not just the runtime.
    assert_eq!(
        fixture.adapter.cancel_and_confirm(
            &current.device_id,
            &current.session_id,
            FenceEpoch::new(4),
        ),
        Err(ErrorCode::InvalidLease)
    );

    // The current runtime-issued epoch still dispatches, proving the adopted
    // fence is usable rather than frozen.
    let fresh = envelope(
        &current,
        "00000000-0000-4000-8000-000000000012",
        "idem-harmony-fresh",
        3_000,
    );
    fixture
        .runtime
        .submit_ai(fresh, MonotonicMillis(203), TimestampMs(2_004))
        .expect("the adopted fence admits work");
    let dispatched = fixture
        .runtime
        .dispatch_next(MonotonicMillis(204), TimestampMs(2_005))
        .expect("dispatch")
        .expect("one action");
    assert_eq!(dispatched.state, OperationState::Completed);
    assert_eq!(fixture.actions(), vec![Action::Tap { x: 3, y: 4 }]);
    assert_eq!(fixture.adapter.fence(), 2);
}

/// A permission-denied or protocol-version-mismatched mock can never bind a
/// session: the runtime fails closed, admits no action, and the mock records no
/// input.
///
/// The mock's failure modes are fixed at transport construction and are
/// detected while the session is being bound, before any action can be
/// admitted. There is therefore no admitted action and no per-action terminal
/// result to inspect for these two failures; the refusal is proven at the
/// session-binding admission boundary instead.
#[test]
fn permission_and_version_failures_fail_closed_at_session_binding() {
    let cases = [
        (TransportFailure::PermissionDenied, ErrorCode::InvalidLease),
        (TransportFailure::VersionMismatch, ErrorCode::UnknownDevice),
    ];
    for (failure, expected) in cases {
        let fixture = Fixture::with_transport(failure);
        let error = fixture
            .runtime
            .open_claimed_session(
                claim_request(),
                SessionGeneration::new(1),
                CapabilityRevision::new(1),
                TimestampMs(1_000),
            )
            .expect_err("an unusable transport must never open a ready session");
        assert_eq!(error.code, expected, "unexpected refusal for {failure:?}");

        // Fail closed: the runtime retains a fenced session, not a usable one,
        // and the adapter never adopted a runtime fence.
        let session = fixture.runtime.session().expect("the refused session");
        assert_eq!(session.state, DeviceSessionState::Fenced, "{failure:?}");
        assert_eq!(fixture.adapter.fence(), 0, "{failure:?}");

        // No action can be admitted, and the mock recorded no input event.
        let refused = envelope(
            &session,
            "00000000-0000-4000-8000-000000000020",
            "idem-harmony-unusable",
            2_000,
        );
        assert_eq!(
            fixture
                .runtime
                .submit_ai(refused, MonotonicMillis(200), TimestampMs(2_000))
                .unwrap_err()
                .code,
            ErrorCode::StaleClaim,
            "{failure:?}"
        );
        assert_eq!(fixture.runtime.queued_actions(), 0, "{failure:?}");
        assert!(fixture.actions().is_empty(), "{failure:?}");
        assert!(
            fixture
                .authority
                .ledger_snapshot()
                .unwrap()
                .entries
                .is_empty(),
            "no operation may be retained for a refused session: {failure:?}"
        );
    }
}

/// A fence-journal write failure advances the fence and fences the session but
/// never acknowledges a human grant: the takeover decision is rejected, no
/// grant becomes usable, and the mock records no input event.
#[test]
fn journal_failure_fences_without_acknowledging_the_grant() {
    let fixture = Fixture::new();
    let session = fixture.open();
    let lease = fixture
        .authority
        .claim_for(&device())
        .expect("the opened claim");
    let credential = human_credential(&session, &lease);
    let credential_id = credential.credential_id.clone();

    // Health stays available so admission and verification proceed; only the
    // crash-durable append fails.
    fixture.journal.fail_append.store(true, Ordering::SeqCst);
    let decision = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(200),
    );
    let HumanTakeoverDecision::Rejected {
        error,
        credential_id: id,
    } = decision
    else {
        panic!("a failed fence journal must not acknowledge the grant");
    };
    assert_eq!(error, ErrorCode::FenceJournalUnavailable);
    assert_eq!(id, Some(credential_id));

    // The lineage is fenced: the fence advanced, the session is fenced, and the
    // durable ledger retains the unresolved fence evidence.
    let current = fixture.runtime.session().expect("retained session");
    assert_eq!(current.state, DeviceSessionState::Fenced);
    assert_eq!(current.fence_epoch, FenceEpoch::new(2));
    let snapshot = fixture.authority.ledger_snapshot().unwrap();
    assert_eq!(
        snapshot.fence_epochs.get(&device()).copied(),
        Some(FenceEpoch::new(2))
    );
    assert_eq!(snapshot.pending_fences.len(), 1);

    // No grant was issued, the adapter adopted the fence, and no event was
    // recorded.
    assert!(
        fixture
            .runtime
            .human_grant(&GrantId::new("human-grant-1").unwrap())
            .is_none()
    );
    assert_eq!(fixture.adapter.fence(), 2);
    assert!(fixture.actions().is_empty());
}
