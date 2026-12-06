//! Direction D, end to end: phone -> paired computer -> desktop application.
//!
//! This module is deliberately one flow, not a collection of hand-assembled
//! fragments. The phone pairs with the computer over the deterministic mock
//! transport, opens a remote `ConnectedComputer` session on the real WP4b
//! `PeerBridge`, and the desktop asks the canonical binding for a remote lease.
//! The phone then wraps an action in a frozen `TargetActionEnvelope` carrying
//! `remote_lease_id`, sends it over the mock transport, and the real
//! `DesktopAuthorityRuntime` admits it and dispatches it to a recording
//! `DesktopInputAdapter`.
//!
//! The recording adapter implements the real backend seam but is not a platform
//! backend: it records envelopes in memory, never forwards them to an operating
//! system, never reads a frame, and never writes to disk. The `Tap` payload is
//! synthetic. The transport is `mgo-peer`'s deterministic `FakeTransport` and
//! `SecureChannel`/`MockCrypto`, not a socket, device, or network listener.
//!
//! Known limitation, stated rather than papered over: the frozen peer principal
//! mapping is AI-only (`map_actor` rejects a non-AI remote principal), so a
//! phone action crossing this bridge can never be admitted as a
//! `HumanBrokerVerified` actor. The phone-side human-priority path is therefore
//! represented by `MobileClient::human_priority()`, and the desktop-side human
//! decision is represented by a broker-verified local `human_takeover`; the
//! desktop authority refuses an AI-class takeover. This is the frozen contract,
//! not a shortcut: a paired phone must not be able to self-attest human
//! authority.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use mgo_conformance::fixtures::FixtureSet;
use mgo_conformance::{Direction as ConformanceDirection, Harness};
use mgo_core::peer_ports::{
    AuthenticateRequest, AuthorizeRemoteReply, AuthorizeRemoteRequest, IssueRemoteLeaseRequest,
    NegotiateRequest, OpenSessionRequest, PairRequest, PeerAuthorityHook, PeerBridgeError,
    PeerBridgeOperation, PeerBridgePort, PeerPolicyHook, PeerSessionHandle, ReconcileRemoteRequest,
    RemotePrincipalMapping, RemotePrincipalRequest, SecretProof,
};
use mgo_core::phase1::{
    action::{ActionPayload, DispatchAcceptance, DispatchReceipt},
    audit::{AuditEvent, AuditRecord, FenceTrigger},
    capability::{EvidenceKind, EvidenceReference, Sha256},
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
    error::ErrorCode,
    human::{ActorClass, ActorIdentity},
    idempotency::{CanonicalRequestHash, IdempotencyRecordState, OriginalOperationScope},
    identity::{
        ActorId, AppId, ClaimEpoch, CorrelationId, EvidenceId, FenceEpoch, IdempotencyKey, LeaseId,
        MonotonicMillis, OperationId, OsSessionId, OsUserId, PairingId, PeerId, RemotePrincipalId,
        RequestId, SessionGeneration, TargetId, TargetLineageId, TimestampMs, TransportGeneration,
    },
    result::{OperationOutcome, OperationState, WasDispatched},
    target::{
        RemoteLease, TargetAction, TargetActionEnvelope, TargetOperationResult, TargetSessionState,
    },
    version::{ProtocolVersion, SchemaVersion},
};
use mgo_daemon::desktop_runtime::{
    mock_store::MockDesktopAuthorityStore,
    model::{
        CanonicalDesktopPeerBridgeBinding, DesktopAdapterDispatch, DesktopAuditSink,
        DesktopAuthorityConfig, DesktopAuthorityOutcome, DesktopAuthoritySnapshot,
        DesktopBackendBinding, DesktopFenceCommand, DesktopHumanTakeoverCommand,
        DesktopInputAdapter, DesktopInputOutcome, DesktopPeerActivationContext,
        DesktopPeerBridgeBinding, DesktopRequestContext, DesktopReserveCommand,
        DesktopRuntimeError,
    },
    runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock},
};
use mgo_peer::{
    mobile_client::MobileClient,
    pairing::{MockKey, PairRecord, PairingAuthority, PeerIdentity, VersionWindow},
    session::{
        Epoch as PeerEpoch, HandbackState as PeerHandbackState, LeaseId as PeerLeaseId,
        LeaseState as PeerLeaseState, PeerBridge, RemoteLease as PeerRemoteLease,
        SessionId as PeerSessionId, SessionState as PeerSessionState,
    },
    transport::{
        Binding, BindingPolicy, FakeTransport, MockCrypto, PeerTransport, SecureChannel,
        TransportError,
    },
};
use mgo_phone_runtime::PhoneResidentAuthority;
use mgo_phone_runtime::peer_integration::{LocalPeerAudit, PeerIntegration};

/// The deterministic mock pairing proof used by `mgo_peer`'s mock bridge. It is
/// a documented test fixture, not a secret.
const MOCK_PAIR_PROOF: &[u8] = b"mgo-mock-pair-proof";
const PAIRING_ID: &str = "pair-direction-d-1";
const COMPUTER_PEER: &str = "computer-1";
const PHONE_PEER: &str = "phone-1";
const REMOTE_PRINCIPAL: &str = "remote-principal-1";
const PHONE_AI_ACTOR: &str = "phone-ai-actor";
const DESKTOP_HUMAN_ACTOR: &str = "desktop-human-1";
const TARGET_ID: &str = "target-direction-d";
const LEASE_ID: &str = "remote-lease-1";

fn operation_id(suffix: &str) -> OperationId {
    OperationId::new(format!("00000000-0000-4000-8000-{suffix}")).unwrap()
}

fn request_context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("direction-d-request-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("direction-d-correlation-{suffix}")).unwrap(),
    }
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new(format!("direction-d-evidence-{seed}")).unwrap(),
        kind: EvidenceKind::MockContract,
        source: "mgo-integration-direction-d".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([seed; 32]),
        interpretation: "mock-only direction-D activation evidence".into(),
    }
}

fn human_actor() -> ActorIdentity {
    ActorIdentity {
        actor_id: ActorId::new(DESKTOP_HUMAN_ACTOR).unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("os-user-1").unwrap()),
        os_session_id: Some(OsSessionId::new("os-session-1").unwrap()),
        harness: None,
    }
}

/// The direction-D authority scope. `ConnectedComputer` is a desktop-app target
/// carried over the phone's embedded deployment/clock domain, which is exactly
/// what the frozen `AuthorityScope` contract requires.
fn direction_d_scope(generation: SessionGeneration) -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-direction-d").unwrap(),
        target_id: TargetId::new(TARGET_ID).unwrap(),
        target_kind: TargetKind::DesktopApp,
        deployment_mode: DeploymentMode::MobileEmbedded,
        control_direction: ControlDirection::ConnectedComputer,
        device_id: None,
        app_id: Some(AppId::new("app-direction-d").unwrap()),
        surface_id: None,
        origin_peer_id: Some(PeerId::new(PHONE_PEER).unwrap()),
        pairing_id: Some(PairingId::new(PAIRING_ID).unwrap()),
        remote_principal_id: Some(RemotePrincipalId::new(REMOTE_PRINCIPAL).unwrap()),
        remote_session_generation: Some(generation),
    }
}

fn open_session_request() -> OpenSessionRequest {
    let generation = SessionGeneration::new(1);
    OpenSessionRequest {
        pairing_id: PairingId::new(PAIRING_ID).unwrap(),
        peer_id: PeerId::new(PHONE_PEER).unwrap(),
        remote_principal_id: RemotePrincipalId::new(REMOTE_PRINCIPAL).unwrap(),
        target_id: TargetId::new(TARGET_ID).unwrap(),
        authority_scope: direction_d_scope(generation),
        requested_generation: generation,
        requested_claim_epoch: ClaimEpoch::new(1),
        requested_fence_epoch: FenceEpoch::new(1),
    }
}

/// Build the deterministic transport-layer pairing record used by the mock
/// `SecureChannel`. `PeerBridge` keeps its own pairing state private, so this
/// fixture creates the same pairing identity, peers, and mock key through the
/// public `PairingAuthority` surface. It is only transport framing evidence; it
/// is not a second peer authority and it never issues sessions or leases.
fn mock_transport_pair() -> PairRecord {
    let mut authority = PairingAuthority::default();
    let computer = PeerIdentity::new(COMPUTER_PEER, "mgo-host-app").unwrap();
    let phone = PeerIdentity::new(PHONE_PEER, "mgo-mobile-app").unwrap();
    let nonce = "direction-d-transport-nonce-01";
    authority.begin(nonce, 0, 1_000_000).unwrap();
    authority
        .authenticate_with_id(
            nonce,
            PAIRING_ID,
            &computer,
            &computer,
            phone.clone(),
            MOCK_PAIR_PROOF,
            MOCK_PAIR_PROOF,
            VersionWindow {
                major: 1,
                min_minor: 0,
                max_minor: 0,
            },
            VersionWindow {
                major: 1,
                min_minor: 0,
                max_minor: 0,
            },
            BTreeMap::new(),
            MockKey::fixture(1),
            0,
            1_000_000,
        )
        .unwrap();
    authority.confirm(PAIRING_ID, &computer, 0).unwrap();
    authority.confirm(PAIRING_ID, &phone, 0).unwrap();
    authority.get(PAIRING_ID).unwrap().clone()
}

fn transport_round_trip(
    channel: &SecureChannel<MockCrypto>,
    pair: &PairRecord,
    transport: &Mutex<FakeTransport>,
    peer_id: &str,
    bytes: &[u8],
    now_ms: u64,
) -> Vec<u8> {
    let frame = channel.seal(pair, peer_id, bytes, now_ms).unwrap();
    transport.lock().unwrap().send(frame).unwrap();
    let frame = transport.lock().unwrap().receive().unwrap().unwrap();
    channel.open(pair, peer_id, &frame, now_ms).unwrap()
}

struct AllowPeerPolicy;

impl PeerPolicyHook for AllowPeerPolicy {
    fn authorize(
        &self,
        _actor: &ActorIdentity,
        _operation: PeerBridgeOperation,
    ) -> Result<(), PeerBridgeError> {
        Ok(())
    }
}

/// Desktop authority hook used by the canonical peer boundary. Principal
/// mapping is AI-only, matching the frozen contract. Authorization is delegated
/// to the real desktop runtime, so the peer bridge never makes a second
/// authority decision.
struct DirectionDAuthority {
    actor_id: ActorId,
    runtime: Arc<DesktopAuthorityRuntime>,
    clock: Arc<ManualDesktopClock>,
}

impl DirectionDAuthority {
    fn new(
        actor_id: &str,
        runtime: Arc<DesktopAuthorityRuntime>,
        clock: Arc<ManualDesktopClock>,
    ) -> Self {
        Self {
            actor_id: ActorId::new(actor_id).unwrap(),
            runtime,
            clock,
        }
    }

    fn actor_id(&self) -> &ActorId {
        &self.actor_id
    }

    fn actor(&self) -> ActorIdentity {
        ActorIdentity::ai_or_untrusted_same_user(self.actor_id.clone())
    }
}

fn map_desktop_peer_error(error: DesktopRuntimeError) -> PeerBridgeError {
    match error.error_code() {
        ErrorCode::StaleClaim | ErrorCode::StaleSession => PeerBridgeError::StaleSession,
        ErrorCode::StaleFence => PeerBridgeError::StaleFence,
        ErrorCode::PermissionDenied | ErrorCode::HumanActionNotAuthorized => {
            PeerBridgeError::PermissionDenied
        }
        ErrorCode::LedgerUnavailable | ErrorCode::LedgerCorrupt => {
            PeerBridgeError::AuthorityUnavailable
        }
        _ => PeerBridgeError::InvalidRequest,
    }
}

impl PeerAuthorityHook for DirectionDAuthority {
    fn map_remote_principal(
        &self,
        request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        Ok(RemotePrincipalMapping {
            remote_principal_id: request.session.remote_principal_id.clone(),
            pairing_id: request.session.pairing_id.clone(),
            peer_id: request.session.peer_id.clone(),
            session_id: request.session.session_id.clone(),
            session_generation: request.session.session_generation,
            target_id: request.session.target_id.clone(),
            actor: self.actor(),
            mapped_at: TimestampMs(0),
            evidence: None,
        })
    }

    fn authorize_remote_request(
        &self,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.runtime
            .authorize_remote_request(request, actor, self.clock.monotonic_at())
            .map_err(map_desktop_peer_error)
    }

    fn reconcile_remote_state(
        &self,
        _request: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }
}

/// Deterministic in-memory backend seam. It is the real
/// `DesktopInputAdapter` contract, but it records and returns the frozen result
/// shape instead of touching any operating-system input surface.
#[derive(Default)]
struct RecordingDesktopAdapter {
    dispatched: Mutex<Vec<TargetActionEnvelope>>,
    cancellations: Mutex<Vec<(DesktopBackendBinding, FenceEpoch)>>,
}

impl RecordingDesktopAdapter {
    fn dispatch_count(&self) -> usize {
        self.dispatched.lock().unwrap().len()
    }

    fn dispatched(&self) -> Vec<TargetActionEnvelope> {
        self.dispatched.lock().unwrap().clone()
    }

    fn cancellation_count(&self) -> usize {
        self.cancellations.lock().unwrap().len()
    }
}

impl DesktopInputAdapter for RecordingDesktopAdapter {
    fn dispatch(
        &self,
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> Result<DesktopAdapterDispatch, ErrorCode> {
        self.dispatched.lock().unwrap().push(envelope.clone());
        Ok(DesktopAdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: dispatched_at,
                accepted_at: Some(accepted_at),
                evidence: None,
            },
            result: TargetOperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                authority_scope: envelope.authority_scope.clone(),
                session_id: envelope.session_id.clone(),
                claim_id: envelope.claim_id.clone(),
                claim_epoch: envelope.claim_epoch,
                fence_epoch: envelope.fence_epoch,
                actor_id: envelope.actor.actor_id.clone(),
                operation_id: envelope.operation_id.clone(),
                state: OperationState::Completed,
                outcome: OperationOutcome::Completed,
                was_dispatched: WasDispatched::True,
                effect_confirmation: EffectConfirmation::Unsupported,
                delivery_disposition: DeliveryDisposition::DeliveredUnverified,
                lease_invalidated: false,
                error: None,
                evidence: None,
                accepted_at,
                dispatched_at: Some(dispatched_at),
                finished_at: Some(dispatched_at),
                reconciled_at: None,
            },
        })
    }

    fn cancel_and_confirm(
        &self,
        binding: &DesktopBackendBinding,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        self.cancellations
            .lock()
            .unwrap()
            .push((binding.clone(), fence_epoch));
        Ok(())
    }
}

#[derive(Default)]
struct RecordingDesktopAudit {
    records: Mutex<Vec<AuditRecord>>,
}

impl RecordingDesktopAudit {
    fn records(&self) -> Vec<AuditRecord> {
        self.records.lock().unwrap().clone()
    }
}

impl DesktopAuditSink for RecordingDesktopAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }
}

/// One direction-D scene. Every field is exercised by the tests below so a
/// missing wire cannot hide behind an unused struct member.
struct DirectionDHarness {
    authority: Arc<DirectionDAuthority>,
    bridge: Arc<PeerBridge>,
    runtime: Arc<DesktopAuthorityRuntime>,
    clock: Arc<ManualDesktopClock>,
    adapter: Arc<RecordingDesktopAdapter>,
    desktop_audit: Arc<RecordingDesktopAudit>,
    peer_audit: LocalPeerAudit,
    transport: Mutex<FakeTransport>,
    channel: SecureChannel<MockCrypto>,
    pair: PairRecord,
    handle: PeerSessionHandle,
    lease: RemoteLease,
    binding: DesktopBackendBinding,
}

impl DirectionDHarness {
    fn open() -> Self {
        let pair = mock_transport_pair();
        let transport = Mutex::new(
            FakeTransport::new(Binding::SameHostUsb, &BindingPolicy::default()).unwrap(),
        );
        let channel = SecureChannel::new(MockCrypto, PAIRING_ID, PHONE_PEER, 1);

        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let clock = Arc::new(ManualDesktopClock::new(
            TimestampMs(1_000),
            MonotonicMillis(10_000),
        ));
        let desktop_audit = Arc::new(RecordingDesktopAudit::default());
        let adapter = Arc::new(RecordingDesktopAdapter::default());
        let runtime = Arc::new(
            DesktopAuthorityRuntime::new(store, desktop_audit.clone(), clock.clone())
                .unwrap()
                .with_adapter(adapter.clone()),
        );
        let bridge = Arc::new(PeerBridge::new());
        let peer_audit = LocalPeerAudit::default();
        let authority = Arc::new(DirectionDAuthority::new(
            PHONE_AI_ACTOR,
            runtime.clone(),
            clock.clone(),
        ));

        // Pair, authenticate, and negotiate through the phone integration
        // adapter. Pairing proofs are sealed and opened over the mock transport
        // instead of being passed as a bare fixture.
        {
            let phone_authority = PhoneResidentAuthority::new(Vec::new());
            let integration = PeerIntegration::new(bridge.as_ref(), &phone_authority, &peer_audit);
            let proof_bytes = serde_json::to_vec(&SecretProof::new(MOCK_PAIR_PROOF.to_vec()))
                .expect("mock proof serializes");
            let pairing_proof: SecretProof = serde_json::from_slice(&transport_round_trip(
                &channel,
                &pair,
                &transport,
                PHONE_PEER,
                &proof_bytes,
                1,
            ))
            .expect("mock proof opens");
            let pairing = integration
                .pair(PairRequest {
                    pairing_id: PairingId::new(PAIRING_ID).unwrap(),
                    local_peer_id: PeerId::new(COMPUTER_PEER).unwrap(),
                    remote_peer_id: PeerId::new(PHONE_PEER).unwrap(),
                    requested_at: TimestampMs(0),
                    proof: pairing_proof,
                })
                .expect("phone pairs with the computer over the mock transport");
            assert_eq!(pairing.as_str(), PAIRING_ID);

            let authenticate_proof: SecretProof = serde_json::from_slice(&transport_round_trip(
                &channel,
                &pair,
                &transport,
                PHONE_PEER,
                &proof_bytes,
                1,
            ))
            .expect("mock proof opens");
            integration
                .authenticate(AuthenticateRequest {
                    pairing_id: PairingId::new(PAIRING_ID).unwrap(),
                    peer_id: PeerId::new(PHONE_PEER).unwrap(),
                    presented_at: TimestampMs(1),
                    proof: authenticate_proof,
                })
                .expect("phone authenticates to the paired computer");

            integration
                .negotiate(NegotiateRequest {
                    pairing_id: PairingId::new(PAIRING_ID).unwrap(),
                    peer_id: PeerId::new(PHONE_PEER).unwrap(),
                    supported_versions: vec![ProtocolVersion::CURRENT],
                })
                .expect("phone and computer negotiate a protocol version");
        }

        // Opening the session and issuing the lease fail closed through
        // `PeerIntegration`'s runtime hooks, so the real WP4b bridge is used
        // directly with the desktop-delegating authority hook.
        let handle = bridge
            .open_session(
                authority.as_ref(),
                &AllowPeerPolicy,
                &peer_audit,
                open_session_request(),
            )
            .expect("the computer opens a direction-D remote session");

        let activation = DesktopPeerActivationContext {
            actor_id: authority.actor_id().clone(),
            transport_generation: TransportGeneration::new(1),
            backend_exclusivity: evidence(1),
            monotonic_at: clock.monotonic_at(),
            request_id: RequestId::new("direction-d-activation-request").unwrap(),
            correlation_id: CorrelationId::new("direction-d-activation-correlation").unwrap(),
        };
        let canonical = CanonicalDesktopPeerBridgeBinding::new(bridge.clone(), runtime.clone());
        let lease = canonical
            .issue_remote_lease(
                authority.as_ref(),
                &AllowPeerPolicy,
                &peer_audit,
                IssueRemoteLeaseRequest {
                    session: handle.clone(),
                    lease_id: LeaseId::new(LEASE_ID).unwrap(),
                    allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
                    requested_ttl_ms: 10_000,
                    observed_at: clock.wall_at(),
                },
                activation,
            )
            .expect("the desktop authority issues the remote lease through the canonical owner");

        let binding = DesktopBackendBinding {
            authority_scope: handle.authority_scope.clone(),
            session_id: handle.session_id.clone(),
            daemon_boot_id: handle.daemon_boot_id.clone(),
            daemon_instance_id: handle.daemon_instance_id.clone(),
            backend_instance_id: handle.backend_instance_id.clone(),
            transport_generation: TransportGeneration::new(1),
            destination_epoch: 0,
        };

        Self {
            authority,
            bridge,
            runtime,
            clock,
            adapter,
            desktop_audit,
            peer_audit,
            transport,
            channel,
            pair,
            handle,
            lease,
            binding,
        }
    }

    fn envelope(&self, suffix: &str) -> TargetActionEnvelope {
        let actor = self.authority.actor();
        let original_scope = OriginalOperationScope {
            authority: self.handle.authority_scope.clone(),
            actor_id: actor.actor_id.clone(),
            claim_scope: None,
            claim_id: self.handle.claim_id.clone(),
            session_id: self.handle.session_id.clone(),
            session_generation: self.handle.session_generation,
            claim_epoch: self.handle.claim_epoch,
            fence_epoch: self.handle.fence_epoch,
        };
        TargetActionEnvelope {
            authority_scope: self.handle.authority_scope.clone(),
            session_id: self.handle.session_id.clone(),
            session_generation: self.handle.session_generation,
            claim_id: self.handle.claim_id.clone(),
            claim_epoch: self.handle.claim_epoch,
            fence_epoch: self.handle.fence_epoch,
            daemon_boot_id: self.handle.daemon_boot_id.clone(),
            daemon_instance_id: self.handle.daemon_instance_id.clone(),
            backend_instance_id: self.handle.backend_instance_id.clone(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            operation_id: operation_id(suffix),
            actor,
            action: ActionPayload::Tap { x: 0, y: 0 },
            original_scope,
            idempotency_key: IdempotencyKey::new(format!("direction-d-key-{suffix}")).unwrap(),
            canonical_hash: CanonicalRequestHash::from_bytes([2; 32]),
            payload_hash: CanonicalRequestHash::from_bytes([3; 32]),
            remote_lease_id: Some(self.lease.lease_id.clone()),
        }
    }

    fn authorize_request(&self, suffix: &str) -> AuthorizeRemoteRequest {
        let mut session = self.handle.clone();
        session.remote_lease = Some(self.lease.clone());
        AuthorizeRemoteRequest {
            session,
            target_id: self.handle.target_id.clone(),
            authority_scope: self.handle.authority_scope.clone(),
            remote_lease_id: Some(self.lease.lease_id.clone()),
            actor_id: self.authority.actor_id().clone(),
            operation_id: operation_id(suffix),
            idempotency_key: Some(
                IdempotencyKey::new(format!("direction-d-idem-{suffix}")).unwrap(),
            ),
            claim_id: self.handle.claim_id.clone(),
            claim_epoch: self.handle.claim_epoch,
            fence_epoch: self.handle.fence_epoch,
            requested_at: self.clock.wall_at(),
        }
    }

    fn authorize(&self, suffix: &str) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.bridge.authorize_remote_request(
            self.authority.as_ref(),
            &AllowPeerPolicy,
            &self.peer_audit,
            self.authorize_request(suffix),
        )
    }

    /// Carry the frozen action envelope across the mock transport exactly as the
    /// paired link would: serialize, seal, enqueue, dequeue, open, deserialize.
    fn deliver(&self, envelope: &TargetActionEnvelope) -> TargetActionEnvelope {
        let bytes = serde_json::to_vec(envelope).expect("action envelope serializes");
        let opened = transport_round_trip(
            &self.channel,
            &self.pair,
            &self.transport,
            PHONE_PEER,
            &bytes,
            self.clock.wall_at().0,
        );
        serde_json::from_slice(&opened).expect("action envelope opens")
    }

    fn input(
        &self,
        envelope: TargetActionEnvelope,
    ) -> Result<DesktopInputOutcome, DesktopRuntimeError> {
        self.runtime.input(DesktopReserveCommand {
            envelope,
            wall_at: self.clock.wall_at(),
            monotonic_at: self.clock.monotonic_at(),
            context: request_context("reserve"),
        })
    }

    fn snapshot(&self) -> DesktopAuthoritySnapshot {
        self.runtime
            .snapshot()
            .expect("the durable desktop snapshot loads")
            .expect("the desktop authority has a snapshot")
    }
}

fn live_session_count(snapshot: &DesktopAuthoritySnapshot) -> usize {
    snapshot
        .sessions
        .values()
        .filter(|session| {
            matches!(
                session.state,
                TargetSessionState::Open | TargetSessionState::Ready | TargetSessionState::Degraded
            )
        })
        .count()
}

fn dispatched_record(
    outcome: DesktopInputOutcome,
) -> mgo_core::phase1::idempotency::IdempotencyRecord {
    let DesktopInputOutcome::Dispatched { record } = outcome else {
        panic!("the desktop authority must dispatch the phone action");
    };
    record
}

/// The one flow: phone pairs with the computer over the mock transport, opens a
/// remote session, the desktop issues a remote lease, the phone authorizes and
/// sends an action, and the real desktop authority dispatches it to the adapter.
#[test]
fn direction_d_phone_action_crosses_peer_bridge_to_desktop_authority() {
    let harness = DirectionDHarness::open();

    let envelope = harness.envelope("000000000001");
    let reply = harness
        .authorize("000000000001")
        .expect("the desktop authority authorizes the phone request");
    assert_eq!(reply.operation_id, envelope.operation_id);
    assert_eq!(reply.authorized_at, harness.clock.wall_at());

    let transported = harness.deliver(&envelope);
    assert_eq!(
        transported, envelope,
        "the frozen action envelope survives the mock transport unchanged"
    );

    let record = dispatched_record(
        harness
            .input(transported.clone())
            .expect("the desktop authority admits and dispatches the action"),
    );
    assert_eq!(record.operation_id, envelope.operation_id);
    assert_eq!(record.state, IdempotencyRecordState::Terminal);
    let terminal = record
        .target_terminal_result
        .as_ref()
        .expect("a committed terminal target result");
    assert_eq!(terminal.state, OperationState::Completed);
    assert_eq!(terminal.was_dispatched, WasDispatched::True);

    let dispatched = harness.adapter.dispatched();
    assert_eq!(
        dispatched,
        vec![transported],
        "the desktop backend receives exactly the one transported action"
    );
    assert_eq!(harness.adapter.cancellation_count(), 0);

    let snapshot = harness.snapshot();
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(live_session_count(&snapshot), 1);
    assert!(snapshot.claims.is_empty());
    assert!(snapshot.leases.is_empty());
    assert_eq!(snapshot.idempotency.len(), 1);
    assert_eq!(snapshot.activation_receipts.len(), 1);
    let session_id = snapshot
        .sessions
        .keys()
        .next()
        .expect("the one remote session");
    assert_eq!(session_id.as_str(), "remote-session-1");

    // The WP4b bridge recorded the peer-owned session and lease; the desktop
    // runtime recorded the one durable action and its receipt. There is no third
    // ledger.
    let operations: Vec<PeerBridgeOperation> = harness
        .peer_audit
        .events()
        .into_iter()
        .map(|event| event.0)
        .collect();
    assert!(operations.contains(&PeerBridgeOperation::OpenSession));
    assert!(operations.contains(&PeerBridgeOperation::IssueRemoteLease));
    assert!(operations.contains(&PeerBridgeOperation::AuthorizeRemoteRequest));

    let issued = harness
        .desktop_audit
        .records()
        .into_iter()
        .find(|record| matches!(&record.event, AuditEvent::RemoteLeaseIssued { .. }))
        .expect("the confirmed remote lease is audited");
    assert_eq!(issued.device_id, None);
    assert_eq!(
        issued.actor.actor_id,
        Some(ActorId::new(PHONE_AI_ACTOR).unwrap())
    );
    assert_eq!(issued.actor.actor_class, ActorClass::AiOrUntrustedSameUser);
}

/// Property 1: the action is refused before the adapter unless it names the
/// exact remote lease issued for the direction-D session.
#[test]
fn direction_d_remote_lease_is_required_before_the_adapter() {
    let harness = DirectionDHarness::open();

    let mut missing = harness.envelope("000000000002");
    missing.remote_lease_id = None;
    let error = harness
        .input(missing)
        .expect_err("an envelope without a remote lease is refused");
    assert_eq!(error.error_code(), ErrorCode::InvalidRequest);

    let mut wrong = harness.envelope("000000000003");
    wrong.remote_lease_id = Some(LeaseId::new("remote-lease-never-issued").unwrap());
    let error = harness
        .input(wrong)
        .expect_err("an envelope with an unknown remote lease is refused");
    assert_eq!(error.error_code(), ErrorCode::InvalidRequest);

    assert_eq!(harness.adapter.dispatch_count(), 0);
    assert!(harness.snapshot().idempotency.is_empty());
}

/// Property 2: a desktop-side fence is terminal for the remote action. The
/// phone's next request is refused by the desktop authority and the adapter sees
/// nothing.
#[test]
fn direction_d_fenced_desktop_session_stops_remote_action() {
    let harness = DirectionDHarness::open();
    let outcome = harness
        .runtime
        .fence(DesktopFenceCommand {
            binding: harness.binding.clone(),
            expected_fence_epoch: FenceEpoch::new(1),
            next_fence_epoch: FenceEpoch::new(2),
            trigger: FenceTrigger::EmergencyFence,
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: request_context("fence"),
        })
        .expect("the desktop fences its own session");
    assert_eq!(
        outcome,
        DesktopAuthorityOutcome::Fenced {
            previous_fence_epoch: FenceEpoch::new(1),
            fence_epoch: FenceEpoch::new(2),
        }
    );
    assert_eq!(harness.adapter.cancellation_count(), 1);

    assert_eq!(
        harness.authorize("000000000004"),
        Err(PeerBridgeError::StaleSession),
        "the peer bridge delegates to the fenced desktop authority"
    );
    let error = harness
        .input(harness.envelope("000000000005"))
        .expect_err("the fenced authority refuses the next remote action");
    assert_eq!(error.error_code(), ErrorCode::StaleSession);
    assert_eq!(harness.adapter.dispatch_count(), 0);

    let snapshot = harness.snapshot();
    let session = snapshot
        .sessions
        .values()
        .next()
        .expect("the fenced session is retained as evidence");
    assert_eq!(session.state, TargetSessionState::Fenced);
    assert_eq!(session.remote_lease, None);
    assert_eq!(snapshot.fence_evidence.len(), 1);
}

/// Property 3: a desktop-side human takeover wins immediately. The old phone
/// action is refused, and a forged next-fence handle is rejected by the bridge's
/// stored-handle equality before any authority call.
#[test]
fn direction_d_desktop_human_takeover_beats_the_phone() {
    let harness = DirectionDHarness::open();
    let outcome = harness
        .runtime
        .human_takeover(DesktopHumanTakeoverCommand {
            binding: harness.binding.clone(),
            actor: human_actor(),
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: request_context("takeover"),
        })
        .expect("a broker-verified desktop human takes over");
    assert_eq!(
        outcome,
        DesktopAuthorityOutcome::HumanTakeover {
            fence_epoch: FenceEpoch::new(2),
        }
    );
    assert_eq!(harness.adapter.cancellation_count(), 1);

    assert_eq!(
        harness.authorize("000000000006"),
        Err(PeerBridgeError::StaleSession)
    );
    let error = harness
        .input(harness.envelope("000000000007"))
        .expect_err("the original phone action cannot pass the takeover");
    assert_eq!(error.error_code(), ErrorCode::StaleSession);

    // A phone cannot out-run the takeover by presenting a higher fence epoch:
    // the bridge compares against its stored handle and refuses before any
    // authority is consulted.
    let mut forged = harness.authorize_request("000000000008");
    let mut forged_lease = harness.lease.clone();
    forged_lease.fence_epoch = FenceEpoch::new(2);
    forged.session.fence_epoch = FenceEpoch::new(2);
    forged.session.remote_lease = Some(forged_lease);
    forged.fence_epoch = FenceEpoch::new(2);
    assert_eq!(
        harness.bridge.authorize_remote_request(
            harness.authority.as_ref(),
            &AllowPeerPolicy,
            &harness.peer_audit,
            forged,
        ),
        Err(PeerBridgeError::StaleFence)
    );
    assert_eq!(harness.adapter.dispatch_count(), 0);
}

/// Property 4: the phone's human-priority path is honoured on the phone and the
/// desktop records only a broker-verified human takeover, never an AI claim.
#[test]
fn direction_d_phone_human_priority_is_audited_as_human() {
    let harness = DirectionDHarness::open();

    let mut client = MobileClient::new(PeerIdentity::new(PHONE_PEER, "mgo-mobile-app").unwrap());
    client.apply_pair(&harness.pair, harness.clock.wall_at().0);
    assert!(client.paired_computer.is_some());
    client.open_remote(
        PeerSessionId(harness.handle.session_id.as_str().to_owned()),
        PeerEpoch(harness.handle.session_generation.get()),
        PeerEpoch(harness.handle.fence_epoch.get()),
        PeerRemoteLease {
            id: PeerLeaseId(1),
            state: PeerLeaseState::Active,
            issued_at: harness.lease.issued_at.0,
            expires_at: harness.lease.expires_at.0,
        },
    );
    client.human_priority();
    let view = client.session.as_ref().expect("the phone remote view");
    assert_eq!(view.state, PeerSessionState::Fenced);
    assert_eq!(view.lease_state, PeerLeaseState::Fenced);
    assert_eq!(view.remote_input, PeerHandbackState::HumanPriorityPending);

    // An AI-class actor cannot claim human takeover authority.
    let before = harness.snapshot();
    let error = harness
        .runtime
        .human_takeover(DesktopHumanTakeoverCommand {
            binding: harness.binding.clone(),
            actor: harness.authority.actor(),
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: request_context("ai-takeover"),
        })
        .expect_err("an AI-class actor is not a human takeover");
    assert_eq!(error.error_code(), ErrorCode::HumanActionNotAuthorized);
    assert_eq!(harness.snapshot(), before);

    // The broker-verified human takeover is the only accepted human transition,
    // and it is audited with the frozen human actor class.
    let outcome = harness
        .runtime
        .human_takeover(DesktopHumanTakeoverCommand {
            binding: harness.binding.clone(),
            actor: human_actor(),
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: request_context("human-takeover"),
        })
        .expect("the broker-verified human takes over");
    assert_eq!(
        outcome,
        DesktopAuthorityOutcome::HumanTakeover {
            fence_epoch: FenceEpoch::new(2),
        }
    );
    assert_eq!(harness.adapter.cancellation_count(), 1);
    let fence_changed = harness
        .desktop_audit
        .records()
        .into_iter()
        .find(|record| matches!(&record.event, AuditEvent::FenceChanged { .. }))
        .expect("the human takeover is audited");
    assert_eq!(
        fence_changed.actor.actor_id,
        Some(ActorId::new(DESKTOP_HUMAN_ACTOR).unwrap())
    );
    assert_eq!(
        fence_changed.actor.actor_class,
        ActorClass::HumanBrokerVerified
    );

    assert_eq!(
        harness.authorize("000000000009"),
        Err(PeerBridgeError::StaleSession),
        "the phone cannot act after the desktop human takeover"
    );
    assert_eq!(harness.adapter.dispatch_count(), 0);
}

/// Property 5: the action crosses the bridge and lands on the one desktop
/// authority. There is no second claim, lease, fence, or idempotency ledger on
/// the phone side.
#[test]
fn direction_d_has_no_second_authority() {
    let harness = DirectionDHarness::open();
    harness
        .authorize("00000000000a")
        .expect("the desktop authority authorizes");
    dispatched_record(
        harness
            .input(harness.envelope("00000000000a"))
            .expect("the action is dispatched"),
    );

    let snapshot = harness.snapshot();
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(live_session_count(&snapshot), 1);
    assert!(snapshot.claims.is_empty());
    assert!(snapshot.leases.is_empty());
    assert_eq!(snapshot.idempotency.len(), 1);
    assert_eq!(snapshot.activation_receipts.len(), 1);
    assert_eq!(snapshot.fence_evidence.len(), 0);
    assert_eq!(harness.adapter.dispatch_count(), 1);

    // The peer-owned state machine holds exactly one session and one lease
    // issuance; it does not own a second action ledger.
    let operations = harness.peer_audit.events();
    let count = |operation: PeerBridgeOperation| {
        operations
            .iter()
            .filter(|event| event.0 == operation)
            .count()
    };
    assert_eq!(count(PeerBridgeOperation::OpenSession), 1);
    assert_eq!(count(PeerBridgeOperation::IssueRemoteLease), 1);
    assert_eq!(count(PeerBridgeOperation::AuthorizeRemoteRequest), 1);
}

/// The direction-D surfaces are frozen mocks: approved transport bindings only,
/// the frozen conformance vector and harness for direction D, and the standard
/// paired-computer fixture.
#[test]
fn direction_d_transport_and_conformance_are_frozen_mock_surfaces() {
    let policy = BindingPolicy::default();
    assert!(policy.approves(&Binding::SameHostUsb).is_ok());
    assert!(policy.approves(&Binding::Loopback).is_ok());
    for binding in [
        Binding::PublicInternet,
        Binding::Relay,
        Binding::CloudBroker,
        Binding::ArbitraryTunnel,
        Binding::Unknown,
    ] {
        assert_eq!(
            policy.approves(&binding),
            Err(TransportError::UnsupportedBinding)
        );
    }

    let vector: serde_json::Value = serde_json::from_str(include_str!(
        "../../mgo-conformance/vectors/12-remote-lease-fence.json"
    ))
    .expect("the frozen direction-D vector parses");
    assert_eq!(vector["suite"].as_str(), Some("12-remote-lease-fence"));
    assert_eq!(vector["mock"].as_bool(), Some(true));
    let cases = vector["cases"].as_array().expect("the vector has cases");
    assert_eq!(cases.len(), 10);
    assert!(cases.iter().all(|case| {
        case["direction"].as_str() == Some("connected_computer")
            && case["mode"].as_str() == Some("mobile_embedded")
            && case["fixture_id"].as_str() == Some("computer-daemon-paired-alpha")
    }));
    assert!(cases.iter().any(|case| {
        case["id"].as_str() == Some("computer_daemon_dispatch_allowed")
            && case["expected"]["allowed"].as_bool() == Some(true)
            && case["expected"]["sole_desktop_authority"].as_bool() == Some(true)
    }));

    let report = Harness::default()
        .run_suite()
        .expect("the frozen mock conformance suite passes");
    assert!(report.mock_only);
    let ids: Vec<&str> = report
        .checks
        .iter()
        .map(|check| check.id.as_str())
        .collect();
    assert!(ids.contains(&"remote.desktop_authority_and_wp4b_endpoint"));
    assert!(ids.contains(&"remote.lease_fence_and_reconnect"));
    assert!(report.checks.iter().all(|check| check.passed));

    let fixtures = FixtureSet::standard();
    let fixture = fixtures
        .get("computer-daemon-paired-alpha")
        .expect("the standard paired-computer fixture");
    assert_eq!(fixture.direction, ConformanceDirection::ConnectedComputer);
}
