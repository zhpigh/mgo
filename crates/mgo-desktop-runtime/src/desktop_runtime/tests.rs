use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use mgo_core::phase1::{
    action::{ActionPayload, DispatchAcceptance, DispatchReceipt},
    audit::{AuditEvent, AuditRecord, FenceTrigger},
    capability::{EvidenceKind, EvidenceReference, Sha256},
    claim::ClaimState,
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::{AuthorityScope, ControlDirection, DeploymentMode},
    error::{ContractError, ErrorCode},
    human::{ActorClass, ActorIdentity},
    idempotency::{CanonicalRequestHash, OriginalOperationScope},
    identity::{
        ActorId, AppId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId,
        DaemonInstanceId, FenceEpoch, IdempotencyKey, LeaseId, MonotonicMillis, OperationId,
        PairingId, PeerId, RemotePrincipalId, RequestId, SessionGeneration, SessionId, TargetId,
        TargetLineageId, TimestampMs, TransportGeneration, UiGeneration,
    },
    result::{OperationOutcome, OperationState, WasDispatched},
    session::LeaseState,
    target::{
        RemoteLease, TargetAction, TargetActionEnvelope, TargetObservation, TargetOperationResult,
        TargetSessionState, TargetUiNode,
    },
    transfer::TransferRecord,
    version::{ProtocolVersion, SchemaVersion},
};

use mgo_core::peer_ports::*;

use super::{
    mock_store::MockDesktopAuthorityStore,
    model::{
        CanonicalDesktopPeerBridgeBinding, DesktopActivateCommand, DesktopActivationReceipt,
        DesktopActivationRecovery, DesktopAdapterDispatch, DesktopAuditSink,
        DesktopAuthorityConfig, DesktopAuthorityOutcome, DesktopAuthoritySnapshot,
        DesktopBackendBinding, DesktopConnectRequest, DesktopFenceCommand, DesktopHeartbeatCommand,
        DesktopHumanTakeoverCommand, DesktopInputAdapter, DesktopLeaseCommandRequest,
        DesktopLeaseOperation, DesktopPeerActivationContext, DesktopPeerBridgeBinding,
        DesktopReleaseCommand, DesktopRequestContext, DesktopReserveCommand, DesktopRuntimeError,
        UnavailableDesktopAuthorityStore,
    },
    runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock},
};

#[derive(Default)]
struct RecordingAdapter {
    calls: Mutex<usize>,
    cancellations: Mutex<usize>,
    fail: Mutex<bool>,
}

impl DesktopInputAdapter for RecordingAdapter {
    fn dispatch(
        &self,
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> Result<DesktopAdapterDispatch, ErrorCode> {
        *self.calls.lock().unwrap() += 1;
        if *self.fail.lock().unwrap() {
            return Err(ErrorCode::BackendError);
        }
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
        _binding: &DesktopBackendBinding,
        _fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        *self.cancellations.lock().unwrap() += 1;
        Ok(())
    }
}

#[derive(Default)]
struct RecordingAudit {
    records: Mutex<Vec<AuditRecord>>,
    fail: Mutex<bool>,
    fail_on_append: Mutex<Option<usize>>,
}

impl DesktopAuditSink for RecordingAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        let fail = {
            let mut records = self.records.lock().unwrap();
            let should_fail = *self.fail.lock().unwrap()
                || self
                    .fail_on_append
                    .lock()
                    .unwrap()
                    .is_some_and(|target| records.len() + 1 == target);
            if should_fail {
                true
            } else {
                records.push(record);
                false
            }
        };
        if fail {
            return Err(ErrorCode::AuditUnavailable);
        }
        Ok(())
    }
}

struct RecordingPeerAuthority {
    actor_id: ActorId,
    /// Counts the delegated mapping resolutions. The canonical issuance path
    /// must reuse the prevalidated mapping instead of resolving a second one.
    mappings: Arc<Mutex<usize>>,
}

impl RecordingPeerAuthority {
    fn new(actor_id: &str) -> Self {
        Self::with_counter(actor_id, Arc::new(Mutex::new(0)))
    }

    fn with_counter(actor_id: &str, mappings: Arc<Mutex<usize>>) -> Self {
        Self {
            actor_id: ActorId::new(actor_id).unwrap(),
            mappings,
        }
    }
}

impl PeerAuthorityHook for RecordingPeerAuthority {
    fn map_remote_principal(
        &self,
        request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        *self.mappings.lock().unwrap() += 1;
        if request.session.remote_principal_id.as_str() != "principal-1" {
            return Err(PeerBridgeError::Unauthenticated);
        }
        Ok(RemotePrincipalMapping {
            remote_principal_id: request.session.remote_principal_id.clone(),
            pairing_id: request.session.pairing_id.clone(),
            peer_id: request.session.peer_id.clone(),
            session_id: request.session.session_id.clone(),
            session_generation: request.session.session_generation,
            target_id: request.session.target_id.clone(),
            actor: ActorIdentity::ai_or_untrusted_same_user(self.actor_id.clone()),
            mapped_at: TimestampMs(1_000),
            evidence: None,
        })
    }

    fn authorize_remote_request(
        &self,
        _: &AuthorizeRemoteRequest,
        _: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn reconcile_remote_state(
        &self,
        _: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }
}

/// Deterministic canonical-owner mock. It retains the exact remote lease and
/// can lose the acknowledgment afterward; it is not a second peer state machine
/// and deliberately rejects every unrelated operation.
struct RecordingCanonicalBridge {
    issued: Mutex<Option<RemoteLease>>,
    issue_attempts: Mutex<usize>,
    lose_ack: bool,
}

impl RecordingCanonicalBridge {
    fn new(lose_ack: bool) -> Self {
        Self {
            issued: Mutex::new(None),
            issue_attempts: Mutex::new(0),
            lose_ack,
        }
    }
}

impl PeerBridgePort for RecordingCanonicalBridge {
    fn pair(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: PairRequest,
    ) -> Result<PairingId, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn authenticate(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn negotiate(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: NegotiateRequest,
    ) -> Result<NegotiateReply, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn open_session(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        _: OpenSessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn renew_session(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        _: SessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn fence_session(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: FenceRequest,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn revoke_pairing(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: RevokePairingRequest,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn close_session(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: SessionRequest,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn map_remote_principal(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        _: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn authorize_remote_request(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        _: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn reconcile_remote_state(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn issue_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        validate_peer_request(&PeerBridgeRequest::IssueRemoteLease(request.clone()))
            .map_err(|_| PeerBridgeError::InvalidRequest)?;
        // Mirror the canonical owner: the remote principal is mapped and the
        // policy is consulted before any lease state is mutated.
        let asserted_actor_id = ActorId::new(request.session.remote_principal_id.as_str())
            .map_err(|_| PeerBridgeError::InvalidRequest)?;
        let mapping_request = RemotePrincipalRequest {
            session: request.session.clone(),
            asserted_actor_id,
        };
        let mapping = authority.map_remote_principal(&mapping_request)?;
        mapping
            .validate(&mapping_request)
            .map_err(|_| PeerBridgeError::InvalidRequest)?;
        policy.authorize(
            &mapping.actor,
            mgo_core::peer_ports::PeerBridgeOperation::IssueRemoteLease,
        )?;
        let lease = RemoteLease {
            lease_id: request.lease_id,
            pairing_id: request.session.pairing_id,
            origin_peer_id: request.session.peer_id,
            remote_principal_id: request.session.remote_principal_id,
            authority_scope: request.session.authority_scope,
            target_session_id: request.session.session_id,
            target_session_generation: request.session.session_generation,
            claim_id: request.session.claim_id,
            claim_epoch: request.session.claim_epoch,
            fence_epoch: request.session.fence_epoch,
            allowed_actions: request.allowed_actions,
            issued_at: request.observed_at,
            expires_at: TimestampMs(
                request
                    .observed_at
                    .0
                    .checked_add(request.requested_ttl_ms)
                    .ok_or(PeerBridgeError::InvalidRequest)?,
            ),
            capabilities: request.session.capabilities,
            policy: request.session.policy,
        };
        lease
            .validate()
            .map_err(|_| PeerBridgeError::InvalidRequest)?;
        *self.issue_attempts.lock().unwrap() += 1;
        *self.issued.lock().unwrap() = Some(lease.clone());
        if self.lose_ack {
            Err(PeerBridgeError::OutcomeUnknown)
        } else {
            Ok(lease)
        }
    }

    fn renew_remote_lease(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerPolicyHook,
        _: &dyn PeerAuditHook,
        _: RenewRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn fence_remote_lease(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn revoke_remote_lease(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn transfer_manifest(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: TransferRequest,
    ) -> Result<mgo_core::phase1::transfer::StagedTransfer, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn authorize_activation(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: ActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn commit_activation(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: CommitActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn get_activation_status(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: ActivationStatusRequest,
    ) -> Result<mgo_core::phase1::transfer::ActivationStatusReply, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn mark_destination_ready(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: DestinationReadyRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn abort_transfer(
        &self,
        _: &dyn PeerAuthorityHook,
        _: &dyn PeerAuditHook,
        _: AbortTransferRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        Err(PeerBridgeError::AuthorityUnavailable)
    }
}

struct RecordingActivationRecovery {
    bridge: Arc<RecordingCanonicalBridge>,
    calls: Mutex<usize>,
}

impl RecordingActivationRecovery {
    fn new(bridge: Arc<RecordingCanonicalBridge>) -> Self {
        Self {
            bridge,
            calls: Mutex::new(0),
        }
    }
}

impl DesktopActivationRecovery for RecordingActivationRecovery {
    fn recover_activation(
        &self,
        receipt: &DesktopActivationReceipt,
        _: TimestampMs,
    ) -> Result<RemoteLease, DesktopRuntimeError> {
        let issued = self
            .bridge
            .issued
            .lock()
            .unwrap()
            .clone()
            .ok_or(PeerBridgeError::OutcomeUnknown)?;
        if issued != receipt.lease {
            return Err(PeerBridgeError::OutcomeUnknown.into());
        }
        *self.calls.lock().unwrap() += 1;
        Ok(issued)
    }
}

struct AllowPeerPolicy;

impl PeerPolicyHook for AllowPeerPolicy {
    fn authorize(&self, _: &ActorIdentity, _: PeerBridgeOperation) -> Result<(), PeerBridgeError> {
        Ok(())
    }
}

struct NoopPeerAudit;

impl PeerAuditHook for NoopPeerAudit {
    fn record(
        &self,
        _: mgo_core::peer_ports::PeerBridgeOperation,
        _: &mgo_core::peer_ports::PeerAuditContext,
        _: TimestampMs,
    ) {
    }
}

struct Fixture {
    runtime: DesktopAuthorityRuntime,
    adapter: Arc<RecordingAdapter>,
    audit: Arc<RecordingAudit>,
    clock: Arc<ManualDesktopClock>,
    binding: DesktopBackendBinding,
    actor: ActorIdentity,
    context: DesktopRequestContext,
    claim_epoch: ClaimEpoch,
    session_generation: SessionGeneration,
    fence_epoch: FenceEpoch,
}

impl Fixture {
    fn new() -> Self {
        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let adapter = Arc::new(RecordingAdapter::default());
        let audit = Arc::new(RecordingAudit::default());
        let clock = Arc::new(ManualDesktopClock::new(
            TimestampMs(1_000),
            MonotonicMillis(10_000),
        ));
        let runtime = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
            .unwrap()
            .with_adapter(adapter.clone());
        let binding = DesktopBackendBinding {
            authority_scope: scope(),
            session_id: SessionId::new("desktop-session-1").unwrap(),
            daemon_boot_id: BootId::new("boot-1").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
            destination_epoch: 0,
        };
        let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-1").unwrap());
        let context = context("request-1");
        let request = DesktopConnectRequest {
            binding: binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            actor_id: actor.actor_id.clone(),
            allowed_actions: BTreeSet::from([
                TargetAction::Observe,
                TargetAction::Act,
                TargetAction::HumanTakeover,
                TargetAction::EmergencyFence,
            ]),
            capability_evidence_hash: Sha256::from_bytes([1; 32]),
            backend_exclusivity: evidence(1),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context.clone(),
        };
        assert!(matches!(
            runtime.connect(request),
            Ok(DesktopAuthorityOutcome::Connected { .. })
        ));
        let DesktopAuthorityOutcome::Activated {
            claim_epoch,
            session_generation,
            fence_epoch,
        } = runtime
            .activate(DesktopActivateCommand {
                binding: binding.clone(),
                claim_id: ClaimId::new("claim-1").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                fence_epoch: FenceEpoch::new(1),
                wall_at: clock.wall_at(),
                monotonic_at: clock.monotonic_at(),
                context: context.clone(),
            })
            .unwrap()
        else {
            panic!("connect/activate must succeed");
        };
        Self {
            runtime,
            adapter,
            audit,
            clock,
            binding,
            actor,
            context,
            claim_epoch,
            session_generation,
            fence_epoch,
        }
    }

    fn envelope(&self, suffix: &str) -> TargetActionEnvelope {
        let original_scope = OriginalOperationScope {
            authority: self.binding.authority_scope.clone(),
            actor_id: self.actor.actor_id.clone(),
            claim_scope: None,
            claim_id: ClaimId::new("claim-1").unwrap(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_epoch: self.claim_epoch,
            fence_epoch: self.fence_epoch,
        };
        TargetActionEnvelope {
            authority_scope: self.binding.authority_scope.clone(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: self.claim_epoch,
            fence_epoch: self.fence_epoch,
            daemon_boot_id: self.binding.daemon_boot_id.clone(),
            daemon_instance_id: self.binding.daemon_instance_id.clone(),
            backend_instance_id: self.binding.backend_instance_id.clone(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            operation_id: OperationId::new(format!("00000000-0000-4000-8000-{suffix}")).unwrap(),
            actor: self.actor.clone(),
            action: ActionPayload::Tap { x: 1, y: 2 },
            original_scope,
            idempotency_key: IdempotencyKey::new(format!("key-{suffix}")).unwrap(),
            canonical_hash: CanonicalRequestHash::from_bytes([2; 32]),
            payload_hash: CanonicalRequestHash::from_bytes([3; 32]),
            remote_lease_id: None,
        }
    }

    fn input(&self, suffix: &str) -> super::model::DesktopInputOutcome {
        self.runtime
            .input(DesktopReserveCommand {
                envelope: self.envelope(suffix),
                wall_at: self.clock.wall_at(),
                monotonic_at: self.clock.monotonic_at(),
                context: self.context.clone(),
            })
            .unwrap()
    }

    fn observation(&self) -> TargetObservation {
        TargetObservation {
            authority_scope: self.binding.authority_scope.clone(),
            session_id: self.binding.session_id.clone(),
            daemon_boot_id: self.binding.daemon_boot_id.clone(),
            daemon_instance_id: self.binding.daemon_instance_id.clone(),
            backend_instance_id: self.binding.backend_instance_id.clone(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            ui_generation: UiGeneration::new(1),
            revision: 1,
            nodes: vec![TargetUiNode {
                node_id: "node-1".into(),
                parent_id: None,
                visible: true,
                enabled: true,
            }],
        }
    }
}

struct RemoteActivationFixture {
    runtime: Arc<DesktopAuthorityRuntime>,
    store: Arc<MockDesktopAuthorityStore>,
    audit: Arc<RecordingAudit>,
    adapter: Arc<RecordingAdapter>,
    clock: Arc<ManualDesktopClock>,
    bridge: Arc<RecordingCanonicalBridge>,
    binding: CanonicalDesktopPeerBridgeBinding,
    request: IssueRemoteLeaseRequest,
    context: DesktopPeerActivationContext,
    /// Delegated remote-principal mapping resolutions performed by the
    /// authority hook. The canonical issuance must reuse the prevalidated
    /// mapping instead of resolving a second one.
    authority_mappings: Arc<Mutex<usize>>,
}

impl RemoteActivationFixture {
    fn new(lose_ack: bool) -> Self {
        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let clock = Arc::new(ManualDesktopClock::new(
            TimestampMs(1_000),
            MonotonicMillis(10_000),
        ));
        let audit = Arc::new(RecordingAudit::default());
        let adapter = Arc::new(RecordingAdapter::default());
        let runtime = Arc::new(
            DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
                .unwrap()
                .with_adapter(adapter.clone()),
        );
        let mut authority = scope();
        authority.control_direction = ControlDirection::ConnectedComputer;
        authority.deployment_mode = DeploymentMode::MobileEmbedded;
        authority.origin_peer_id = Some(PeerId::new("phone-peer").unwrap());
        authority.pairing_id = Some(PairingId::new("pairing-1").unwrap());
        authority.remote_principal_id = Some(RemotePrincipalId::new("principal-1").unwrap());
        authority.remote_session_generation = Some(SessionGeneration::new(1));
        let session_id = SessionId::new("activation-session").unwrap();
        let capabilities = mgo_core::phase1::target::TargetCapabilitySnapshot {
            authority_scope: authority.clone(),
            session_id: session_id.clone(),
            revision: 1,
            allowed_actions: BTreeSet::from(["observe".to_owned(), "act".to_owned()]),
            evidence_hash: Sha256::from_bytes([6; 32]),
        };
        let policy = mgo_core::phase1::target::TargetPolicySnapshot {
            authority_scope: authority.clone(),
            revision: 1,
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            human_confirmation_required: true,
        };
        let request = IssueRemoteLeaseRequest {
            session: PeerSessionHandle {
                pairing_id: authority.pairing_id.clone().unwrap(),
                peer_id: authority.origin_peer_id.clone().unwrap(),
                session_id,
                remote_principal_id: authority.remote_principal_id.clone().unwrap(),
                target_id: authority.target_id.clone(),
                authority_scope: authority,
                session_generation: SessionGeneration::new(1),
                daemon_boot_id: BootId::new("activation-boot").unwrap(),
                daemon_instance_id: DaemonInstanceId::new("activation-daemon").unwrap(),
                backend_instance_id: BackendInstanceId::new("activation-backend").unwrap(),
                protocol_version: ProtocolVersion::CURRENT,
                schema_version: SchemaVersion::PROTOCOL_V1,
                claim_id: ClaimId::new("activation-claim").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                fence_epoch: FenceEpoch::new(1),
                expires_at: TimestampMs(11_000),
                capabilities,
                policy,
                remote_lease: None,
            },
            lease_id: LeaseId::new("remote-lease-1").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            requested_ttl_ms: 10_000,
            observed_at: clock.wall_at(),
        };
        let request_context = context("activation");
        let context = DesktopPeerActivationContext {
            actor_id: ActorId::new("actor-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
            backend_exclusivity: evidence(4),
            monotonic_at: clock.monotonic_at(),
            request_id: request_context.request_id,
            correlation_id: request_context.correlation_id,
        };
        let bridge = Arc::new(RecordingCanonicalBridge::new(lose_ack));
        let binding = CanonicalDesktopPeerBridgeBinding::new(bridge.clone(), runtime.clone());
        let authority_mappings = Arc::new(Mutex::new(0));
        Self {
            runtime,
            store,
            audit,
            adapter,
            clock,
            bridge,
            binding,
            request,
            context,
            authority_mappings,
        }
    }

    fn issue(&self) -> Result<RemoteLease, DesktopRuntimeError> {
        self.binding.issue_remote_lease(
            &RecordingPeerAuthority::with_counter("actor-1", self.authority_mappings.clone()),
            &AllowPeerPolicy,
            &NoopPeerAudit,
            self.request.clone(),
            self.context.clone(),
        )
    }
}

fn context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("request-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("correlation-{suffix}")).unwrap(),
    }
}

fn scope() -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-1").unwrap(),
        TargetId::new("target-1").unwrap(),
        AppId::new("app-1").unwrap(),
    )
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new(format!("evidence-{seed}"))
            .unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-test".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([seed; 32]),
        interpretation: "test-only evidence".into(),
    }
}

fn assert_error<T: std::fmt::Debug>(
    result: std::result::Result<T, super::model::DesktopRuntimeError>,
    code: ErrorCode,
) {
    let error = result.expect_err("operation must fail closed");
    assert_eq!(error.error_code(), code, "unexpected error: {error:?}");
}

#[test]
fn desktop_lifecycle_preserves_none_device_identity_and_no_double_dispatch() {
    let fixture = Fixture::new();
    assert_eq!(fixture.binding.authority_scope.device_id, None);
    fixture
        .runtime
        .observe(
            &fixture.binding,
            &fixture.observation(),
            fixture.clock.wall_at(),
            fixture.clock.monotonic_at(),
        )
        .unwrap();
    assert!(matches!(
        fixture.input("000000000001"),
        super::model::DesktopInputOutcome::Dispatched { .. }
    ));
    assert!(matches!(
        fixture.input("000000000001"),
        super::model::DesktopInputOutcome::DuplicateTerminal { .. }
    ));
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 1);
    let human = ActorIdentity {
        actor_id: ActorId::new("human-1").unwrap(),
        actor_class: mgo_core::phase1::human::ActorClass::HumanBrokerVerified,
        os_user_id: Some(mgo_core::phase1::identity::OsUserId::new("os-user-1").unwrap()),
        os_session_id: Some(mgo_core::phase1::identity::OsSessionId::new("os-session-1").unwrap()),
        harness: None,
    };
    fixture
        .runtime
        .human_takeover(DesktopHumanTakeoverCommand {
            binding: fixture.binding.clone(),
            actor: human,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("takeover"),
        })
        .unwrap();
    assert_eq!(
        fixture.runtime.status(),
        super::model::DesktopAuthorityStatus::Available
    );
    assert_error(
        fixture.runtime.observe(
            &fixture.binding,
            &fixture.observation(),
            fixture.clock.wall_at(),
            fixture.clock.monotonic_at(),
        ),
        ErrorCode::StaleSession,
    );
    fixture
        .runtime
        .release(DesktopReleaseCommand {
            binding: fixture.binding.clone(),
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("release"),
        })
        .unwrap();
    let reconnected = fixture.binding.authority_scope.clone();
    let mut next_binding = fixture.binding.clone();
    next_binding.session_id = SessionId::new("desktop-session-2").unwrap();
    next_binding.transport_generation = TransportGeneration::new(2);
    assert_eq!(next_binding.authority_scope, reconnected);
    fixture
        .runtime
        .connect(DesktopConnectRequest {
            binding: next_binding,
            claim_id: ClaimId::new("claim-2").unwrap(),
            actor_id: fixture.actor.actor_id.clone(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([4; 32]),
            backend_exclusivity: evidence(2),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("reconnect"),
        })
        .unwrap();
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(
        snapshot.session_high_water[&scope().target_lineage_id].get(),
        2
    );
    assert_eq!(
        snapshot.fence_high_water[&scope().target_lineage_id].get(),
        4
    );
    assert!(
        snapshot
            .sessions
            .values()
            .all(|session| session.claim.device_id.is_none())
    );
    assert!(fixture.audit.records.lock().unwrap().iter().all(|record| {
        record.device_id.is_none() && record.request_id.is_some() && record.correlation_id.is_some()
    }));
}

#[test]
fn stale_fence_is_rejected_without_advancing_authority() {
    let fixture = Fixture::new();
    let before = fixture.runtime.snapshot().unwrap().unwrap();
    assert_error(
        fixture.runtime.fence(DesktopFenceCommand {
            binding: fixture.binding.clone(),
            expected_fence_epoch: FenceEpoch::new(0),
            next_fence_epoch: FenceEpoch::new(2),
            trigger: FenceTrigger::EmergencyFence,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("stale-fence"),
        }),
        ErrorCode::StaleFence,
    );
    let after = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(before.revision, after.revision);
    assert_eq!(before.fence_high_water, after.fence_high_water);
}

/// The desktop `Fence` command validates the session identity before the fence
/// epoch, in the order the frozen WP1 contract uses
/// (`mgo_core::phase1::session::validate_lease` reports `StaleSession` before
/// `StaleFence`). This caller is stale in both dimensions at once: the
/// session dimension is stale because the binding names a daemon instance the
/// session was never opened for, and the fence dimension is stale because the
/// expected fence epoch is behind the recorded one. The contract order makes
/// the session dimension win.
#[test]
fn stale_session_and_stale_fence_report_the_session_dimension_first() {
    let fixture = Fixture::new();
    let binding = DesktopBackendBinding {
        daemon_instance_id: DaemonInstanceId::new("daemon-2").unwrap(),
        ..fixture.binding.clone()
    };
    assert_error(
        fixture.runtime.fence(DesktopFenceCommand {
            binding,
            expected_fence_epoch: FenceEpoch::new(0),
            next_fence_epoch: FenceEpoch::new(2),
            trigger: FenceTrigger::EmergencyFence,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("stale-session-and-stale-fence"),
        }),
        ErrorCode::StaleSession,
    );
}

/// The desktop heartbeat validates the transport/session binding before it
/// resolves the fence epoch, in the order the frozen WP1 contract uses
/// (`mgo_core::phase1::session::validate_lease` reports `StaleSession` before
/// `StaleFence`). This caller is stale in both dimensions at once: the session
/// dimension is stale because the binding names a transport generation the
/// authority store never issued for that lineage, and the fence dimension is
/// stale because the lineage has no recorded fence epoch at all. The contract
/// order makes the session dimension win.
#[test]
fn stale_session_and_absent_fence_report_the_session_dimension_first() {
    let fixture = Fixture::new();
    let binding = DesktopBackendBinding {
        authority_scope: AuthorityScope::local_desktop(
            TargetLineageId::new("lineage-never-connected").unwrap(),
            TargetId::new("target-1").unwrap(),
            AppId::new("app-1").unwrap(),
        ),
        transport_generation: TransportGeneration::new(2),
        ..fixture.binding.clone()
    };
    assert_error(
        fixture.runtime.heartbeat(DesktopHeartbeatCommand {
            binding,
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("stale-session-and-absent-fence"),
        }),
        ErrorCode::StaleSession,
    );
}

/// Regression for the minimum claim TTL asymmetry.
///
/// The config validator requires `heartbeat_interval_ms + claim_safety_margin_ms
/// < claim_ttl_ms`, but `connect` used to accept equality. With the defaults the
/// equal request is 7_000 ms: its safe-until is `issued_at + 5_000`, exactly the
/// first heartbeat instant, so `check_claim` refuses the first renewal with
/// `OwnershipUncertain` even though the caller followed the documented cadence.
#[test]
fn connect_refuses_claim_ttl_equal_to_heartbeat_interval_plus_safety_margin() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let runtime = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let binding = DesktopBackendBinding {
        authority_scope: scope(),
        session_id: SessionId::new("minimum-ttl-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    let config = DesktopAuthorityConfig::DEFAULT;
    let equal_ttl = config.heartbeat_interval_ms + config.claim_safety_margin_ms;
    assert_eq!(equal_ttl, 7_000);
    let request = DesktopConnectRequest {
        binding: binding.clone(),
        claim_id: ClaimId::new("minimum-ttl-claim").unwrap(),
        actor_id: ActorId::new("actor-1").unwrap(),
        allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
        capability_evidence_hash: Sha256::from_bytes([1; 32]),
        backend_exclusivity: evidence(1),
        requested_claim_ttl_ms: equal_ttl,
        wall_at: clock.wall_at(),
        monotonic_at: clock.monotonic_at(),
        context: context("minimum-ttl-connect"),
    };
    assert_error(runtime.connect(request), ErrorCode::InvalidRequest);
    let snapshot = runtime.snapshot().unwrap().unwrap();
    assert!(snapshot.claims.is_empty());
    assert!(snapshot.sessions.is_empty());
    assert_eq!(snapshot.revision, 0);
}

/// The paired positive case: one millisecond above the invalid boundary must
/// remain connectable, and a heartbeat at the configured interval must succeed.
/// Before the change the equal TTL was accepted but its heartbeat failed, so
/// this case also fails under the old behaviour when run with the equal case.
#[test]
fn one_ms_above_minimum_claim_ttl_allows_a_heartbeat_at_the_configured_interval() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let runtime = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let binding = DesktopBackendBinding {
        authority_scope: scope(),
        session_id: SessionId::new("above-minimum-ttl-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    let config = DesktopAuthorityConfig::DEFAULT;
    let ttl = config.heartbeat_interval_ms + config.claim_safety_margin_ms + 1;
    assert_eq!(ttl, 7_001);
    let request = DesktopConnectRequest {
        binding: binding.clone(),
        claim_id: ClaimId::new("above-minimum-ttl-claim").unwrap(),
        actor_id: ActorId::new("actor-1").unwrap(),
        allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
        capability_evidence_hash: Sha256::from_bytes([1; 32]),
        backend_exclusivity: evidence(1),
        requested_claim_ttl_ms: ttl,
        wall_at: clock.wall_at(),
        monotonic_at: clock.monotonic_at(),
        context: context("above-minimum-ttl-connect"),
    };
    assert!(matches!(
        runtime.connect(request),
        Ok(DesktopAuthorityOutcome::Connected { .. })
    ));
    let DesktopAuthorityOutcome::Activated {
        claim_epoch,
        session_generation: _,
        fence_epoch: _,
    } = runtime
        .activate(DesktopActivateCommand {
            binding: binding.clone(),
            claim_id: ClaimId::new("above-minimum-ttl-claim").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("above-minimum-ttl-activate"),
        })
        .expect("a TTL one millisecond above the boundary must still activate")
    else {
        panic!("activate must return the activated outcome");
    };
    clock.advance(config.heartbeat_interval_ms).unwrap();
    let monotonic_at = clock.monotonic_at();
    assert_eq!(monotonic_at, MonotonicMillis(15_000));
    let DesktopAuthorityOutcome::Heartbeat { expires_at } = runtime
        .heartbeat(DesktopHeartbeatCommand {
            binding: binding.clone(),
            claim_id: ClaimId::new("above-minimum-ttl-claim").unwrap(),
            claim_epoch,
            wall_at: clock.wall_at(),
            monotonic_at,
            context: context("above-minimum-ttl-heartbeat"),
        })
        .expect("a heartbeat at the configured interval must succeed")
    else {
        panic!("heartbeat must return the heartbeat outcome");
    };
    assert_eq!(
        expires_at,
        MonotonicMillis(monotonic_at.0 + config.claim_ttl_ms)
    );
}

/// Boundary guard, not a regression for the defect: this passes before and
/// after the change, and fails only if the safety margin is relaxed. At
/// `expires_at - safety_margin_ms` an otherwise live claim must be refused with
/// `OwnershipUncertain`. The assertion is made at the store boundary, where
/// this error code is defined, and checked through the runtime's error mapping.
#[test]
fn claim_at_safety_margin_boundary_is_still_ownership_uncertain() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let runtime = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let binding = DesktopBackendBinding {
        authority_scope: scope(),
        session_id: SessionId::new("margin-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    let config = DesktopAuthorityConfig::DEFAULT;
    let claim_id = ClaimId::new("margin-claim").unwrap();
    let margin_ttl = config.heartbeat_interval_ms + config.claim_safety_margin_ms + 1;
    runtime
        .connect(DesktopConnectRequest {
            binding: binding.clone(),
            claim_id: claim_id.clone(),
            actor_id: ActorId::new("actor-1").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([1; 32]),
            backend_exclusivity: evidence(1),
            requested_claim_ttl_ms: margin_ttl,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("margin-connect"),
        })
        .unwrap();
    let DesktopAuthorityOutcome::Activated { claim_epoch, .. } = runtime
        .activate(DesktopActivateCommand {
            binding: binding.clone(),
            claim_id: claim_id.clone(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("margin-activate"),
        })
        .unwrap()
    else {
        panic!("activate must succeed before the margin boundary check");
    };

    // `expires_at - safety_margin_ms` is the first instant at which ownership
    // is uncertain. The claim is still unexpired at that instant.
    let boundary =
        MonotonicMillis(clock.monotonic_at().0 + margin_ttl - config.claim_safety_margin_ms);
    assert_error(
        runtime.heartbeat(DesktopHeartbeatCommand {
            binding,
            claim_id,
            claim_epoch,
            wall_at: clock.wall_at(),
            monotonic_at: boundary,
            context: context("margin-heartbeat"),
        }),
        ErrorCode::OwnershipUncertain,
    );
}

#[test]
fn heartbeat_after_nonzero_elapsed_interval_is_accepted_and_keeps_the_claim_valid() {
    let fixture = Fixture::new();
    // The claim is issued at 10_000 with a 30_000 TTL and a 2_000 safety
    // margin, so 5_000 ms later it is still comfortably inside the safe window.
    fixture.clock.advance(5_000).unwrap();
    let monotonic_at = fixture.clock.monotonic_at();
    assert_eq!(monotonic_at, MonotonicMillis(15_000));

    let DesktopAuthorityOutcome::Heartbeat { expires_at } = fixture
        .runtime
        .heartbeat(DesktopHeartbeatCommand {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            wall_at: fixture.clock.wall_at(),
            monotonic_at,
            context: context("heartbeat-after-elapsed"),
        })
        .expect("a heartbeat after a nonzero interval must succeed")
    else {
        panic!("heartbeat must return the heartbeat outcome");
    };
    assert_eq!(
        expires_at,
        MonotonicMillis(monotonic_at.0 + DesktopAuthorityConfig::DEFAULT.claim_ttl_ms)
    );

    // The renewed claim is still usable. `observe` re-checks the Granted state,
    // the expiry and the safety margin, so this fails if renewal revoked it.
    fixture
        .runtime
        .observe(
            &fixture.binding,
            &fixture.observation(),
            fixture.clock.wall_at(),
            fixture.clock.monotonic_at(),
        )
        .expect("the renewed claim must remain valid");

    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    let claim = &snapshot.claims[&fixture.binding.authority_scope.target_lineage_id];
    assert_eq!(claim.state, ClaimState::Granted);
    assert_eq!(claim.issued_at, monotonic_at);
    assert_eq!(claim.expires_at, expires_at);
}

/// The renewal must keep the claim lifetime at or below the configured
/// ceiling. Under the old arithmetic the lifetime after this heartbeat would
/// have been `claim_ttl_ms + 7_000`, and the snapshot would have been rejected
/// before this assertion could run.
#[test]
fn renewed_claim_lifetime_stays_within_the_configured_ceiling() {
    let fixture = Fixture::new();
    fixture.clock.advance(7_000).unwrap();
    fixture
        .runtime
        .heartbeat(DesktopHeartbeatCommand {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("heartbeat-lifetime"),
        })
        .expect("a heartbeat inside the safe window must succeed");

    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    let claim = &snapshot.claims[&fixture.binding.authority_scope.target_lineage_id];
    let lifetime = claim.expires_at.0 - claim.issued_at.0;
    assert_eq!(lifetime, snapshot.config.claim_ttl_ms);
    assert!(lifetime <= snapshot.config.claim_ttl_ms);
}

/// Boundary guard, not a regression for the defect: this passes before and
/// after the fix, and fails only if someone "fixes" the heartbeat by relaxing
/// the snapshot's lifetime ceiling. A snapshot whose claim lifetime genuinely
/// exceeds `config.claim_ttl_ms` must still be refused.
///
/// The wire API cannot fabricate such a snapshot -- `connect` caps the
/// requested TTL at the config ceiling and the daemon owns its clock -- so the
/// boundary is asserted where it is enforced.
#[test]
fn snapshot_with_claim_lifetime_above_the_ceiling_is_still_refused() {
    let fixture = Fixture::new();
    let mut snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    let lineage = fixture.binding.authority_scope.target_lineage_id.clone();
    let ceiling = snapshot.config.claim_ttl_ms;
    let claim = snapshot.claims.get_mut(&lineage).unwrap();
    claim.expires_at = MonotonicMillis(claim.issued_at.0 + ceiling + 1);
    assert_eq!(snapshot.validate(), Err(ContractError::InvalidScope));
}

#[test]
fn expired_lease_fails_closed_and_recovery_fences_owner() {
    let fixture = Fixture::new();
    let lease_id = LeaseId::new("lease-1").unwrap();
    fixture
        .runtime
        .lease(DesktopLeaseCommandRequest {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            fence_epoch: fixture.fence_epoch,
            operation: DesktopLeaseOperation::Issue {
                lease_id: lease_id.clone(),
                ttl_ms: 1_000,
                allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            },
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("lease"),
        })
        .unwrap();
    fixture.clock.advance(1_001).unwrap();
    assert_error(
        fixture.runtime.observe(
            &fixture.binding,
            &fixture.observation(),
            fixture.clock.wall_at(),
            fixture.clock.monotonic_at(),
        ),
        ErrorCode::StaleSession,
    );
    let DesktopAuthorityOutcome::Recovered { report } =
        fixture.runtime.recover(context("recover")).unwrap()
    else {
        panic!("recovery must report");
    };
    assert_eq!(
        report.fenced_sessions,
        vec![fixture.binding.session_id.clone()]
    );
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(snapshot.leases[&lease_id].state, LeaseState::Expired);
    assert_eq!(
        snapshot.sessions[&fixture.binding.session_id].state,
        TargetSessionState::Fenced
    );
}

#[test]
fn second_active_local_lease_is_rejected_without_replacement() {
    let fixture = Fixture::new();
    let issue = |lease_id: &str| DesktopLeaseCommandRequest {
        binding: fixture.binding.clone(),
        claim_id: ClaimId::new("claim-1").unwrap(),
        claim_epoch: fixture.claim_epoch,
        fence_epoch: fixture.fence_epoch,
        operation: DesktopLeaseOperation::Issue {
            lease_id: LeaseId::new(lease_id).unwrap(),
            ttl_ms: 1_000,
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
        },
        wall_at: fixture.clock.wall_at(),
        monotonic_at: fixture.clock.monotonic_at(),
        context: context(lease_id),
    };
    fixture.runtime.lease(issue("lease-a")).unwrap();
    let before = fixture.runtime.snapshot().unwrap().unwrap();
    assert_error(
        fixture.runtime.lease(issue("lease-b")),
        ErrorCode::InvalidLease,
    );
    let after = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(before.revision, after.revision);
    assert_eq!(
        after.sessions[&fixture.binding.session_id]
            .local_lease
            .as_ref()
            .unwrap()
            .key
            .lease_id,
        LeaseId::new("lease-a").unwrap()
    );
}

#[test]
fn expired_lease_can_be_released_without_renewing_authority() {
    let fixture = Fixture::new();
    let lease_id = LeaseId::new("expired-release-lease").unwrap();
    fixture
        .runtime
        .lease(DesktopLeaseCommandRequest {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            fence_epoch: fixture.fence_epoch,
            operation: DesktopLeaseOperation::Issue {
                lease_id: lease_id.clone(),
                ttl_ms: 1_000,
                allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            },
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("expired-release-issue"),
        })
        .unwrap();
    fixture.clock.advance(1_001).unwrap();
    let before_stale_release = fixture.runtime.snapshot().unwrap().unwrap();
    assert_error(
        fixture.runtime.lease(DesktopLeaseCommandRequest {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: ClaimEpoch::new(fixture.claim_epoch.get() + 1),
            fence_epoch: fixture.fence_epoch,
            operation: DesktopLeaseOperation::Release {
                lease_id: lease_id.clone(),
            },
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("stale-expired-release"),
        }),
        ErrorCode::StaleClaim,
    );
    assert_eq!(
        fixture.runtime.snapshot().unwrap().unwrap(),
        before_stale_release
    );
    assert!(matches!(
        fixture.runtime.lease(DesktopLeaseCommandRequest {
            binding: fixture.binding.clone(),
            claim_id: ClaimId::new("claim-1").unwrap(),
            claim_epoch: fixture.claim_epoch,
            fence_epoch: fixture.fence_epoch,
            operation: DesktopLeaseOperation::Release {
                lease_id: lease_id.clone(),
            },
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: context("expired-release"),
        }),
        Ok(DesktopAuthorityOutcome::LeaseChanged {
            state: LeaseState::Released,
            ..
        })
    ));
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(snapshot.leases[&lease_id].state, LeaseState::Released);
    assert_eq!(
        snapshot.sessions[&fixture.binding.session_id].local_lease,
        None
    );
}

#[test]
fn backend_failure_is_retained_and_recovery_does_not_redispatch() {
    let fixture = Fixture::new();
    *fixture.adapter.fail.lock().unwrap() = true;
    assert_error(
        fixture.runtime.input(DesktopReserveCommand {
            envelope: fixture.envelope("000000000002"),
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: fixture.context.clone(),
        }),
        ErrorCode::BackendError,
    );
    assert_eq!(
        fixture.runtime.status(),
        super::model::DesktopAuthorityStatus::BackendUncertain
    );
    assert!(matches!(
        fixture.input("000000000002"),
        super::model::DesktopInputOutcome::DuplicateInProgress { .. }
    ));
    let DesktopAuthorityOutcome::Recovered { report } =
        fixture.runtime.recover(context("recover-failure")).unwrap()
    else {
        panic!("recovery must report");
    };
    assert_eq!(report.unknown_operations.len(), 1);
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 1);
    assert!(matches!(
        fixture.input("000000000002"),
        super::model::DesktopInputOutcome::DuplicateTerminal { .. }
    ));
    let DesktopAuthorityOutcome::Recovered { report: repeated } = fixture
        .runtime
        .recover(context("recover-failure-again"))
        .unwrap()
    else {
        panic!("repeated recovery must report");
    };
    assert_eq!(repeated.unknown_operations, report.unknown_operations);
    assert_eq!(
        fixture.runtime.status(),
        super::model::DesktopAuthorityStatus::BackendUncertain
    );
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 1);
}

#[test]
fn duplicate_key_conflict_is_rejected_without_second_dispatch() {
    let fixture = Fixture::new();
    fixture.input("000000000003");
    let mut conflicting = fixture.envelope("000000000004");
    conflicting.idempotency_key = IdempotencyKey::new("key-000000000003").unwrap();
    assert_error(
        fixture.runtime.input(DesktopReserveCommand {
            envelope: conflicting,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: fixture.context.clone(),
        }),
        ErrorCode::IdempotencyConflict,
    );
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 1);
}

#[test]
fn audit_failure_disables_mutation_but_retains_committed_result() {
    let fixture = Fixture::new();
    // Connect, activate, reserve, and dispatch-intent audits succeed. The
    // terminal result is durably committed before its ActionResult audit fails.
    *fixture.audit.fail_on_append.lock().unwrap() = Some(5);
    assert_error(
        fixture.runtime.input(DesktopReserveCommand {
            envelope: fixture.envelope("000000000005"),
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: fixture.context.clone(),
        }),
        ErrorCode::AuditUnavailable,
    );
    assert_eq!(
        fixture.runtime.status(),
        super::model::DesktopAuthorityStatus::ControlDisabled
    );
    assert!(matches!(
        fixture.input("000000000005"),
        super::model::DesktopInputOutcome::DuplicateTerminal { .. }
    ));
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 1);
}

#[test]
fn unavailable_production_store_fails_closed() {
    let clock = Arc::new(ManualDesktopClock::new(TimestampMs(0), MonotonicMillis(0)));
    let error = DesktopAuthorityRuntime::new(
        Arc::new(UnavailableDesktopAuthorityStore),
        Arc::new(super::model::NoopDesktopAuditSink),
        clock,
    )
    .err()
    .expect("unavailable production store must reject startup");
    assert_eq!(error.error_code(), ErrorCode::LedgerUnavailable);
}

#[test]
fn restored_runtime_is_fail_closed_until_recovery_fences_prior_owner() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let runtime = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let binding = DesktopBackendBinding {
        authority_scope: scope(),
        session_id: SessionId::new("restored-session").unwrap(),
        daemon_boot_id: BootId::new("restored-boot").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("restored-daemon").unwrap(),
        backend_instance_id: BackendInstanceId::new("restored-backend").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-1").unwrap());
    let request_context = context("restored-connect");
    runtime
        .connect(DesktopConnectRequest {
            binding: binding.clone(),
            claim_id: ClaimId::new("restored-claim").unwrap(),
            actor_id: actor.actor_id.clone(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([5; 32]),
            backend_exclusivity: evidence(3),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: request_context.clone(),
        })
        .unwrap();
    let restored = DesktopAuthorityRuntime::new(store, audit, clock)
        .unwrap()
        .with_adapter(adapter.clone());
    assert_eq!(
        restored.status(),
        super::model::DesktopAuthorityStatus::OwnershipUncertain
    );
    let DesktopAuthorityOutcome::Recovered { report } =
        restored.recover(context("restored-recover")).unwrap()
    else {
        panic!("recovery must report");
    };
    assert_eq!(report.fenced_sessions, vec![binding.session_id]);
    assert_eq!(*adapter.cancellations.lock().unwrap(), 1);
    assert_eq!(
        restored.status(),
        super::model::DesktopAuthorityStatus::Available
    );
}

#[test]
fn activation_actor_mapping_mismatch_is_rejected_before_preparation() {
    let fixture = RemoteActivationFixture::new(false);
    let before = fixture.runtime.snapshot().unwrap();
    assert_error(
        fixture.binding.issue_remote_lease(
            &RecordingPeerAuthority::new("actor-2"),
            &AllowPeerPolicy,
            &NoopPeerAudit,
            fixture.request.clone(),
            fixture.context.clone(),
        ),
        ErrorCode::PermissionDenied,
    );
    assert_eq!(fixture.runtime.snapshot().unwrap(), before);
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 0);
}

#[test]
fn lost_activation_ack_is_recoverable_from_durable_receipt() {
    let fixture = RemoteActivationFixture::new(true);
    let error = fixture
        .issue()
        .expect_err("canonical lease acknowledgment is lost");
    assert_eq!(error.error_code(), ErrorCode::OutcomeUnknown);
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    // The canonical issuance reused the prevalidated mapping instead of
    // resolving a second remote principal.
    assert_eq!(*fixture.authority_mappings.lock().unwrap(), 1);
    let before_duplicate = fixture.runtime.snapshot().unwrap();
    let duplicate = fixture
        .issue()
        .expect_err("prepared evidence is not an activation acknowledgment");
    assert_eq!(duplicate.error_code(), ErrorCode::OutcomeUnknown);
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    assert_eq!(fixture.runtime.snapshot().unwrap(), before_duplicate);

    // The expected remote lease is durable before canonical I/O, but the
    // prepared session is open and therefore not usable authority.
    let prepared = fixture.runtime.snapshot().unwrap().unwrap();
    let lease_id = LeaseId::new("remote-lease-1").unwrap();
    let stored = &prepared.activation_receipts[&lease_id];
    assert_eq!(stored.state, super::model::DesktopActivationState::Prepared);
    assert_eq!(stored.session.state, TargetSessionState::Open);
    assert_eq!(
        prepared.sessions[&stored.session.session_id].state,
        TargetSessionState::Open
    );

    // Proof may arrive after wall/monotonic lease expiry. It resolves the lost
    // acknowledgment but cannot revive the fenced session or dispatch input.
    fixture.clock.advance(10_001).unwrap();
    let restored = Arc::new(
        DesktopAuthorityRuntime::new(
            fixture.store.clone(),
            fixture.audit.clone(),
            fixture.clock.clone(),
        )
        .unwrap()
        .with_adapter(fixture.adapter.clone()),
    );
    assert_eq!(
        restored.status(),
        super::model::DesktopAuthorityStatus::BackendUncertain
    );
    let recovery = RecordingActivationRecovery::new(fixture.bridge.clone());
    let DesktopAuthorityOutcome::Recovered { report } = restored
        .recover_with_activation_recovery(context("activation-recover"), Some(&recovery))
        .unwrap()
    else {
        panic!("recovery must report");
    };
    assert_eq!(
        report.unresolved_activation_receipts,
        vec![lease_id.clone()]
    );
    assert_eq!(*recovery.calls.lock().unwrap(), 1);
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 0);
    assert_eq!(
        restored.status(),
        super::model::DesktopAuthorityStatus::Available
    );
    let recovered = restored.snapshot().unwrap().unwrap();
    assert_eq!(
        recovered.sessions[&stored.session.session_id].state,
        TargetSessionState::Fenced
    );
    assert_eq!(
        recovered.activation_receipts[&lease_id].state,
        super::model::DesktopActivationState::Confirmed
    );
    assert_eq!(
        recovered.activation_receipts[&lease_id].session.state,
        TargetSessionState::Ready
    );
}

#[test]
fn new_remote_activation_requires_fresh_generations() {
    let fixture = RemoteActivationFixture::new(false);
    fixture
        .issue()
        .expect("the first canonical acknowledgment succeeds");
    let before = fixture.runtime.snapshot().unwrap().unwrap();
    let session_id = SessionId::new("stale-activation-session").unwrap();
    let cases = [
        (1, 1, 1, 1, ErrorCode::StaleSession),
        (2, 2, 2, 1, ErrorCode::StaleSession),
        (2, 2, 1, 2, ErrorCode::StaleFence),
        (2, 1, 2, 2, ErrorCode::StaleClaim),
    ];
    for (session, claim, fence, transport, expected) in cases {
        let mut request = fixture.request.clone();
        request.session.session_id = session_id.clone();
        request.session.capabilities.session_id = session_id.clone();
        request.session.session_generation = SessionGeneration::new(session);
        request.session.authority_scope.remote_session_generation =
            Some(SessionGeneration::new(session));
        request.session.capabilities.authority_scope = request.session.authority_scope.clone();
        request.session.policy.authority_scope = request.session.authority_scope.clone();
        request.session.claim_epoch = ClaimEpoch::new(claim);
        request.session.fence_epoch = FenceEpoch::new(fence);
        request.lease_id = LeaseId::new("stale-remote-lease").unwrap();
        let mut activation_context = fixture.context.clone();
        activation_context.transport_generation = TransportGeneration::new(transport);
        assert_error(
            fixture.binding.issue_remote_lease(
                &RecordingPeerAuthority::new("actor-1"),
                &AllowPeerPolicy,
                &NoopPeerAudit,
                request,
                activation_context,
            ),
            expected,
        );
        let after = fixture.runtime.snapshot().unwrap().unwrap();
        assert_eq!(before.revision, after.revision);
        assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    }
}

#[test]
fn confirmed_remote_lease_duplicate_does_not_reissue() {
    let fixture = RemoteActivationFixture::new(false);
    let issued = fixture.issue().unwrap();
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    assert_eq!(*fixture.authority_mappings.lock().unwrap(), 1);
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    let receipt = &snapshot.activation_receipts[&issued.lease_id];
    assert_eq!(
        receipt.state,
        super::model::DesktopActivationState::Confirmed
    );
    assert_eq!(
        snapshot.sessions[&issued.target_session_id].state,
        TargetSessionState::Ready
    );
    // The confirmed direction-D activation is audited with the canonical
    // remote actor instead of an unattributed system actor.
    let issued_audit = fixture
        .audit
        .records
        .lock()
        .unwrap()
        .iter()
        .find(|record| matches!(&record.event, AuditEvent::RemoteLeaseIssued { .. }))
        .expect("a confirmed activation is audited")
        .clone();
    assert_eq!(
        issued_audit.actor.actor_id,
        Some(ActorId::new("actor-1").unwrap())
    );
    assert_eq!(
        issued_audit.actor.actor_class,
        ActorClass::AiOrUntrustedSameUser
    );
    assert_eq!(issued_audit.device_id, None);
    assert_eq!(fixture.issue().unwrap(), issued);
    assert_eq!(*fixture.bridge.issue_attempts.lock().unwrap(), 1);
    // The duplicate performs only the canonical preflight mapping; it never
    // reaches canonical issuance again.
    assert_eq!(*fixture.authority_mappings.lock().unwrap(), 2);
    assert_eq!(*fixture.adapter.calls.lock().unwrap(), 0);
}

#[test]
fn durable_claim_and_audit_remain_target_attributed() {
    let fixture = Fixture::new();
    let snapshot: DesktopAuthoritySnapshot = fixture.runtime.snapshot().unwrap().unwrap();
    let durable = &snapshot.claims[&scope().target_lineage_id];
    assert_eq!(durable.state, ClaimState::Granted);
    assert_eq!(durable.claim.device_id, None);
    assert_eq!(snapshot.idempotency.len(), 0);
    assert_eq!(fixture.audit.records.lock().unwrap().len(), 2);
}

/// A runtime over a shared store refuses a lineage whose live claim it did
/// not itself grant, and admits an unrelated lineage that carries no claim.
///
/// This is the per-lineage admission rule. The shared store holds one claim
/// per target lineage, and a second runtime over the same store must be able
/// to work on a lineage the first runtime does not own, while still being
/// refused on the lineage the first runtime does own.
#[test]
fn a_runtime_refuses_a_foreign_live_claim_but_admits_an_unclaimed_lineage() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let owner = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let other = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());

    let owned_scope = scope();
    let owned_binding = DesktopBackendBinding {
        authority_scope: owned_scope.clone(),
        session_id: SessionId::new("owner-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    owner
        .connect(DesktopConnectRequest {
            binding: owned_binding.clone(),
            claim_id: ClaimId::new("owner-claim").unwrap(),
            actor_id: ActorId::new("actor-1").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([1; 32]),
            backend_exclusivity: evidence(1),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("owner-connect"),
        })
        .unwrap();

    // The second runtime is refused on the lineage the first runtime owns.
    assert_error(
        other.connect(DesktopConnectRequest {
            binding: DesktopBackendBinding {
                session_id: SessionId::new("other-session").unwrap(),
                backend_instance_id: BackendInstanceId::new("backend-2").unwrap(),
                transport_generation: TransportGeneration::new(2),
                ..owned_binding.clone()
            },
            claim_id: ClaimId::new("other-claim").unwrap(),
            actor_id: ActorId::new("actor-2").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([2; 32]),
            backend_exclusivity: evidence(2),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("other-connect"),
        }),
        ErrorCode::OwnershipUncertain,
    );

    // An unrelated lineage carries no claim, so the second runtime owns it.
    let free_scope = AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-2").unwrap(),
        TargetId::new("target-2").unwrap(),
        AppId::new("app-2").unwrap(),
    );
    let free_binding = DesktopBackendBinding {
        authority_scope: free_scope,
        session_id: SessionId::new("free-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-2").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    assert!(matches!(
        other.connect(DesktopConnectRequest {
            binding: free_binding,
            claim_id: ClaimId::new("free-claim").unwrap(),
            actor_id: ActorId::new("actor-2").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([3; 32]),
            backend_exclusivity: evidence(3),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("free-connect"),
        }),
        Ok(DesktopAuthorityOutcome::Connected { .. })
    ));

    // The first runtime still owns its own lineage. The refusal above did not
    // take the lineage away from it, so it can still activate the claim it
    // reserved.
    assert!(matches!(
        owner.activate(DesktopActivateCommand {
            binding: owned_binding,
            claim_id: ClaimId::new("owner-claim").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("owner-activate"),
        }),
        Ok(DesktopAuthorityOutcome::Activated { .. })
    ));
}

/// Two runtimes over one store sequence their transitions without a spurious
/// `LedgerUnavailable`.
///
/// The compare-and-apply boundary stays in place: the runtime refreshes the
/// store revision immediately before every attempt, so a writer that commits
/// between the refresh and the apply is still detected and still reported.
#[test]
fn two_runtimes_over_one_store_sequence_without_a_spurious_ledger_failure() {
    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(RecordingAudit::default());
    let adapter = Arc::new(RecordingAdapter::default());
    let first = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());
    let second = DesktopAuthorityRuntime::new(store.clone(), audit.clone(), clock.clone())
        .unwrap()
        .with_adapter(adapter.clone());

    let first_binding = DesktopBackendBinding {
        authority_scope: scope(),
        session_id: SessionId::new("first-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    first
        .connect(DesktopConnectRequest {
            binding: first_binding.clone(),
            claim_id: ClaimId::new("first-claim").unwrap(),
            actor_id: ActorId::new("actor-1").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([1; 32]),
            backend_exclusivity: evidence(1),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("first-connect"),
        })
        .unwrap();

    // The second runtime was constructed before the first runtime committed, so
    // its cached revision is stale by construction. It must still apply.
    let second_scope = AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-2").unwrap(),
        TargetId::new("target-2").unwrap(),
        AppId::new("app-2").unwrap(),
    );
    let second_binding = DesktopBackendBinding {
        authority_scope: second_scope,
        session_id: SessionId::new("second-session").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-2").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    assert!(matches!(
        second.connect(DesktopConnectRequest {
            binding: second_binding,
            claim_id: ClaimId::new("second-claim").unwrap(),
            actor_id: ActorId::new("actor-2").unwrap(),
            allowed_actions: BTreeSet::from([TargetAction::Observe, TargetAction::Act]),
            capability_evidence_hash: Sha256::from_bytes([2; 32]),
            backend_exclusivity: evidence(2),
            requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("second-connect"),
        }),
        Ok(DesktopAuthorityOutcome::Connected { .. })
    ));

    // And the first runtime can still apply after the second one did.
    assert!(matches!(
        first.activate(DesktopActivateCommand {
            binding: first_binding,
            claim_id: ClaimId::new("first-claim").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            wall_at: clock.wall_at(),
            monotonic_at: clock.monotonic_at(),
            context: context("first-activate"),
        }),
        Ok(DesktopAuthorityOutcome::Activated { .. })
    ));
}
