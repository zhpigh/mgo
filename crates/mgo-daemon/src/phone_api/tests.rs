use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use mgo_core::{
    Action, Controller,
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        action::{ActionEnvelope, DispatchAcceptance, DispatchReceipt},
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState},
        delivery::{DeliveryDisposition, EffectConfirmation},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::ErrorCode,
        human::{
            ActorClass, ActorIdentity, CredentialExpectation, CredentialProof,
            EmergencyFenceDecision, HumanCredentialError, HumanGrantState, HumanTakeoverCredential,
            HumanTakeoverDecision, HumanTakeoverVerifier, VerifiedHumanIdentity,
        },
        idempotency::{IdempotencyAuthorityError, IdempotencyRetention},
        identity::*,
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        session::DeviceSession,
        version::{ProtocolVersion, SchemaVersion},
    },
};
use serde_json::{Value, json};

use super::*;
use crate::host_runtime::{
    audit::{AuditService, AuditSink, AuditSnapshot, FenceJournal},
    claim::{
        ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig, ClaimLedgerSnapshot,
        ClaimLedgerStorage, HostClaimAuthority,
    },
    runtime::{AdapterDispatch, HumanActionSubmission, InputAdapter, RuntimeConfig},
    security::RemotePrincipalAuthenticator,
};

pub(super) type TestRuntime = SessionRuntime<MemoryStorage, MemoryAudit, MemoryJournal>;
pub(super) type TestDispatcher = PhoneApiDispatcher<MemoryStorage, MemoryAudit, MemoryJournal>;

#[derive(Default)]
pub(super) struct MemoryStorage {
    snapshot: Mutex<Option<ClaimLedgerSnapshot>>,
}

impl MemoryStorage {
    pub(super) fn new() -> Self {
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

pub(super) struct MemoryAudit {
    records: Mutex<Vec<AuditRecord>>,
    fail_next: AtomicBool,
}

impl MemoryAudit {
    pub(super) fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            fail_next: AtomicBool::new(false),
        }
    }
}

impl AuditSink for MemoryAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(ErrorCode::AuditUnavailable);
        }
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        AuditSinkState::Available
    }
}

impl crate::host_runtime::audit::AuditSnapshot for MemoryAudit {
    fn snapshot(&self) -> Vec<AuditRecord> {
        self.records.lock().unwrap().clone()
    }
}

#[derive(Default)]
pub(super) struct MemoryJournal {
    records: Mutex<Vec<FenceJournalRecord>>,
}

impl FenceJournal for MemoryJournal {
    fn append(&self, record: FenceJournalRecord) -> Result<(), ErrorCode> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> FenceJournalState {
        FenceJournalState::Available
    }
}

impl crate::host_runtime::audit::FenceJournalSnapshot for MemoryJournal {
    fn snapshot(&self) -> Vec<FenceJournalRecord> {
        self.records.lock().unwrap().clone()
    }
}

#[derive(Default)]
pub(super) struct AllowClaimAuth;

impl ClaimAuthenticator for AllowClaimAuth {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

#[derive(Default)]
struct MockAdapter {
    envelopes: Mutex<Vec<ActionEnvelope>>,
    human_submissions: Mutex<Vec<HumanActionSubmission>>,
    cleanup_calls: AtomicUsize,
}

impl MockAdapter {
    fn dispatch_count(&self) -> usize {
        self.envelopes.lock().unwrap().len()
    }

    fn human_dispatch_count(&self) -> usize {
        self.human_submissions.lock().unwrap().len()
    }
}

/// The frozen result identity of one completed mock operation.
struct ResultIdentity {
    operation_id: OperationId,
    device_id: DeviceId,
    session_id: SessionId,
    claim_id: ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    actor_id: ActorId,
    at: TimestampMs,
}

fn completed_result(identity: ResultIdentity) -> OperationResult {
    let ResultIdentity {
        operation_id,
        device_id,
        session_id,
        claim_id,
        claim_epoch,
        fence_epoch,
        actor_id,
        at,
    } = identity;
    OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id,
        device_id,
        session_id,
        claim_id,
        claim_epoch,
        fence_epoch,
        actor_id,
        state: OperationState::Completed,
        outcome: OperationOutcome::Completed,
        was_dispatched: WasDispatched::True,
        effect_confirmation: EffectConfirmation::NotRequested,
        delivery_disposition: DeliveryDisposition::DeliveredUnverified,
        lease_invalidated: false,
        error: None,
        evidence: None,
        accepted_at: at,
        dispatched_at: Some(at),
        finished_at: Some(at),
        reconciled_at: None,
    }
}

impl InputAdapter for MockAdapter {
    fn dispatch(
        &self,
        envelope: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.envelopes.lock().unwrap().push(envelope.clone());
        let result = completed_result(ResultIdentity {
            operation_id: envelope.operation_id.clone(),
            device_id: envelope.device_id.clone(),
            session_id: envelope.session_id.clone(),
            claim_id: envelope.claim_id.clone(),
            claim_epoch: envelope.claim_epoch,
            fence_epoch: envelope.fence_epoch,
            actor_id: envelope.actor.actor_id.clone(),
            at,
        });
        Ok(AdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: at,
                accepted_at: Some(at),
                evidence: None,
            },
            result,
        })
    }

    fn dispatch_human(
        &self,
        session: &DeviceSession,
        submission: &HumanActionSubmission,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.human_submissions
            .lock()
            .unwrap()
            .push(submission.clone());
        let result = completed_result(ResultIdentity {
            operation_id: submission.operation_id.clone(),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
            actor_id: submission.request.actor.actor_id.clone(),
            at,
        });
        Ok(AdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: at,
                accepted_at: Some(at),
                evidence: None,
            },
            result,
        })
    }

    fn cancel_and_confirm(
        &self,
        _device_id: &DeviceId,
        _session_id: &SessionId,
        _fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct MockVerifier {
    fail: AtomicBool,
    consumed: Mutex<BTreeSet<Nonce>>,
}

impl HumanTakeoverVerifier for MockVerifier {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(HumanCredentialError::Invalid);
        }
        let valid_proof = match &credential.proof {
            CredentialProof::OsAttestation { attestation, .. } => {
                attestation.expose_to_authenticated_adapter() == "secret-proof"
            }
            CredentialProof::BrokerSignature { .. } => false,
        };
        if !valid_proof
            || credential.device_id != expected.device_id
            || credential.session_id != expected.session_id
            || credential.claim_id != expected.claim_id
            || credential.claim_epoch != expected.claim_epoch
            || credential.os_user_id != expected.os_user_id
            || credential.os_session_id != expected.os_session_id
            || credential.subject_actor_id != expected.actor_id
        {
            return Err(HumanCredentialError::WrongScope);
        }
        if expected.now < credential.issued_at || expected.now >= credential.expires_at {
            return Err(HumanCredentialError::Expired);
        }
        if !self
            .consumed
            .lock()
            .unwrap()
            .insert(credential.nonce.clone())
        {
            return Err(HumanCredentialError::Replayed);
        }
        Ok(VerifiedHumanIdentity {
            actor_id: expected.actor_id.clone(),
            credential_id: credential.credential_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
        })
    }
}

#[derive(Default)]
pub(super) struct MockRemotePrincipals;

impl RemotePrincipalAuthenticator for MockRemotePrincipals {
    fn attest(&self, _request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Err(PeerBridgeError::PolicyDenied)
    }
}

struct Fixture {
    runtime: Arc<TestRuntime>,
    dispatcher: TestDispatcher,
    adapter: Arc<MockAdapter>,
    verifier: Arc<MockVerifier>,
    audit: Arc<MemoryAudit>,
}

impl Fixture {
    fn new() -> Self {
        let storage = Arc::new(MemoryStorage::new());
        let authority = Arc::new(HostClaimAuthority::new(
            storage.clone(),
            Arc::new(AllowClaimAuth),
            ClaimAuthorityConfig::default(),
        ));
        let audit = Arc::new(MemoryAudit::new());
        let journal = Arc::new(MemoryJournal::default());
        let audit_service = Arc::new(AuditService::new(audit.clone(), journal));
        let adapter = Arc::new(MockAdapter::default());
        let verifier = Arc::new(MockVerifier::default());
        let runtime = Arc::new(
            SessionRuntime::new(
                RuntimeConfig {
                    authority_scope: scope(),
                    daemon_boot_id: BootId::new("boot-1").unwrap(),
                    backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
                    protocol_version: ProtocolVersion::CURRENT,
                },
                authority,
                audit_service,
                adapter.clone(),
                verifier.clone(),
                Arc::new(MockRemotePrincipals),
            )
            .unwrap(),
        );
        let dispatcher = PhoneApiDispatcher::new(runtime.clone());
        Self {
            runtime,
            dispatcher,
            adapter,
            verifier,
            audit,
        }
    }
}

fn scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-1").unwrap(),
        target_id: TargetId::new("target-1").unwrap(),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(DeviceId::new("device-1").unwrap()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

pub(super) fn context(now: u64, at: u64) -> PhoneApiContext {
    PhoneApiContext {
        now: MonotonicMillis(now),
        at: TimestampMs(at),
    }
}

fn claim_request_json(
    session_id: &str,
    claim_id: &str,
    generation: u64,
    fence_epoch: u64,
    at: u64,
) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "claim_open",
        "request": {
            "device_id": "device-1",
            "session_id": session_id,
            "claim_id": claim_id,
            "actor_id": "actor-1",
            "daemon_instance_id": "daemon-1",
            "os_user_id": "os-user-1",
            "os_session_id": "login-1",
            "transport_generation": generation,
            "fence_epoch": fence_epoch,
            "session_generation": generation,
            "capability_revision": generation,
            "backend_exclusivity": {
                "evidence_id": "evidence-1",
                "kind": "mock_contract",
                "source": "phone-api-test",
                "source_version": "1",
                "observed_at_ms": at,
                "hash": "0".repeat(64),
                "interpretation": "deterministic fake backend exclusivity"
            }
        }
    })
}

fn open_as(
    fixture: &Fixture,
    session_id: &str,
    claim_id: &str,
    generation: u64,
    fence_epoch: u64,
    now: u64,
    at: u64,
) -> DeviceSession {
    let request = claim_request_json(session_id, claim_id, generation, fence_epoch, at);
    let response = dispatch_value(fixture, &request, context(now, at)).unwrap();
    match response.outcome {
        PhoneApiOutcome::ClaimOpened { session } => session,
        _ => panic!("claim_open did not return a session"),
    }
}

fn open(fixture: &Fixture) -> DeviceSession {
    open_as(fixture, "session-1", "claim-1", 1, 1, 100, 1_000)
}

fn action_request_json(session: &DeviceSession, operation_id: &str, key: &str) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "submit_ai",
        "request": {
            "operation_id": operation_id,
            "device_id": session.device_id.as_str(),
            "authority_scope": {
                "target_lineage_id": "lineage-1",
                "target_id": "target-1",
                "target_kind": "connected_phone",
                "deployment_mode": "desktop_installation",
                "control_direction": "connected_phone",
                "device_id": session.device_id.as_str(),
                "app_id": null,
                "surface_id": null,
                "origin_peer_id": null,
                "pairing_id": null,
                "remote_principal_id": null,
                "remote_session_generation": null
            },
            "target_id": "target-1",
            "surface_id": null,
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get(),
            "fence_epoch": session.fence_epoch.get(),
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "action": {"action": "tap", "params": {"x": 3, "y": 4}},
            "preconditions": [{"predicate": {"predicate": "target_available"}}],
            "wait_predicate": null,
            "postconditions": [{"predicate": {"predicate": "target_available"}}],
            "held_inputs": [],
            "deadline": {"clock_id": session.daemon_boot_id.as_str(), "millis": 600},
            "timeout_ms": 500,
            "idempotency_key": key,
            "request_id": "request-1",
            "correlation_id": "correlation-1",
            "cancellation_token": null
        }
    })
}

fn takeover_request_json(session: &DeviceSession, nonce: &str) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "human_takeover",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "credential": {
                "credential_id": "credential-1",
                "issuer": "mock-broker",
                "subject_actor_id": "human-1",
                "nonce": nonce,
                "device_id": session.device_id.as_str(),
                "session_id": session.session_id.as_str(),
                "claim_id": session.claim_id.as_str(),
                "claim_epoch": session.claim_epoch.get(),
                "os_user_id": "os-user-1",
                "os_session_id": "login-1",
                "issued_at_ms": 1_000,
                "expires_at_ms": 10_000,
                "scope": {"allowed_actions": ["tap"]},
                "proof": {"kind": "os_attestation", "method": "mock", "attestation": "secret-proof"}
            }
        }
    })
}

fn human_action_request_json(
    session: &DeviceSession,
    grant: &mgo_core::phase1::human::HumanActionGrant,
    operation_id: &str,
    key: &str,
) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "submit_human",
        "request": {
            "operation_id": operation_id,
            "idempotency_key": key,
            "grant_id": grant.grant_id.as_str(),
            "device_id": session.device_id.as_str(),
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get(),
            "expected_fence_epoch": grant.fence_epoch.get(),
            "action": {"action": "tap", "params": {"x": 5, "y": 6}}
        }
    })
}

pub(super) fn empty_request(op: &str) -> Value {
    json!({"api_version": PHONE_API_VERSION, "op": op, "request": {}})
}

fn dispatch_value(
    fixture: &Fixture,
    request: &Value,
    context: PhoneApiContext,
) -> Result<PhoneApiResponse, PhoneApiError> {
    let bytes = serde_json::to_vec(request).unwrap();
    fixture.dispatcher.dispatch_json(&bytes, context)
}

pub(super) fn accepted_grant(
    response: &PhoneApiResponse,
) -> mgo_core::phase1::human::HumanActionGrant {
    match &response.outcome {
        PhoneApiOutcome::HumanTakeover {
            decision: HumanTakeoverDecision::Accepted { transition },
        } => transition.grant.clone(),
        _ => panic!("human takeover was not accepted"),
    }
}

pub(super) const OP_1: &str = "00000000-0000-4000-8000-000000000001";
pub(super) const OP_2: &str = "00000000-0000-4000-8000-000000000002";
pub(super) const OP_3: &str = "00000000-0000-4000-8000-000000000003";

#[test]
fn claim_open_and_ai_observation_action_dispatch_use_typed_binding() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    assert_eq!(session.device_id.as_str(), "device-1");
    assert_eq!(session.claim_id.as_str(), "claim-1");
    assert_eq!(session.claim_epoch, ClaimEpoch::new(1));

    let response = dispatch_value(
        &fixture,
        &action_request_json(&session, OP_1, "key-1"),
        context(101, 1_001),
    )
    .unwrap();
    assert!(matches!(
        response.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::Admitted { .. }
        }
    ));

    let response = dispatch_value(
        &fixture,
        &empty_request("dispatch_next"),
        context(102, 1_002),
    )
    .unwrap();
    assert!(matches!(
        response.outcome,
        PhoneApiOutcome::Dispatched { result: Some(_) }
    ));
    assert_eq!(fixture.adapter.dispatch_count(), 1);
    let envelope = fixture.adapter.envelopes.lock().unwrap()[0].clone();
    assert_eq!(envelope.operation_id.as_str(), OP_1);
    assert_eq!(envelope.device_id, session.device_id);
    assert_eq!(envelope.target_id.as_str(), "target-1");
    assert_eq!(envelope.session_id, session.session_id);
    assert_eq!(envelope.claim_id, session.claim_id);
    assert_eq!(envelope.claim_epoch, session.claim_epoch);
    assert_eq!(envelope.fence_epoch, session.fence_epoch);
    assert_eq!(
        envelope.actor.actor_class,
        ActorClass::AiOrUntrustedSameUser
    );
    assert_eq!(envelope.idempotency_key.unwrap().as_str(), "key-1");
    assert_eq!(envelope.preconditions.len(), 1);
    assert_eq!(envelope.postconditions.len(), 1);
    assert_eq!(envelope.authority_scope, *fixture.runtime.authority_scope());
}

#[test]
fn stale_session_and_fence_are_rejected_without_dispatch() {
    let fixture = Fixture::new();
    let session = open(&fixture);

    let mut stale_session = action_request_json(&session, OP_1, "key-1");
    stale_session["request"]["session_id"] = json!("stale-session");
    let error = dispatch_value(&fixture, &stale_session, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::StaleSession);

    let mut stale_fence = action_request_json(&session, OP_2, "key-2");
    stale_fence["request"]["fence_epoch"] = json!(99);
    let error = dispatch_value(&fixture, &stale_fence, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::StaleFence);
    assert_eq!(fixture.adapter.dispatch_count(), 0);
}

#[test]
fn duplicate_idempotency_never_causes_a_second_dispatch() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let request = action_request_json(&session, OP_1, "key-1");

    let first = dispatch_value(&fixture, &request, context(101, 1_001)).unwrap();
    assert!(matches!(
        first.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::Admitted { .. }
        }
    ));
    let duplicate = dispatch_value(&fixture, &request, context(101, 1_001)).unwrap();
    assert!(matches!(
        duplicate.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::DuplicateInProgress { .. }
        }
    ));
    assert_eq!(fixture.runtime.queued_actions(), 1);

    dispatch_value(
        &fixture,
        &empty_request("dispatch_next"),
        context(102, 1_002),
    )
    .unwrap();
    let terminal = dispatch_value(&fixture, &request, context(102, 1_002)).unwrap();
    assert!(matches!(
        terminal.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::DuplicateTerminal { .. }
        }
    ));
    let empty = dispatch_value(
        &fixture,
        &empty_request("dispatch_next"),
        context(103, 1_003),
    )
    .unwrap();
    assert!(matches!(
        empty.outcome,
        PhoneApiOutcome::Dispatched { result: None }
    ));
    assert_eq!(fixture.adapter.dispatch_count(), 1);
}

#[test]
fn human_takeover_fences_before_grant_and_human_actor_comes_from_runtime() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let takeover = takeover_request_json(&session, "nonce-0123456789");
    let response = dispatch_value(&fixture, &takeover, context(200, 2_000)).unwrap();
    let grant = accepted_grant(&response);
    assert_eq!(grant.fence_epoch, FenceEpoch::new(2));
    assert_eq!(grant.actor_id.as_str(), "human-1");
    assert_eq!(grant.state, HumanGrantState::Active);
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(2)
    );

    let ai = dispatch_value(
        &fixture,
        &action_request_json(&session, OP_1, "ai-during-human"),
        context(201, 2_001),
    )
    .unwrap_err();
    assert_eq!(ai.code(), ErrorCode::HumanActionNotAuthorized);

    let current = fixture.runtime.session().unwrap();
    let human = human_action_request_json(&current, &grant, OP_2, "human-key-1");
    let response = dispatch_value(&fixture, &human, context(201, 2_001)).unwrap();
    assert!(matches!(
        response.outcome,
        PhoneApiOutcome::HumanAction { .. }
    ));
    assert_eq!(fixture.adapter.human_dispatch_count(), 1);
    let submission = fixture.adapter.human_submissions.lock().unwrap()[0].clone();
    assert_eq!(
        submission.request.actor.actor_class,
        ActorClass::HumanBrokerVerified
    );
    assert_eq!(submission.request.actor.actor_id, grant.actor_id);
    assert_eq!(submission.request.actor.os_user_id, Some(grant.os_user_id));
    assert_eq!(
        submission.request.actor.os_session_id,
        Some(grant.os_session_id)
    );

    let release = json!({
        "api_version": PHONE_API_VERSION,
        "op": "release_human_grant",
        "request": {"grant_id": grant.grant_id.as_str()}
    });
    let response = dispatch_value(&fixture, &release, context(202, 3_000)).unwrap();
    match response.outcome {
        PhoneApiOutcome::HumanGrantReleased { grant: released } => {
            assert_eq!(released.state, HumanGrantState::Released);
        }
        _ => panic!("release did not return a grant"),
    }
    let error = dispatch_value(&fixture, &human, context(203, 3_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::HumanActionNotAuthorized);
}

#[test]
fn wire_input_cannot_assert_verified_human_authority() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let mut takeover = takeover_request_json(&session, "nonce-0123456789");
    takeover["request"]["actor"]["actor_class"] = json!("human_broker_verified");
    let bytes = serde_json::to_vec(&takeover).unwrap();
    assert!(matches!(
        fixture
            .dispatcher
            .dispatch_json(&bytes, context(200, 2_000)),
        Err(PhoneApiError::Malformed)
    ));

    let mut action = action_request_json(&session, OP_1, "key-1");
    action["request"]["actor"]["actor_class"] = json!("human_broker_verified");
    let bytes = serde_json::to_vec(&action).unwrap();
    assert!(matches!(
        fixture
            .dispatcher
            .dispatch_json(&bytes, context(101, 1_001)),
        Err(PhoneApiError::Malformed)
    ));
    assert_eq!(fixture.adapter.dispatch_count(), 0);
    assert_eq!(fixture.adapter.human_dispatch_count(), 0);
}

#[test]
fn emergency_fence_advances_authority_without_granting_human_input() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    dispatch_value(
        &fixture,
        &action_request_json(&session, OP_1, "key-1"),
        context(101, 1_001),
    )
    .unwrap();
    let fence = json!({
        "api_version": PHONE_API_VERSION,
        "op": "emergency_fence",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "device_id": session.device_id.as_str(),
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get()
        }
    });
    let response = dispatch_value(&fixture, &fence, context(102, 1_002)).unwrap();
    match response.outcome {
        PhoneApiOutcome::EmergencyFence {
            decision:
                EmergencyFenceDecision::Fenced {
                    previous_fence_epoch,
                    fence_epoch,
                    queued_ai_removed,
                    journaled,
                    ..
                },
        } => {
            assert_eq!(previous_fence_epoch, FenceEpoch::new(1));
            assert_eq!(fence_epoch, FenceEpoch::new(2));
            assert_eq!(queued_ai_removed, 1);
            assert!(journaled);
        }
        _ => panic!("emergency fence did not advance the fence"),
    }
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(2)
    );
    assert_eq!(fixture.adapter.cleanup_calls.load(Ordering::SeqCst), 1);
    assert!(
        fixture
            .runtime
            .human_grant(&GrantId::new("human-grant-1").unwrap())
            .is_none()
    );

    let stale = dispatch_value(
        &fixture,
        &action_request_json(&session, OP_2, "key-2"),
        context(103, 1_003),
    )
    .unwrap_err();
    assert_eq!(stale.code(), ErrorCode::StaleFence);
    assert_eq!(fixture.adapter.dispatch_count(), 0);
    assert_eq!(fixture.adapter.human_dispatch_count(), 0);
}

#[test]
fn wire_cannot_substitute_authority_scope_or_daemon_clock() {
    let fixture = Fixture::new();
    let mut foreign_claim = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    foreign_claim["request"]["device_id"] = json!("device-2");
    let error = dispatch_value(&fixture, &foreign_claim, context(100, 1_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert!(fixture.runtime.session().is_none());

    let session = open(&fixture);
    let mut foreign_action = action_request_json(&session, OP_1, "key-1");
    foreign_action["request"]["authority_scope"]["target_id"] = json!("target-2");
    let error = dispatch_value(&fixture, &foreign_action, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut foreign_claim_action = action_request_json(&session, OP_2, "key-2");
    foreign_claim_action["request"]["device_id"] = json!("device-2");
    let error = dispatch_value(&fixture, &foreign_claim_action, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut expired_takeover = takeover_request_json(&session, "nonce-0123456789");
    expired_takeover["request"]["credential"]["expires_at_ms"] = json!(1_500);
    let response = dispatch_value(&fixture, &expired_takeover, context(200, 2_000)).unwrap();
    match response.outcome {
        PhoneApiOutcome::HumanTakeover {
            decision: HumanTakeoverDecision::Rejected { error, .. },
        } => assert_eq!(error, ErrorCode::HumanCredentialWrongScope),
        _ => panic!("expired credential was not rejected by the runtime"),
    }

    let mut caller_clock = takeover_request_json(&session, "nonce-1234567890");
    caller_clock["request"]["requested_at_ms"] = json!(3_000);
    let bytes = serde_json::to_vec(&caller_clock).unwrap();
    assert!(matches!(
        fixture
            .dispatcher
            .dispatch_json(&bytes, context(200, 2_000)),
        Err(PhoneApiError::Malformed)
    ));
    assert_eq!(fixture.adapter.dispatch_count(), 0);
    assert_eq!(fixture.adapter.human_dispatch_count(), 0);
}

#[test]
fn credential_failure_is_audited_fail_closed_and_replay_is_rejected() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let request = takeover_request_json(&session, "nonce-0123456789");
    fixture.verifier.fail.store(true, Ordering::SeqCst);
    let audit_before = fixture.audit.snapshot().len();

    let response = dispatch_value(&fixture, &request, context(200, 2_000)).unwrap();
    match response.outcome {
        PhoneApiOutcome::HumanTakeover {
            decision: HumanTakeoverDecision::Rejected { error, .. },
        } => assert_eq!(error, ErrorCode::HumanCredentialInvalid),
        _ => panic!("invalid credential was not rejected"),
    }
    assert!(fixture.audit.snapshot().len() > audit_before);
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(1)
    );
    assert_eq!(fixture.adapter.human_dispatch_count(), 0);

    fixture.verifier.fail.store(false, Ordering::SeqCst);
    let accepted = dispatch_value(&fixture, &request, context(201, 2_001)).unwrap();
    accepted_grant(&accepted);
    let replay = dispatch_value(&fixture, &request, context(202, 2_002)).unwrap();
    match replay.outcome {
        PhoneApiOutcome::HumanTakeover {
            decision: HumanTakeoverDecision::Rejected { error, .. },
        } => assert_eq!(error, ErrorCode::HumanCredentialReplayed),
        _ => panic!("replayed credential was not rejected"),
    }
}

#[test]
fn audit_failure_is_sticky_until_explicit_recovery() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let request = action_request_json(&session, OP_1, "key-1");
    fixture.audit.fail_next.store(true, Ordering::SeqCst);
    let error = dispatch_value(&fixture, &request, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::AuditUnavailable);
    let error = dispatch_value(&fixture, &request, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::AuditUnavailable);
    assert_eq!(fixture.adapter.dispatch_count(), 0);
    assert_eq!(fixture.runtime.queued_actions(), 0);

    let response =
        dispatch_value(&fixture, &empty_request("recover"), context(102, 1_002)).unwrap();
    assert!(matches!(response.outcome, PhoneApiOutcome::Recovered));
    assert!(fixture.runtime.session().is_none());
    assert_eq!(fixture.adapter.cleanup_calls.load(Ordering::SeqCst), 1);

    let fresh = open_as(&fixture, "session-2", "claim-2", 2, 2, 103, 1_003);
    assert_eq!(fresh.claim_epoch, ClaimEpoch::new(2));
    assert_eq!(fresh.session_generation, SessionGeneration::new(2));
}

#[test]
fn recovery_clears_old_authority_and_requires_a_fresh_typed_session() {
    let fixture = Fixture::new();
    let old = open(&fixture);
    let request = action_request_json(&old, OP_1, "key-1");
    dispatch_value(&fixture, &request, context(101, 1_001)).unwrap();
    dispatch_value(
        &fixture,
        &empty_request("dispatch_next"),
        context(102, 1_002),
    )
    .unwrap();
    assert_eq!(fixture.adapter.dispatch_count(), 1);

    dispatch_value(&fixture, &empty_request("recover"), context(103, 1_003)).unwrap();
    assert!(fixture.runtime.session().is_none());
    assert_eq!(fixture.adapter.cleanup_calls.load(Ordering::SeqCst), 1);
    let error = dispatch_value(&fixture, &request, context(104, 1_004)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::StaleSession);
    assert_eq!(fixture.adapter.dispatch_count(), 1);

    let fresh = open_as(&fixture, "session-2", "claim-2", 2, 2, 105, 1_005);
    assert_eq!(fresh.claim_epoch, ClaimEpoch::new(2));
    assert_ne!(fresh.session_id, old.session_id);
}

#[test]
fn malformed_oversized_unknown_version_and_unbounded_times_are_rejected() {
    let fixture = Fixture::new();
    assert!(matches!(
        fixture.dispatcher.decode_request(b"{"),
        Err(PhoneApiError::Malformed)
    ));
    let oversized = vec![b' '; MAX_PHONE_API_REQUEST_BYTES + 1];
    assert!(matches!(
        fixture.dispatcher.decode_request(&oversized),
        Err(PhoneApiError::Oversized { .. })
    ));

    let mut unknown_field = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    unknown_field["unexpected"] = json!(true);
    let bytes = serde_json::to_vec(&unknown_field).unwrap();
    assert!(matches!(
        fixture
            .dispatcher
            .dispatch_json(&bytes, context(100, 1_000)),
        Err(PhoneApiError::Malformed)
    ));

    let mut wrong_version = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    wrong_version["api_version"] = json!("3");
    let error = dispatch_value(&fixture, &wrong_version, context(100, 1_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut local = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    local["request"]["device_id"] = json!("local");
    let error = dispatch_value(&fixture, &local, context(100, 1_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert!(fixture.runtime.session().is_none());

    let mut future_evidence = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    future_evidence["request"]["backend_exclusivity"]["observed_at_ms"] = json!(1_001);
    let error = dispatch_value(&fixture, &future_evidence, context(100, 1_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert!(fixture.runtime.session().is_none());

    let session = open(&fixture);
    let mut slow = action_request_json(&session, OP_1, "key-1");
    slow["request"]["timeout_ms"] = json!(MAX_PHONE_API_TIMEOUT_MS + 1);
    let error = dispatch_value(&fixture, &slow, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::DeadlineExceeded);

    let mut distant = action_request_json(&session, OP_2, "key-2");
    distant["request"]["deadline"]["millis"] = json!(10_000);
    let error = dispatch_value(&fixture, &distant, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::DeadlineExceeded);
    assert_eq!(fixture.adapter.dispatch_count(), 0);
}

#[test]
fn ui_references_require_typed_session_binding_and_reject_legacy_local() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let mut foreign = action_request_json(&session, OP_1, "foreign-ui-key");
    foreign["request"]["action"] = json!({
        "action": "ui_reference",
        "params": {
            "reference": {
                "device_id": "device-2",
                "session_id": "session-2",
                "tree_id": "tree-1",
                "revision": 1,
                "node_id": "node-1",
                "expires_at_ms": 10_000
            },
            "expected_revision": 1
        }
    });
    let error = dispatch_value(&fixture, &foreign, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut local = action_request_json(&session, OP_2, "local-ui-key");
    local["request"]["action"] = json!({
        "action": "ui_reference",
        "params": {
            "reference": {
                "device_id": "local",
                "session_id": session.session_id.as_str(),
                "tree_id": "tree-1",
                "revision": 1,
                "node_id": "node-1",
                "expires_at_ms": 10_000
            },
            "expected_revision": 1
        }
    });
    let error = dispatch_value(&fixture, &local, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut expired = action_request_json(&session, OP_1, "expired-ui-key");
    expired["request"]["action"] = json!({
        "action": "ui_reference",
        "params": {
            "reference": {
                "device_id": session.device_id.as_str(),
                "session_id": session.session_id.as_str(),
                "tree_id": "tree-1",
                "revision": 1,
                "node_id": "node-1",
                "expires_at_ms": 1_001
            },
            "expected_revision": 1
        }
    });
    let error = dispatch_value(&fixture, &expired, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);

    let mut distant = action_request_json(&session, OP_2, "distant-ui-key");
    distant["request"]["action"] = json!({
        "action": "ui_reference",
        "params": {
            "reference": {
                "device_id": session.device_id.as_str(),
                "session_id": session.session_id.as_str(),
                "tree_id": "tree-1",
                "revision": 1,
                "node_id": "node-1",
                "expires_at_ms": 1_001 + MAX_PHONE_API_ABSOLUTE_TIME_AHEAD_MS + 1
            },
            "expected_revision": 1
        }
    });
    let error = dispatch_value(&fixture, &distant, context(101, 1_001)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert_eq!(fixture.adapter.dispatch_count(), 0);
}

#[test]
fn overlong_human_credential_ttl_is_rejected_before_authority_transition() {
    let fixture = Fixture::new();
    let session = open(&fixture);
    let mut request = takeover_request_json(&session, "nonce-0123456789");
    request["request"]["credential"]["expires_at_ms"] =
        json!(1_000 + MAX_HUMAN_CREDENTIAL_TTL_MS + 1);

    let error = dispatch_value(&fixture, &request, context(200, 2_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert!(fixture.verifier.consumed.lock().unwrap().is_empty());
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(1)
    );
    assert_eq!(fixture.adapter.human_dispatch_count(), 0);
}

#[test]
fn legacy_protocol_routes_remain_compatible_and_separate() {
    let controller = Controller::new(None);
    let devices = mgo_protocol::handle(mgo_protocol::Request::ListDevices, &controller);
    assert!(devices.ok);
    assert_eq!(devices.data["devices"][0]["id"], "local");

    let legacy: mgo_protocol::Request = serde_json::from_str(
        r#"{"op":"execute","device_id":"local","lease_id":1,"fence":1,"session_id":1,"action":{"action":"tap","params":{"x":1,"y":2}},"timeout_ms":500}"#,
    )
    .unwrap();
    assert!(matches!(legacy, mgo_protocol::Request::Execute { .. }));

    let rejected = mgo_protocol::handle(
        mgo_protocol::Request::Execute {
            device_id: "device-1".to_string(),
            lease_id: 1,
            fence: 1,
            session_id: 1,
            action: Action::Tap { x: 1, y: 2 },
            timeout_ms: 500,
        },
        &controller,
    );
    assert!(!rejected.ok);
    assert_eq!(rejected.data["error"]["code"], "unknown_device");

    let fixture = Fixture::new();
    let mut local = claim_request_json("session-1", "claim-1", 1, 1, 1_000);
    local["request"]["device_id"] = json!("local");
    let error = dispatch_value(&fixture, &local, context(100, 1_000)).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
}
