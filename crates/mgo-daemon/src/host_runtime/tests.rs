use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use mgo_core::{
    peer_ports::*,
    phase1::{
        action::{
            ActionEnvelope, ActionPayload, Deadline, DispatchAcceptance, DispatchReceipt,
            SensitiveText,
        },
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState, FenceTrigger},
        capability::{EvidenceKind, EvidenceReference, Sha256},
        claim::{ClaimLease, ClaimScope},
        delivery::{DeliveryDisposition, EffectConfirmation},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::{ErrorCode, OwnerClass},
        human::{
            ActorClass, ActorIdentity, CredentialExpectation, CredentialProof, HumanActionKind,
            HumanActionRequest, HumanActionScope, HumanCredentialError, HumanGrantState,
            HumanTakeoverCredential, HumanTakeoverRequest, HumanTakeoverVerifier,
            VerifiedHumanIdentity,
        },
        idempotency::{
            ClaimScopedIdempotencyAuthority, IdempotencyLookupOutcome, IdempotencyReconcileOutcome,
            IdempotencyReservationRequest, IdempotencyReserveOutcome, OriginalOperationScope,
        },
        identity::{
            ActorId, AppId, BackendInstanceId, BootId, CapabilityRevision, ClaimEpoch, ClaimId,
            CorrelationId, CredentialId, DaemonInstanceId, DeviceId, EvidenceId, FenceEpoch,
            IdempotencyKey, LeaseId, MonotonicMillis, Nonce, OperationId, OsSessionId, OsUserId,
            PairingId, PeerId, RemotePrincipalId, RequestId, SessionGeneration, SessionId,
            TargetId, TargetLineageId, TimestampMs, TransferId, TransportGeneration,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        session::DeviceSession,
        target::{
            RemoteLease, TargetAction, TargetCapabilitySnapshot, TargetOperationResult,
            TargetPolicySnapshot,
        },
        transfer::{ActivationStatus, ActivationStatusReply, TransferRecoveryAction},
        version::{ProtocolVersion, SchemaVersion},
    },
};

use super::{
    audit::{AuditContext, AuditCursor, AuditService, AuditSink, CountingAuditHook, FenceJournal},
    claim::{
        AuthorityHealth, ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig,
        ClaimLedgerSnapshot, ClaimLedgerStorage, ClaimRequest, HostClaimAuthority,
    },
    peer_integration::PeerIntegration,
    runtime::{
        AdapterDispatch, HumanActionSubmission, InputAdapter, PeerRuntimeAuthority, RuntimeConfig,
        SessionRuntime,
    },
    security::{
        EndpointPermissionHook, PeerAuthenticationEvidence, PeerCredentialAuthenticator,
        RemotePrincipalAuthenticator,
    },
};

#[derive(Default)]
struct MemoryStorage {
    snapshot: Mutex<Option<ClaimLedgerSnapshot>>,
    fail_persist: AtomicBool,
    persist_calls: AtomicUsize,
    fail_persist_at: AtomicUsize,
}

impl MemoryStorage {
    fn new() -> Self {
        Self {
            snapshot: Mutex::new(Some(ClaimLedgerSnapshot::empty(
                mgo_core::phase1::idempotency::IdempotencyRetention::DEFAULT,
            ))),
            fail_persist: AtomicBool::new(false),
            persist_calls: AtomicUsize::new(0),
            fail_persist_at: AtomicUsize::new(0),
        }
    }
}

impl ClaimLedgerStorage for MemoryStorage {
    fn load(
        &self,
    ) -> Result<ClaimLedgerSnapshot, mgo_core::phase1::idempotency::IdempotencyAuthorityError> {
        self.snapshot
            .lock()
            .unwrap()
            .clone()
            .ok_or(mgo_core::phase1::idempotency::IdempotencyAuthorityError::Unavailable)
    }

    fn persist(
        &self,
        snapshot: &ClaimLedgerSnapshot,
    ) -> Result<(), mgo_core::phase1::idempotency::IdempotencyAuthorityError> {
        let call = self.persist_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_at = self.fail_persist_at.load(Ordering::SeqCst);
        if self.fail_persist.load(Ordering::SeqCst) || (fail_at != 0 && call == fail_at) {
            return Err(mgo_core::phase1::idempotency::IdempotencyAuthorityError::Unavailable);
        }
        *self.snapshot.lock().unwrap() = Some(snapshot.clone());
        Ok(())
    }
}

struct MemoryAudit {
    records: Mutex<Vec<AuditRecord>>,
    state: Mutex<AuditSinkState>,
    fail_next: AtomicBool,
    append_calls: AtomicUsize,
    fail_at: AtomicUsize,
}

impl MemoryAudit {
    fn available() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            state: Mutex::new(AuditSinkState::Available),
            fail_next: AtomicBool::new(false),
            append_calls: AtomicUsize::new(0),
            fail_at: AtomicUsize::new(0),
        }
    }
}

impl AuditSink for MemoryAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        let call = self.append_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if *self.state.lock().unwrap() != AuditSinkState::Available
            || self.fail_next.swap(false, Ordering::SeqCst)
            || self.fail_at.load(Ordering::SeqCst) == call
        {
            return Err(ErrorCode::AuditUnavailable);
        }
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        *self.state.lock().unwrap()
    }
}

impl super::audit::AuditSnapshot for MemoryAudit {
    fn snapshot(&self) -> Vec<AuditRecord> {
        self.records.lock().unwrap().clone()
    }
}

struct MemoryJournal {
    records: Mutex<Vec<FenceJournalRecord>>,
    state: Mutex<FenceJournalState>,
}

impl MemoryJournal {
    fn available() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            state: Mutex::new(FenceJournalState::Available),
        }
    }
}

impl FenceJournal for MemoryJournal {
    fn append(&self, record: FenceJournalRecord) -> Result<(), ErrorCode> {
        if !matches!(
            *self.state.lock().unwrap(),
            FenceJournalState::Available | FenceJournalState::NearCapacity
        ) {
            return Err(ErrorCode::FenceJournalUnavailable);
        }
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> FenceJournalState {
        *self.state.lock().unwrap()
    }
}

impl super::audit::FenceJournalSnapshot for MemoryJournal {
    fn snapshot(&self) -> Vec<FenceJournalRecord> {
        self.records.lock().unwrap().clone()
    }
}

#[derive(Default)]
struct AllowClaimAuth;

impl ClaimAuthenticator for AllowClaimAuth {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

#[derive(Default)]
struct MockAdapter {
    dispatches: AtomicUsize,
    fail_dispatch: AtomicBool,
    invalid_dispatch: AtomicBool,
    human_dispatches: AtomicUsize,
    fail_human_dispatch: AtomicBool,
    invalid_human_dispatch: AtomicBool,
    fail_cleanup: AtomicBool,
    events: Option<Arc<Mutex<Vec<String>>>>,
}

impl MockAdapter {
    fn event(&self, event: &str) {
        if let Some(events) = &self.events {
            events.lock().unwrap().push(event.to_string());
        }
    }
}

impl InputAdapter for MockAdapter {
    fn dispatch(
        &self,
        envelope: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.event("dispatch");
        self.dispatches.fetch_add(1, Ordering::SeqCst);
        if self.fail_dispatch.load(Ordering::SeqCst) {
            return Err(ErrorCode::BackendError);
        }
        let mut result = OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id: envelope.operation_id.clone(),
            device_id: envelope.device_id.clone(),
            session_id: envelope.session_id.clone(),
            claim_id: envelope.claim_id.clone(),
            claim_epoch: envelope.claim_epoch,
            fence_epoch: envelope.fence_epoch,
            actor_id: envelope.actor.actor_id.clone(),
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
        };
        if self.invalid_dispatch.load(Ordering::SeqCst) {
            result.operation_id = OperationId::new("00000000-0000-4000-8000-0000000000fe").unwrap();
        }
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
        self.event("human-dispatch");
        self.human_dispatches.fetch_add(1, Ordering::SeqCst);
        if self.fail_human_dispatch.load(Ordering::SeqCst) {
            return Err(ErrorCode::BackendError);
        }
        let mut result = OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id: submission.operation_id.clone(),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
            actor_id: submission.request.actor.actor_id.clone(),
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
        };
        if self.invalid_human_dispatch.load(Ordering::SeqCst) {
            result.operation_id = OperationId::new("00000000-0000-4000-8000-0000000000ff").unwrap();
        }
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
        self.event("cleanup");
        if self.fail_cleanup.load(Ordering::SeqCst) {
            Err(ErrorCode::OwnershipUncertain)
        } else {
            Ok(())
        }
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

#[derive(Default)]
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

#[derive(Default)]
struct MockCredentials;

impl PeerCredentialAuthenticator for MockCredentials {
    fn authenticate(
        &self,
        pairing_id: &PairingId,
        peer_id: &PeerId,
        proof: &[u8],
        presented_at: TimestampMs,
    ) -> Result<PeerAuthenticationEvidence, ErrorCode> {
        if proof != b"valid-proof" {
            return Err(ErrorCode::PermissionDenied);
        }
        Ok(PeerAuthenticationEvidence {
            pairing_id: pairing_id.clone(),
            peer_id: peer_id.clone(),
            authenticated_at: presented_at,
            expires_at: TimestampMs(presented_at.0 + 30_000),
        })
    }
}

#[derive(Default)]
struct MockEndpointPolicy {
    deny: AtomicBool,
}

impl EndpointPermissionHook for MockEndpointPolicy {
    fn authorize(
        &self,
        _actor: &ActorIdentity,
        _operation: PeerBridgeOperation,
        _pairing_id: &PairingId,
        _peer_id: &PeerId,
    ) -> Result<(), ErrorCode> {
        if self.deny.load(Ordering::SeqCst) {
            Err(ErrorCode::PermissionDenied)
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct MockPeerPort {
    events: Option<Arc<Mutex<Vec<String>>>>,
    calls: Mutex<Vec<PeerBridgeOperation>>,
    skip_open_attestation: AtomicBool,
    activation_status_reply: Mutex<Option<ActivationStatusReply>>,
}

impl MockPeerPort {
    fn record(
        &self,
        operation: PeerBridgeOperation,
        event: &str,
        audit: &dyn PeerAuditHook,
        at: TimestampMs,
    ) {
        self.calls.lock().unwrap().push(operation);
        if let Some(events) = &self.events {
            events.lock().unwrap().push(event.to_string());
        }
        audit.record(operation, &PeerAuditContext::default(), at);
    }
}

impl PeerBridgePort for MockPeerPort {
    fn pair(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: PairRequest,
    ) -> Result<PairingId, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::Pair,
            "peer-pair",
            audit,
            request.requested_at,
        );
        Ok(request.pairing_id)
    }

    fn authenticate(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::Authenticate,
            "peer-authenticate",
            audit,
            request.presented_at,
        );
        Ok(AuthenticateReply {
            peer_id: request.peer_id,
            authenticated_at: request.presented_at,
            expires_at: TimestampMs(request.presented_at.0 + 30_000),
        })
    }

    fn negotiate(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: NegotiateRequest,
    ) -> Result<NegotiateReply, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::Negotiate,
            "peer-negotiate",
            audit,
            TimestampMs(1),
        );
        let version = request
            .supported_versions
            .first()
            .copied()
            .ok_or(PeerBridgeError::VersionMismatch)?;
        Ok(NegotiateReply {
            pairing_id: request.pairing_id,
            peer_id: request.peer_id,
            negotiated_version: version,
        })
    }

    fn open_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: OpenSessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        // Model WP4b: attest a prospective handle before the remote session
        // exists, then return the actual handle with the port-owned fence.
        let mut pending = peer_session_handle(request.clone());
        pending.session_id = SessionId::new("pending-open").unwrap();
        pending.daemon_boot_id = BootId::new("boot-pending").unwrap();
        pending.daemon_instance_id = DaemonInstanceId::new("daemon-pending").unwrap();
        pending.backend_instance_id = BackendInstanceId::new("backend-pending").unwrap();
        pending.claim_id = ClaimId::new("claim-pending").unwrap();
        pending.capabilities.session_id = pending.session_id.clone();
        if !self.skip_open_attestation.load(Ordering::SeqCst) {
            let mapping = authority.map_remote_principal(&RemotePrincipalRequest {
                session: pending,
                asserted_actor_id: ActorId::new("caller-asserted-actor").unwrap(),
            })?;
            policy.authorize(&mapping.actor, PeerBridgeOperation::OpenSession)?;
        }
        self.record(
            PeerBridgeOperation::OpenSession,
            "peer-open",
            audit,
            TimestampMs(1),
        );
        let mut session = peer_session_handle(request);
        session.session_id = SessionId::new("peer-session-1").unwrap();
        session.fence_epoch = FenceEpoch::new(1);
        session.capabilities.session_id = session.session_id.clone();
        Ok(session)
    }

    fn renew_session(
        &self,
        _authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: SessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("mock-peer").unwrap());
        policy.authorize(&actor, PeerBridgeOperation::RenewSession)?;
        self.record(
            PeerBridgeOperation::RenewSession,
            "peer-renew",
            audit,
            TimestampMs(2),
        );
        // WP4b preserves remote session identity/generation while the port may
        // advance its own fence independently of the host-input fence.
        let mut renewed = request.session;
        renewed.fence_epoch = FenceEpoch::new(2);
        Ok(renewed)
    }

    fn fence_session(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRequest,
    ) -> Result<(), PeerBridgeError> {
        self.record(
            PeerBridgeOperation::FenceSession,
            "peer-fence",
            audit,
            request.observed_at,
        );
        Ok(())
    }

    fn revoke_pairing(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokePairingRequest,
    ) -> Result<(), PeerBridgeError> {
        self.record(
            PeerBridgeOperation::RevokePairing,
            "peer-revoke",
            audit,
            request.observed_at,
        );
        Ok(())
    }

    fn close_session(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        _request: SessionRequest,
    ) -> Result<(), PeerBridgeError> {
        self.record(
            PeerBridgeOperation::CloseSession,
            "peer-close",
            audit,
            TimestampMs(3),
        );
        Ok(())
    }

    fn map_remote_principal(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        let mapping = authority.map_remote_principal(&request)?;
        policy.authorize(&mapping.actor, PeerBridgeOperation::MapRemotePrincipal)?;
        self.record(
            PeerBridgeOperation::MapRemotePrincipal,
            "peer-map",
            audit,
            mapping.mapped_at,
        );
        Ok(mapping)
    }

    fn authorize_remote_request(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        let principal = authority.map_remote_principal(&RemotePrincipalRequest {
            session: request.session.clone(),
            asserted_actor_id: request.actor_id.clone(),
        })?;
        policy.authorize(
            &principal.actor,
            PeerBridgeOperation::AuthorizeRemoteRequest,
        )?;
        self.record(
            PeerBridgeOperation::AuthorizeRemoteRequest,
            "peer-authorize",
            audit,
            request.requested_at,
        );
        authority.authorize_remote_request(&request, &principal.actor)
    }

    fn reconcile_remote_state(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::ReconcileRemoteState,
            "peer-reconcile",
            audit,
            request.observed_at,
        );
        authority.reconcile_remote_state(&request)
    }

    fn issue_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("mock-peer").unwrap());
        policy.authorize(&actor, PeerBridgeOperation::IssueRemoteLease)?;
        self.record(
            PeerBridgeOperation::IssueRemoteLease,
            "peer-issue-lease",
            audit,
            request.observed_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }

    fn renew_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RenewRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("mock-peer").unwrap());
        policy.authorize(&actor, PeerBridgeOperation::RenewRemoteLease)?;
        self.record(
            PeerBridgeOperation::RenewRemoteLease,
            "peer-renew-lease",
            audit,
            request.observed_at,
        );
        let mut lease = request.lease;
        lease.expires_at = TimestampMs(request.observed_at.0 + request.requested_ttl_ms);
        Ok(lease)
    }

    fn fence_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.record(
            PeerBridgeOperation::FenceRemoteLease,
            "peer-fence-lease",
            audit,
            request.observed_at,
        );
        Ok(())
    }

    fn revoke_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.record(
            PeerBridgeOperation::RevokeRemoteLease,
            "peer-revoke-lease",
            audit,
            request.observed_at,
        );
        Ok(())
    }

    fn transfer_manifest(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: TransferRequest,
    ) -> Result<mgo_core::phase1::transfer::StagedTransfer, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::TransferManifest,
            "peer-transfer-manifest",
            audit,
            request.authentication.authenticated_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }

    fn authorize_activation(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::AuthorizeActivation,
            "peer-authorize-activation",
            audit,
            request.observed_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }

    fn commit_activation(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: CommitActivationRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::CommitActivation,
            "peer-commit-activation",
            audit,
            request.observed_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }

    fn get_activation_status(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationStatusRequest,
    ) -> Result<mgo_core::phase1::transfer::ActivationStatusReply, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::GetActivationStatus,
            "peer-get-activation-status",
            audit,
            request.observed_at,
        );
        self.activation_status_reply
            .lock()
            .unwrap()
            .clone()
            .ok_or(PeerBridgeError::InvalidRequest)
    }

    fn mark_destination_ready(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: DestinationReadyRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::MarkDestinationReady,
            "peer-mark-destination-ready",
            audit,
            request.observed_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }

    fn abort_transfer(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AbortTransferRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.record(
            PeerBridgeOperation::AbortTransfer,
            "peer-abort-transfer",
            audit,
            request.observed_at,
        );
        Err(PeerBridgeError::InvalidRequest)
    }
}

struct Fixture {
    storage: Arc<MemoryStorage>,
    audit_sink: Arc<MemoryAudit>,
    journal: Arc<MemoryJournal>,
    audit: Arc<AuditService<MemoryAudit, MemoryJournal>>,
    authority: Arc<HostClaimAuthority<MemoryStorage>>,
    adapter: Arc<MockAdapter>,
    runtime: SessionRuntime<MemoryStorage, MemoryAudit, MemoryJournal>,
}

impl Fixture {
    fn new(events: Option<Arc<Mutex<Vec<String>>>>) -> Self {
        let storage = Arc::new(MemoryStorage::new());
        let authority = Arc::new(HostClaimAuthority::new(
            storage.clone(),
            Arc::new(AllowClaimAuth),
            ClaimAuthorityConfig::default(),
        ));
        let audit_sink = Arc::new(MemoryAudit::available());
        let journal = Arc::new(MemoryJournal::available());
        let audit = Arc::new(AuditService::new(audit_sink.clone(), journal.clone()));
        let adapter = Arc::new(MockAdapter {
            events,
            ..Default::default()
        });
        let runtime = SessionRuntime::new(
            runtime_config(),
            authority.clone(),
            audit.clone(),
            adapter.clone(),
            Arc::new(MockVerifier::default()),
            Arc::new(MockRemotePrincipals),
        )
        .unwrap();
        Self {
            storage,
            audit_sink,
            journal,
            audit,
            authority,
            adapter,
            runtime,
        }
    }

    fn open(&self) -> mgo_core::phase1::session::DeviceSession {
        self.runtime
            .open_claimed_session(
                claim_request("session-1", "os-session-1", 100),
                SessionGeneration::new(1),
                CapabilityRevision::new(1),
                TimestampMs(1_000),
            )
            .unwrap()
    }
}

fn runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        authority_scope: scope(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        protocol_version: ProtocolVersion::CURRENT,
    }
}

fn device() -> DeviceId {
    DeviceId::new("device-1").unwrap()
}
fn actor() -> ActorId {
    ActorId::new("actor-1").unwrap()
}
fn scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-1").unwrap(),
        target_id: TargetId::new("target-1").unwrap(),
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

fn peer_scope(
    pairing_id: &PairingId,
    peer_id: &PeerId,
    remote_principal_id: &RemotePrincipalId,
    generation: SessionGeneration,
) -> AuthorityScope {
    AuthorityScope {
        origin_peer_id: Some(peer_id.clone()),
        pairing_id: Some(pairing_id.clone()),
        remote_principal_id: Some(remote_principal_id.clone()),
        remote_session_generation: Some(generation),
        ..scope()
    }
}

fn open_session_request(
    pairing_id: &PairingId,
    peer_id: &PeerId,
    remote_principal_id: &RemotePrincipalId,
) -> OpenSessionRequest {
    let generation = SessionGeneration::new(1);
    OpenSessionRequest {
        pairing_id: pairing_id.clone(),
        peer_id: peer_id.clone(),
        remote_principal_id: remote_principal_id.clone(),
        target_id: scope().target_id,
        authority_scope: peer_scope(pairing_id, peer_id, remote_principal_id, generation),
        requested_generation: generation,
        requested_claim_epoch: ClaimEpoch::new(1),
        requested_fence_epoch: FenceEpoch::new(1),
    }
}

fn peer_session_handle(request: OpenSessionRequest) -> PeerSessionHandle {
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: request.authority_scope.clone(),
        session_id: SessionId::new("peer-session-fixture").unwrap(),
        revision: 1,
        allowed_actions: [TargetAction::Observe, TargetAction::Act]
            .into_iter()
            .map(TargetAction::capability_name)
            .map(str::to_string)
            .collect(),
        evidence_hash: Sha256::from_bytes([0; 32]),
    };
    PeerSessionHandle {
        pairing_id: request.pairing_id,
        peer_id: request.peer_id,
        session_id: capabilities.session_id.clone(),
        remote_principal_id: request.remote_principal_id,
        target_id: request.target_id,
        authority_scope: request.authority_scope.clone(),
        session_generation: request.requested_generation,
        daemon_boot_id: BootId::new("boot-peer").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-peer").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-peer").unwrap(),
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        claim_id: ClaimId::new("claim-peer-fixture").unwrap(),
        claim_epoch: request.requested_claim_epoch,
        fence_epoch: FenceEpoch::new(1),
        expires_at: TimestampMs(10_000),
        capabilities,
        policy: TargetPolicySnapshot {
            authority_scope: request.authority_scope,
            revision: 1,
            allowed_actions: [TargetAction::Observe, TargetAction::Act]
                .into_iter()
                .collect(),
            human_confirmation_required: false,
        },
        remote_lease: None,
    }
}

fn remote_lease() -> RemoteLease {
    let pairing_id = PairingId::new("pair-lease").unwrap();
    let peer_id = PeerId::new("peer-lease").unwrap();
    let principal_id = RemotePrincipalId::new("principal-lease").unwrap();
    let generation = SessionGeneration::new(1);
    let authority_scope = AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-lease").unwrap(),
        target_id: TargetId::new("target-lease").unwrap(),
        target_kind: TargetKind::DesktopApp,
        deployment_mode: DeploymentMode::MobileEmbedded,
        control_direction: ControlDirection::ConnectedComputer,
        device_id: None,
        app_id: Some(AppId::new("app-lease").unwrap()),
        surface_id: None,
        origin_peer_id: Some(peer_id.clone()),
        pairing_id: Some(pairing_id.clone()),
        remote_principal_id: Some(principal_id.clone()),
        remote_session_generation: Some(generation),
    };
    let session_id = SessionId::new("session-lease").unwrap();
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: authority_scope.clone(),
        session_id: session_id.clone(),
        revision: 1,
        allowed_actions: [TargetAction::Act.capability_name().to_string()]
            .into_iter()
            .collect(),
        evidence_hash: Sha256::from_bytes([0; 32]),
    };
    let policy = TargetPolicySnapshot {
        authority_scope: authority_scope.clone(),
        revision: 1,
        allowed_actions: [TargetAction::Act].into_iter().collect(),
        human_confirmation_required: false,
    };
    RemoteLease {
        lease_id: LeaseId::new("lease-1").unwrap(),
        pairing_id,
        origin_peer_id: peer_id,
        remote_principal_id: principal_id,
        authority_scope,
        target_session_id: session_id,
        target_session_generation: generation,
        claim_id: ClaimId::new("claim-lease").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        fence_epoch: FenceEpoch::new(1),
        allowed_actions: [TargetAction::Act].into_iter().collect(),
        issued_at: TimestampMs(1_000),
        expires_at: TimestampMs(5_000),
        capabilities,
        policy,
    }
}

fn evidence(at: TimestampMs) -> EvidenceReference {
    EvidenceReference {
        evidence_id: EvidenceId::new("evidence-1").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "wp3-test".to_string(),
        source_version: "1".to_string(),
        observed_at: at,
        hash: Sha256::from_bytes([0; 32]),
        interpretation: "deterministic test evidence".to_string(),
    }
}

fn claim_request(session: &str, os_session: &str, now: u64) -> ClaimRequest {
    ClaimRequest {
        device_id: device(),
        session_id: SessionId::new(session).unwrap(),
        claim_id: ClaimId::new(format!("claim-{session}")).unwrap(),
        actor_id: actor(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        os_user_id: OsUserId::new("os-user-1").unwrap(),
        os_session_id: OsSessionId::new(os_session).unwrap(),
        transport_generation: TransportGeneration::new(1),
        fence_epoch: FenceEpoch::new(1),
        now: MonotonicMillis(now),
        backend_exclusivity: evidence(TimestampMs(now)),
    }
}

fn idempotency_reservation(
    lease: &ClaimLease,
    session_id: SessionId,
    fence_epoch: FenceEpoch,
    operation_id: &str,
    idempotency_key: &str,
    hash: [u8; 32],
    requested_at: TimestampMs,
) -> IdempotencyReservationRequest {
    IdempotencyReservationRequest {
        device_id: Some(lease.scope.device_id.clone()),
        actor_id: actor(),
        original_scope: OriginalOperationScope {
            authority: scope(),
            actor_id: actor(),
            claim_scope: Some(lease.scope.clone()),
            claim_id: lease.scope.claim_id.clone(),
            session_id,
            session_generation: SessionGeneration::new(1),
            claim_epoch: lease.scope.claim_epoch,
            fence_epoch,
        },
        idempotency_key: IdempotencyKey::new(idempotency_key).unwrap(),
        canonical_hash: mgo_core::phase1::idempotency::CanonicalRequestHash::from_bytes(hash),
        operation_id: OperationId::new(operation_id).unwrap(),
        requested_at,
    }
}

fn envelope(
    session: &mgo_core::phase1::session::DeviceSession,
    op: &str,
    key: &str,
    deadline: u64,
) -> ActionEnvelope {
    ActionEnvelope {
        operation_id: OperationId::new(op).unwrap(),
        device_id: session.device_id.clone(),
        authority_scope: scope(),
        target_id: TargetId::new("target-1").unwrap(),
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
        request_id: RequestId::new("request-1").unwrap(),
        correlation_id: CorrelationId::new("correlation-1").unwrap(),
        cancellation_token: None,
    }
}

fn human_credential(
    session: &mgo_core::phase1::session::DeviceSession,
    lease: &ClaimLease,
) -> HumanTakeoverCredential {
    HumanTakeoverCredential {
        credential_id: CredentialId::new("credential-1").unwrap(),
        issuer: "mock-broker".to_string(),
        subject_actor_id: ActorId::new("human-1").unwrap(),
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
            attestation: SensitiveText::new("secret-proof"),
        },
    }
}

fn human_submission(
    fixture: &Fixture,
    session: &mgo_core::phase1::session::DeviceSession,
    operation_id: &str,
    idempotency_key: &str,
) -> HumanActionSubmission {
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(session, &lease);
    let accepted = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(200),
    );
    let grant = match accepted {
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { transition } => transition.grant,
        _ => panic!("human takeover must succeed in fixture"),
    };
    let current = fixture.runtime.session().unwrap();
    HumanActionSubmission {
        operation_id: OperationId::new(operation_id).unwrap(),
        idempotency_key: IdempotencyKey::new(idempotency_key).unwrap(),
        request: HumanActionRequest {
            grant_id: grant.grant_id,
            actor: ActorIdentity {
                actor_id: grant.actor_id,
                actor_class: ActorClass::HumanBrokerVerified,
                os_user_id: Some(grant.os_user_id),
                os_session_id: Some(grant.os_session_id),
                harness: None,
            },
            action: ActionPayload::Tap { x: 5, y: 6 },
            expected_fence_epoch: current.fence_epoch,
        },
    }
}

#[test]
fn claim_is_exclusive_and_epoch_survives_recovery() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let first = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    let competing = authority
        .request_claim(claim_request("session-2", "login-2", 20))
        .unwrap_err();
    assert_eq!(competing.code, ErrorCode::DeviceClaimed);
    assert_eq!(competing.owner_class, Some(OwnerClass::SameUser));
    authority.begin_recovery();
    for (device_id, _, _) in authority.recovery_claims() {
        authority.confirm_cleanup(&device_id).unwrap();
    }
    authority.complete_recovery(TimestampMs(3_000)).unwrap();
    let second = authority
        .request_claim(claim_request("session-2", "login-2", 30))
        .unwrap();
    assert_eq!(first.scope.claim_epoch, ClaimEpoch::new(1));
    assert_eq!(second.scope.claim_epoch, ClaimEpoch::new(2));
}

#[test]
fn zero_initial_fence_epoch_is_rejected_before_claim_mutation() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let mut invalid = claim_request("session-zero-fence", "login-1", 10);
    invalid.fence_epoch = FenceEpoch::new(0);
    assert_eq!(
        authority.request_claim(invalid).unwrap_err().code,
        ErrorCode::InvalidRequest
    );
    assert!(authority.claim_for(&device()).is_none());
    assert_eq!(storage.persist_calls.load(Ordering::SeqCst), 0);
    assert_eq!(storage.load().unwrap().revision, 0);
}

#[test]
fn cleaned_revoked_claim_allows_explicit_cross_session_replacement() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let first = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    assert_eq!(
        authority
            .request_claim(claim_request("session-2", "login-2", 20))
            .unwrap_err()
            .code,
        ErrorCode::DeviceClaimed
    );
    authority.revoke(&first.scope.device_id).unwrap();
    authority.confirm_cleanup(&first.scope.device_id).unwrap();
    let second = authority
        .request_claim(claim_request("session-2", "login-2", 30))
        .unwrap();
    assert_eq!(second.scope.claim_epoch, ClaimEpoch::new(2));
}

#[test]
fn idempotency_retry_and_reconciliation_survive_claim_generation_change() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let first = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    let first_session = SessionId::new("session-1").unwrap();
    let first_handle = authority
        .authenticated_handle(&first.scope.device_id, &first_session, MonotonicMillis(11))
        .unwrap();
    let operation_id = OperationId::new("00000000-0000-4000-8000-000000000030").unwrap();
    let reservation = idempotency_reservation(
        &first,
        first_session.clone(),
        FenceEpoch::new(1),
        "00000000-0000-4000-8000-000000000030",
        "generation-idem",
        [7; 32],
        TimestampMs(100),
    );
    let key_scope = reservation.key_scope().unwrap();
    assert!(matches!(
        authority
            .reserve(&first_handle, &reservation, TimestampMs(100))
            .unwrap(),
        IdempotencyReserveOutcome::Reserved { .. }
    ));

    authority.revoke(&first.scope.device_id).unwrap();
    authority.confirm_cleanup(&first.scope.device_id).unwrap();
    let second = authority
        .request_claim(claim_request("session-2", "login-2", 20))
        .unwrap();
    let second_session = SessionId::new("session-2").unwrap();
    let second_handle = authority
        .authenticated_handle(
            &second.scope.device_id,
            &second_session,
            MonotonicMillis(21),
        )
        .unwrap();
    let retry = idempotency_reservation(
        &second,
        second_session,
        FenceEpoch::new(1),
        "00000000-0000-4000-8000-000000000031",
        "generation-idem",
        [7; 32],
        TimestampMs(200),
    );
    assert!(matches!(
        authority
            .reserve(&second_handle, &retry, TimestampMs(200))
            .unwrap(),
        IdempotencyReserveOutcome::DuplicateInProgress { record }
            if record.operation_id == operation_id
    ));

    // The successor may durably finish work admitted by its predecessor. The
    // immutable result still reports the original session/claim/fence scope.
    authority
        .record_dispatch_intent(&second_handle, &key_scope, &operation_id)
        .unwrap();
    authority
        .record_backend_receipt(
            &second_handle,
            &key_scope,
            &operation_id,
            DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: TimestampMs(250),
                accepted_at: Some(TimestampMs(250)),
                evidence: None,
            },
        )
        .unwrap();
    // Reconciliation must report its actual observation time, not an unrelated
    // later authority timestamp observed by an earlier lookup.
    assert!(matches!(
        authority
            .lookup(&second_handle, &key_scope, TimestampMs(1_000))
            .unwrap(),
        IdempotencyLookupOutcome::InProgress { .. }
    ));
    assert!(matches!(
        authority
            .reconcile(&second_handle, &key_scope, TimestampMs(300))
            .unwrap(),
        IdempotencyReconcileOutcome::MarkedUnknown { result }
            if result.operation_id == operation_id
                && result.session_id == first_session
                && result.claim_id == first.scope.claim_id
                && result.claim_epoch == first.scope.claim_epoch
                && result.fence_epoch == FenceEpoch::new(1)
                && result.was_dispatched == WasDispatched::True
                && result.finished_at == Some(TimestampMs(300))
                && result.reconciled_at == Some(TimestampMs(300))
    ));
    assert!(matches!(
        authority
            .lookup(&second_handle, &key_scope, TimestampMs(301))
            .unwrap(),
        IdempotencyLookupOutcome::Terminal { result, validity }
            if result.operation_id == operation_id
                && !validity.claim_current
                && !validity.session_current
                && validity.reconciled_at == TimestampMs(301)
    ));
    assert_eq!(
        authority
            .lookup(&second_handle, &key_scope, TimestampMs(99))
            .unwrap_err(),
        mgo_core::phase1::idempotency::IdempotencyAuthorityError::Internal
    );
    assert_eq!(
        authority
            .reconcile(&second_handle, &key_scope, TimestampMs(99))
            .unwrap_err(),
        mgo_core::phase1::idempotency::IdempotencyAuthorityError::Internal
    );
    assert_eq!(
        authority
            .reserve(&second_handle, &retry, TimestampMs(99))
            .unwrap_err(),
        mgo_core::phase1::idempotency::IdempotencyAuthorityError::Internal
    );
}

#[test]
fn idempotency_retention_uses_authority_observation_time() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let claim = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    let session = SessionId::new("session-1").unwrap();
    let handle = authority
        .authenticated_handle(&claim.scope.device_id, &session, MonotonicMillis(11))
        .unwrap();
    let first = idempotency_reservation(
        &claim,
        session.clone(),
        FenceEpoch::new(1),
        "00000000-0000-4000-8000-000000000040",
        "retention-idem",
        [8; 32],
        TimestampMs(100),
    );
    assert!(matches!(
        authority
            .reserve(&handle, &first, TimestampMs(100))
            .unwrap(),
        IdempotencyReserveOutcome::Reserved { .. }
    ));

    let retry = idempotency_reservation(
        &claim,
        session,
        FenceEpoch::new(1),
        "00000000-0000-4000-8000-000000000041",
        "retention-idem",
        [8; 32],
        TimestampMs(100),
    );
    let observed_at = TimestampMs(
        100 + mgo_core::phase1::idempotency::IdempotencyRetention::DEFAULT.maximum_retention_ms + 1,
    );
    assert!(matches!(
        authority
            .reserve(&handle, &retry, observed_at)
            .unwrap(),
        IdempotencyReserveOutcome::Reserved { record }
            if record.operation_id == retry.operation_id
    ));
    let snapshot = authority.ledger_snapshot().unwrap();
    assert_eq!(snapshot.entries.len(), 1);
    assert!(
        snapshot
            .entries
            .values()
            .all(|entry| entry.record.operation_id == retry.operation_id)
    );
}

#[test]
fn durable_handoff_blocks_claims_until_successor_accepts() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    authority.begin_recovery();
    for (device_id, _, _) in authority.recovery_claims() {
        authority.confirm_cleanup(&device_id).unwrap();
    }
    authority.complete_recovery(TimestampMs(3_000)).unwrap();
    let handoff = authority.prepare_handoff().unwrap();
    assert!(handoff.handoff_pending);
    assert!(handoff.claims.is_empty());
    assert_eq!(
        authority.status(),
        super::claim::ClaimAuthorityStatus::HandoffPending
    );

    let successor = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    assert_eq!(
        successor.status(),
        super::claim::ClaimAuthorityStatus::HandoffPending
    );
    assert_eq!(
        successor
            .request_claim(claim_request("session-2", "login-2", 20))
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
    successor.accept_handoff().unwrap();
    let lease = successor
        .request_claim(claim_request("session-2", "login-2", 30))
        .unwrap();
    assert_eq!(lease.scope.claim_epoch, ClaimEpoch::new(2));
}

#[test]
fn durable_retry_returns_terminal_and_unknown_is_reconciled_not_redispatched() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000001",
        "idem-1",
        2_000,
    );
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
            .unwrap(),
        super::runtime::AdmissionOutcome::Admitted { .. }
    ));
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
            .unwrap(),
        super::runtime::AdmissionOutcome::DuplicateInProgress { .. }
    ));
    assert_eq!(fixture.runtime.queued_actions(), 1);
    let result = fixture
        .runtime
        .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
        .unwrap()
        .unwrap();
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request, MonotonicMillis(202), TimestampMs(2_002))
            .unwrap(),
        super::runtime::AdmissionOutcome::DuplicateTerminal { .. }
    ));

    let unknown = envelope(
        &session,
        "00000000-0000-4000-8000-000000000002",
        "idem-2",
        2_000,
    );
    fixture.adapter.fail_dispatch.store(true, Ordering::SeqCst);
    fixture
        .runtime
        .submit_ai(unknown.clone(), MonotonicMillis(203), TimestampMs(2_003))
        .unwrap();
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(204), TimestampMs(2_004))
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    fixture.adapter.fail_dispatch.store(false, Ordering::SeqCst);
    assert!(
        matches!(fixture.runtime.submit_ai(unknown, MonotonicMillis(205), TimestampMs(2_005)).unwrap(), super::runtime::AdmissionOutcome::DuplicateTerminal { result } if result.state == OperationState::OutcomeUnknown)
    );
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 2);
}

#[test]
fn audit_and_ledger_fail_closed() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Unavailable;
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000003",
        "idem-3",
        2_000,
    );
    assert_eq!(
        fixture
            .runtime
            .submit_ai(request, MonotonicMillis(200), TimestampMs(2_000))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);

    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Available;
    // Restoring sink health does not clear the sticky runtime outage. Normal
    // mutation remains audit-fail-closed until explicit fence/cleanup recovery.
    let sticky = envelope(
        &session,
        "00000000-0000-4000-8000-000000000004",
        "idem-4",
        2_000,
    );
    assert_eq!(
        fixture
            .runtime
            .submit_ai(sticky, MonotonicMillis(201), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert!(matches!(
        fixture.runtime.emergency_fence(
            mgo_core::phase1::human::EmergencyFenceRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
                device_id: session.device_id.clone(),
                session_id: session.session_id.clone(),
                claim_id: session.claim_id.clone(),
                claim_epoch: session.claim_epoch,
                requested_at: TimestampMs(2_002),
            },
            MonotonicMillis(202),
        ),
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));
    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_003))
        .unwrap();
    fixture.storage.fail_persist.store(true, Ordering::SeqCst);
    let current = fixture.runtime.session().unwrap();
    let next = envelope(
        &current,
        "00000000-0000-4000-8000-000000000004",
        "idem-4",
        2_500,
    );
    assert_eq!(
        fixture
            .runtime
            .submit_ai(next, MonotonicMillis(203), TimestampMs(2_004))
            .unwrap_err()
            .code,
        ErrorCode::LedgerUnavailable
    );
    assert_eq!(
        fixture.authority.health(),
        AuthorityHealth::LedgerUnavailable
    );
}

#[test]
fn audit_failure_after_reservation_terminalizes_without_dispatch() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000008",
        "idem-8",
        2_000,
    );
    fixture.audit_sink.fail_next.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 0);

    let handle = fixture
        .authority
        .authenticated_handle(
            &session.device_id,
            &session.session_id,
            MonotonicMillis(201),
        )
        .unwrap();
    let keys = fixture
        .authority
        .operation_keys(&session.device_id, &request.operation_id);
    assert_eq!(keys.len(), 1);
    assert!(matches!(
        fixture
            .authority
            .lookup(&handle, &keys[0].scope, TimestampMs(2_001))
            .unwrap(),
        mgo_core::phase1::idempotency::IdempotencyLookupOutcome::Terminal { result, .. }
            if result.state == OperationState::Fenced
                && result.outcome == OperationOutcome::NotDispatched
    ));
}

#[test]
fn invalid_adapter_result_is_reconciled_as_unknown() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000009",
        "idem-9",
        2_000,
    );
    fixture
        .adapter
        .invalid_dispatch
        .store(true, Ordering::SeqCst);
    fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::InternalError
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 1);
    assert!(matches!(
        fixture
            .runtime
            .submit_ai(request, MonotonicMillis(202), TimestampMs(2_002))
            .unwrap(),
        super::runtime::AdmissionOutcome::DuplicateTerminal { result }
            if result.state == OperationState::OutcomeUnknown
    ));
}

#[test]
fn fence_terminalizes_queued_undispatched_actions() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000010",
        "idem-10",
        2_000,
    );
    fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_001),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(201)),
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));
    assert_eq!(fixture.runtime.queued_actions(), 0);
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 0);

    let handle = fixture
        .authority
        .authenticated_handle(
            &session.device_id,
            &session.session_id,
            MonotonicMillis(202),
        )
        .unwrap();
    let keys = fixture
        .authority
        .operation_keys(&session.device_id, &request.operation_id);
    assert_eq!(keys.len(), 1);
    assert!(matches!(
        fixture
            .authority
            .lookup(&handle, &keys[0].scope, TimestampMs(2_002))
            .unwrap(),
        mgo_core::phase1::idempotency::IdempotencyLookupOutcome::Terminal { result, .. }
            if result.state == OperationState::Fenced
                && result.outcome == OperationOutcome::NotDispatched
    ));
}

#[test]
fn restart_recovery_terminalizes_retained_in_progress_work() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000011",
        "idem-11",
        2_000,
    );
    fixture
        .runtime
        .submit_ai(request, MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();

    let recovered = HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    assert_eq!(
        recovered.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    recovered.begin_recovery();
    for (device_id, _, _) in recovered.recovery_claims() {
        recovered.confirm_cleanup(&device_id).unwrap();
    }
    assert_eq!(
        recovered
            .complete_recovery(TimestampMs(1_999))
            .unwrap_err()
            .code,
        ErrorCode::InternalError
    );
    recovered.complete_recovery(TimestampMs(3_000)).unwrap();
    let snapshot = recovered.ledger_snapshot().unwrap();
    assert_eq!(snapshot.entries.len(), 1);
    let entry = snapshot.entries.values().next().unwrap();
    assert_eq!(
        entry.record.state,
        mgo_core::phase1::idempotency::IdempotencyRecordState::Terminal
    );
    assert!(matches!(
        entry.record.terminal_result.as_ref(),
        Some(OperationResult {
            state: OperationState::Fenced,
            outcome: OperationOutcome::NotDispatched,
            finished_at: Some(TimestampMs(3_000)),
            reconciled_at: None,
            ..
        })
    ));
}

#[test]
fn runtime_restart_recovery_reconciles_unknown_at_actual_observation_time() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000012",
        "idem-12",
        2_000,
    );
    fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    let handle = fixture
        .authority
        .authenticated_handle(
            &session.device_id,
            &session.session_id,
            MonotonicMillis(200),
        )
        .unwrap();
    let keys = fixture
        .authority
        .operation_keys(&session.device_id, &request.operation_id);
    assert_eq!(keys.len(), 1);
    fixture
        .authority
        .record_dispatch_intent(&handle, &keys[0].scope, &request.operation_id)
        .unwrap();
    fixture
        .authority
        .record_backend_receipt(
            &handle,
            &keys[0].scope,
            &request.operation_id,
            DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: TimestampMs(2_001),
                accepted_at: Some(TimestampMs(2_001)),
                evidence: None,
            },
        )
        .unwrap();

    // Simulate a crash after the backend receipt but before operation completion.
    let recovered_authority = Arc::new(HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    let recovered_runtime = SessionRuntime::new(
        runtime_config(),
        recovered_authority.clone(),
        fixture.audit.clone(),
        fixture.adapter.clone(),
        Arc::new(MockVerifier::default()),
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    recovered_runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    let snapshot = recovered_authority.ledger_snapshot().unwrap();
    let result = snapshot
        .entries
        .values()
        .next()
        .unwrap()
        .record
        .terminal_result
        .as_ref()
        .unwrap();
    assert_eq!(result.state, OperationState::OutcomeUnknown);
    assert_eq!(result.finished_at, Some(TimestampMs(3_000)));
    assert_eq!(result.reconciled_at, Some(TimestampMs(3_000)));
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 0);
}

#[test]
fn cleanup_must_be_confirmed_before_new_dispatch() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    fixture.adapter.fail_cleanup.store(true, Ordering::SeqCst);
    let request = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    let decision = fixture
        .runtime
        .emergency_fence(request, MonotonicMillis(200));
    assert!(matches!(
        decision,
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            fence_advanced: true,
            ..
        }
    ));
    assert_eq!(
        fixture.runtime.session().unwrap().state,
        mgo_core::phase1::session::DeviceSessionState::Fenced
    );
    fixture.adapter.fail_cleanup.store(false, Ordering::SeqCst);
    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_001))
        .unwrap();
    let current = fixture.runtime.session().unwrap();
    let next = envelope(
        &current,
        "00000000-0000-4000-8000-000000000005",
        "idem-5",
        2_500,
    );
    fixture
        .runtime
        .submit_ai(next, MonotonicMillis(202), TimestampMs(2_002))
        .unwrap();
    assert!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(203), TimestampMs(2_003))
            .unwrap()
            .is_some()
    );
}

#[test]
fn fence_journal_failure_is_fail_closed_and_audit_is_truthful() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    *fixture.journal.state.lock().unwrap() = FenceJournalState::Unavailable;
    let request = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    let decision = fixture
        .runtime
        .emergency_fence(request, MonotonicMillis(200));
    assert!(matches!(
        decision,
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::FenceJournalUnavailable,
            fence_advanced: true,
            ..
        }
    ));
    assert!(fixture.audit.fences().is_empty());
    let journaled = fixture
        .audit
        .records()
        .into_iter()
        .find_map(|record| match record.event {
            mgo_core::phase1::audit::AuditEvent::FenceChanged { transition } => {
                Some(transition.journaled)
            }
            _ => None,
        });
    assert_eq!(journaled, Some(false));
    let current = fixture.runtime.session().unwrap();
    assert!(matches!(
        fixture.runtime.emergency_fence(
            mgo_core::phase1::human::EmergencyFenceRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
                device_id: current.device_id.clone(),
                session_id: current.session_id.clone(),
                claim_id: current.claim_id.clone(),
                claim_epoch: current.claim_epoch,
                requested_at: TimestampMs(2_001),
            },
            MonotonicMillis(201),
        ),
        mgo_core::phase1::human::EmergencyFenceDecision::Rejected {
            error: ErrorCode::OwnershipUncertain,
            ..
        }
    ));
    assert_eq!(current.fence_epoch, FenceEpoch::new(2));
    assert_eq!(fixture.authority.pending_fences().unwrap().len(), 1);
    assert_eq!(
        fixture
            .authority
            .clear_pending_fence(&current.device_id)
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
    let next = envelope(
        &current,
        "00000000-0000-4000-8000-000000000007",
        "idem-7",
        2_500,
    );
    assert_eq!(
        fixture
            .runtime
            .submit_ai(next, MonotonicMillis(201), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
    assert_eq!(
        fixture
            .runtime
            .confirm_cleanup_and_ready(TimestampMs(2_002))
            .unwrap_err()
            .code,
        ErrorCode::FenceJournalUnavailable
    );
    assert_eq!(
        fixture.runtime.session().unwrap().state,
        mgo_core::phase1::session::DeviceSessionState::Fenced
    );

    *fixture.journal.state.lock().unwrap() = FenceJournalState::Available;
    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_003))
        .unwrap();
    assert_eq!(
        fixture.runtime.session().unwrap().state,
        mgo_core::phase1::session::DeviceSessionState::Ready
    );
    assert_eq!(fixture.audit.fences().len(), 1);
    let journaled = fixture
        .audit
        .records()
        .into_iter()
        .filter_map(|record| match record.event {
            mgo_core::phase1::audit::AuditEvent::FenceChanged { transition } => {
                Some(transition.journaled)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(journaled, vec![false, true]);
}

#[test]
fn audit_cursor_resumes_monotonic_sequences_and_event_ids() {
    let main = Arc::new(MemoryAudit::available());
    let journal = Arc::new(MemoryJournal::available());
    let audit = AuditService::with_cursor(
        main,
        journal,
        AuditCursor {
            main_sequence: 40,
            journal_sequence: 7,
            event_id: 12,
        },
    );
    let context = AuditContext {
        actor: mgo_core::phase1::audit::AuditActor {
            actor_id: Some(actor()),
            actor_class: ActorClass::AiOrUntrustedSameUser,
        },
        device_id: None,
        session_id: None,
        claim_id: None,
        claim_epoch: None,
        fence_epoch: None,
        operation_id: None,
    };
    let record = audit
        .record(
            context,
            mgo_core::phase1::audit::AuditEvent::RecoveryDecision {
                decision: mgo_core::phase1::audit::RecoveryDecision::Ready,
            },
            TimestampMs(10),
        )
        .unwrap();
    assert_eq!(record.sequence.get(), 41);
    assert_eq!(record.event_id.as_str(), "audit-13");

    let journal_record = audit
        .record_fence_journal(FenceJournalRecord {
            journal_sequence: mgo_core::phase1::identity::EventSequence::new(0),
            device_id: device(),
            session_id: SessionId::new("session-cursor").unwrap(),
            transition: mgo_core::phase1::audit::FenceAuditTransition {
                previous_fence_epoch: FenceEpoch::new(0),
                fence_epoch: FenceEpoch::new(1),
                trigger: mgo_core::phase1::audit::FenceTrigger::EmergencyFence,
                queued_ai_removed: 0,
                cancellation_requested: true,
                journaled: true,
            },
            reserved_bytes: 1,
            fsynced_before_ack: true,
            recorded_at: TimestampMs(11),
            reconciled: false,
        })
        .unwrap();
    assert_eq!(journal_record.journal_sequence.get(), 8);
}

#[test]
fn human_takeover_fences_before_grant_and_consumes_credential_once() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    let request = HumanTakeoverRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        credential: credential.clone(),
        requested_at: TimestampMs(2_000),
    };
    let accepted = fixture
        .runtime
        .human_takeover(request.clone(), MonotonicMillis(200));
    assert!(matches!(
        accepted,
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { .. }
    ));
    let records = fixture.audit.records();
    let fence = records
        .iter()
        .position(|record| {
            matches!(
                &record.event,
                mgo_core::phase1::audit::AuditEvent::FenceChanged { .. }
            )
        })
        .unwrap();
    let grant = records
        .iter()
        .position(|record| {
            matches!(
                &record.event,
                mgo_core::phase1::audit::AuditEvent::HumanGrant { .. }
            )
        })
        .unwrap();
    assert!(fence < grant);
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(2)
    );
    let replay = fixture
        .runtime
        .human_takeover(request, MonotonicMillis(201));
    assert!(matches!(
        replay,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::HumanCredentialReplayed,
            ..
        }
    ));
}

/// A lazily-resolved handle on the runtime that owns the claim lease.
///
/// The verifier renews the lease from inside the presence gate, and the
/// renewal needs the runtime, but the runtime needs the verifier. The handle
/// breaks that cycle.
type RuntimeHandle =
    Arc<Mutex<Option<Arc<SessionRuntime<MemoryStorage, MemoryAudit, MemoryJournal>>>>>;

/// A verifier that renews the claim lease while the presence gate is still
/// open, then lets the gate pass.
///
/// This reproduces the real defect deterministically: on the device the
/// biometric gate blocks for up to eight seconds, the daemon's renewal tick
/// fires inside that window and slides the lease's `issued_at` forward, and
/// the takeover is then refused with `stale_claim` even though the owner's
/// fingerprint was already accepted.
struct RenewingVerifier {
    consumed: Mutex<BTreeSet<CredentialId>>,
    /// Renews the lease exactly once, from inside the presence gate.
    on_gate: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl RenewingVerifier {
    fn new(on_gate: Box<dyn FnOnce() + Send>) -> Self {
        Self {
            consumed: Mutex::new(BTreeSet::new()),
            on_gate: Mutex::new(Some(on_gate)),
        }
    }
}

impl HumanTakeoverVerifier for RenewingVerifier {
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
        // The presence gate is open here. The lease is renewed inside this
        // window, exactly as the daemon's renewal tick does on the device.
        if let Some(renew) = self.on_gate.lock().unwrap().take() {
            renew();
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

/// A lease renewed while the presence gate is open must not turn a legitimate
/// takeover into `stale_claim`.
///
/// The renewal slides the lease's `issued_at` forward. The request's own
/// timestamp then predates the current lease window, and validating the lease
/// against that stale timestamp reads as "before the lease was issued". The
/// takeover path therefore has to re-read the clock once the gate is through.
#[test]
fn a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = Arc::new(HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    let audit = Arc::new(AuditService::new(
        Arc::new(MemoryAudit::available()),
        Arc::new(MemoryJournal::available()),
    ));
    let adapter = Arc::new(MockAdapter {
        events: None,
        ..Default::default()
    });
    // The renewal happens inside the presence gate. It needs the runtime that
    // owns the lease, so the verifier holds a lazily-resolved handle.
    let runtime: RuntimeHandle = Arc::new(Mutex::new(None));
    let renewal_handle = runtime.clone();
    let verifier = Arc::new(RenewingVerifier::new(Box::new(move || {
        let runtime = renewal_handle.lock().unwrap().clone().unwrap();
        // Renew at 5_000 ms: the request was minted at 200 ms, so the
        // renewed lease's `issued_at` is far ahead of the request timestamp.
        runtime
            .renew_claim_lease(&device(), MonotonicMillis(5_000))
            .expect("the renewal inside the presence gate is accepted");
    })));
    let session_runtime = SessionRuntime::new(
        runtime_config(),
        authority.clone(),
        audit,
        adapter,
        verifier,
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    let session_runtime = Arc::new(session_runtime);
    *runtime.lock().unwrap() = Some(session_runtime.clone());
    // The production seam: the clock is re-read once the gate is through.
    session_runtime.set_post_gate_clock(Arc::new(|| MonotonicMillis(5_000)));

    let session = session_runtime
        .open_claimed_session(
            claim_request("session-1", "os-session-1", 100),
            SessionGeneration::new(1),
            CapabilityRevision::new(1),
            TimestampMs(1_000),
        )
        .unwrap();
    let lease = authority.claim_for(&session.device_id).unwrap();
    assert_eq!(lease.issued_at, MonotonicMillis(100));
    let credential = human_credential(&session, &lease);
    let request = HumanTakeoverRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        credential,
        requested_at: TimestampMs(2_000),
    };

    // Before the fix this was rejected with `stale_claim`: the renewal had
    // slid the lease's `issued_at` to 5_000 ms, and the request's `now` of
    // 200 ms compared as "before the lease was issued".
    let decision = session_runtime.human_takeover(request, MonotonicMillis(200));
    let transition = match decision {
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { transition } => transition,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected { error, .. } => {
            panic!("the takeover must be accepted, but it was refused with {error:?}")
        }
    };
    assert_eq!(
        transition.grant.scope,
        HumanActionScope::new(vec![HumanActionKind::Tap]).unwrap()
    );
    assert_eq!(transition.fence_epoch, FenceEpoch::new(2));
    assert_eq!(transition.previous_fence_epoch, FenceEpoch::new(1));
    // The lease really was renewed during the gate, so the fix is not passing
    // because the renewal never happened.
    assert_eq!(
        authority.claim_for(&session.device_id).unwrap().issued_at,
        MonotonicMillis(5_000)
    );
}

/// The clock seam must not resurrect a lease whose window has genuinely
/// closed. A lease that expired before the gate is still refused.
#[test]
fn a_lease_that_expired_before_the_presence_gate_is_still_refused() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = Arc::new(HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    let audit = Arc::new(AuditService::new(
        Arc::new(MemoryAudit::available()),
        Arc::new(MemoryJournal::available()),
    ));
    let adapter = Arc::new(MockAdapter {
        events: None,
        ..Default::default()
    });
    let verifier = Arc::new(MockVerifier::default());
    let session_runtime = Arc::new(
        SessionRuntime::new(
            runtime_config(),
            authority.clone(),
            audit,
            adapter,
            verifier,
            Arc::new(MockRemotePrincipals),
        )
        .unwrap(),
    );
    // The clock is re-read at 99_000 ms: far past the lease's 15 s expiry.
    session_runtime.set_post_gate_clock(Arc::new(|| MonotonicMillis(99_000)));

    let session = session_runtime
        .open_claimed_session(
            claim_request("session-1", "os-session-1", 100),
            SessionGeneration::new(1),
            CapabilityRevision::new(1),
            TimestampMs(1_000),
        )
        .unwrap();
    let lease = authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    let request = HumanTakeoverRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        credential,
        requested_at: TimestampMs(2_000),
    };
    let decision = session_runtime.human_takeover(request, MonotonicMillis(200));
    assert!(matches!(
        decision,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::StaleClaim,
            ..
        }
    ));
    // No grant was issued.
    assert_eq!(
        session_runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(1)
    );
}

#[test]
fn fence_audits_active_human_grant_revocation() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000030",
        "human-idem-fence",
    );
    let grant_id = submission.request.grant_id.clone();
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_001),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(201)),
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));
    assert_eq!(
        fixture.runtime.human_grant(&grant_id).unwrap().state,
        HumanGrantState::Fenced
    );
    assert!(fixture.audit.records().iter().any(|record| {
        matches!(
            &record.event,
            mgo_core::phase1::audit::AuditEvent::HumanGrant {
                grant_id: event_grant,
                state: HumanGrantState::Fenced,
                outcome: mgo_core::phase1::audit::HumanGrantAuditOutcome::Fenced,
                ..
            } if event_grant == &grant_id
        )
    }));
}

#[test]
fn fence_grant_audit_retry_retires_durable_obligation_in_same_process() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000032",
        "human-idem-fence-retry",
    );
    let grant_id = submission.request.grant_id.clone();
    // The fence writes its correlated main audit first and the grant-revocation
    // audit second. Fail only the latter to exercise partial durable progress.
    fixture.audit_sink.fail_at.store(
        fixture.audit_sink.append_calls.load(Ordering::SeqCst) + 2,
        Ordering::SeqCst,
    );
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_001),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(201)),
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::AuditUnavailable,
            ..
        }
    ));
    assert_eq!(
        fixture.runtime.human_grant(&grant_id).unwrap().state,
        HumanGrantState::Fenced
    );
    assert!(!fixture.audit.records().iter().any(|record| {
        matches!(
            &record.event,
            mgo_core::phase1::audit::AuditEvent::HumanGrant {
                grant_id: event_grant,
                state: HumanGrantState::Fenced,
                ..
            } if event_grant == &grant_id
        )
    }));
    assert_eq!(fixture.authority.pending_fences().unwrap().len(), 1);

    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_002))
        .unwrap();
    assert_eq!(
        fixture.runtime.session().unwrap().state,
        mgo_core::phase1::session::DeviceSessionState::Ready
    );
    assert!(fixture.authority.pending_fences().unwrap().is_empty());
    assert_eq!(
        fixture
            .audit
            .records()
            .iter()
            .filter(|record| {
                matches!(
                    &record.event,
                    mgo_core::phase1::audit::AuditEvent::HumanGrant {
                        grant_id: event_grant,
                        state: HumanGrantState::Fenced,
                        ..
                    } if event_grant == &grant_id
                )
            })
            .count(),
        1
    );
}

#[test]
fn human_dispatch_retry_is_durable_and_audit_is_correlated() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000020",
        "human-idem-1",
    );
    let operation_id = submission.operation_id.clone();
    let result = fixture
        .runtime
        .submit_human(submission.clone(), TimestampMs(2_001), MonotonicMillis(201))
        .unwrap();
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 1);

    // Operation identity is excluded from the canonical request hash. A retry
    // with the same key/action but a new operation ID returns the retained
    // terminal result and never reaches the adapter again.
    let mut retry = submission;
    retry.operation_id = OperationId::new("00000000-0000-4000-8000-000000000021").unwrap();
    let duplicate = fixture
        .runtime
        .submit_human(retry, TimestampMs(2_002), MonotonicMillis(202))
        .unwrap();
    assert_eq!(duplicate.operation_id, operation_id);
    assert_eq!(duplicate.state, OperationState::Completed);
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 1);

    for event_name in ["admitted", "dispatched", "result"] {
        let count = fixture
            .audit
            .records()
            .iter()
            .filter(|record| match (&record.event, event_name) {
                (
                    mgo_core::phase1::audit::AuditEvent::ActionAdmitted {
                        operation_id: event_op,
                        ..
                    },
                    "admitted",
                ) => event_op == &operation_id,
                (
                    mgo_core::phase1::audit::AuditEvent::ActionDispatched {
                        operation_id: event_op,
                    },
                    "dispatched",
                ) => event_op == &operation_id,
                (
                    mgo_core::phase1::audit::AuditEvent::ActionResult {
                        operation_id: event_op,
                        ..
                    },
                    "result",
                ) => event_op == &operation_id,
                _ => false,
            })
            .count();
        assert_eq!(count, 1, "missing correlated human {event_name} audit");
    }
}

#[test]
fn human_duplicate_in_progress_uses_retained_operation_identity() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000025",
        "human-idem-5",
    );
    let current = fixture.runtime.session().unwrap();
    let lease = fixture.authority.claim_for(&current.device_id).unwrap();
    let handle = fixture
        .authority
        .authenticated_handle(
            &current.device_id,
            &current.session_id,
            MonotonicMillis(201),
        )
        .unwrap();
    let reservation = IdempotencyReservationRequest {
        device_id: Some(current.device_id.clone()),
        actor_id: submission.request.actor.actor_id.clone(),
        original_scope: OriginalOperationScope {
            authority: scope(),
            actor_id: submission.request.actor.actor_id.clone(),
            claim_scope: Some(lease.scope.clone()),
            claim_id: current.claim_id.clone(),
            session_id: current.session_id.clone(),
            session_generation: current.session_generation,
            claim_epoch: current.claim_epoch,
            fence_epoch: current.fence_epoch,
        },
        idempotency_key: submission.idempotency_key.clone(),
        canonical_hash: super::claim::canonical_human_hash(
            &submission.request,
            &current,
            &lease,
            &scope(),
            &submission.operation_id,
            &submission.idempotency_key,
        )
        .unwrap(),
        operation_id: submission.operation_id.clone(),
        requested_at: TimestampMs(2_001),
    };
    let key_scope = reservation.key_scope().unwrap();
    assert!(matches!(
        fixture
            .authority
            .reserve(&handle, &reservation, TimestampMs(2_001))
            .unwrap(),
        mgo_core::phase1::idempotency::IdempotencyReserveOutcome::Reserved { .. }
    ));
    fixture
        .authority
        .record_dispatch_intent(&handle, &key_scope, &submission.operation_id)
        .unwrap();
    let receipt = DispatchReceipt {
        acceptance: DispatchAcceptance::Accepted,
        observed_at: TimestampMs(2_001),
        accepted_at: Some(TimestampMs(2_001)),
        evidence: None,
    };
    fixture
        .authority
        .record_backend_receipt(
            &handle,
            &key_scope,
            &submission.operation_id,
            receipt.clone(),
        )
        .unwrap();
    let retained_receipt = fixture
        .storage
        .load()
        .unwrap()
        .entries
        .values()
        .find(|entry| entry.record.operation_id == submission.operation_id)
        .unwrap()
        .record
        .backend_receipt
        .clone();

    // The canonical hash excludes operation ID, so this is the same durable
    // key. Reconciliation must use the retained operation, not the retry's ID.
    let mut retry = submission;
    retry.operation_id = OperationId::new("00000000-0000-4000-8000-000000000026").unwrap();
    let result = fixture
        .runtime
        .submit_human(retry, TimestampMs(2_002), MonotonicMillis(202))
        .unwrap();
    assert_eq!(
        result.operation_id,
        OperationId::new("00000000-0000-4000-8000-000000000025").unwrap()
    );
    assert_eq!(result.state, OperationState::OutcomeUnknown);
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 0);
    let reconciled_receipt = fixture
        .storage
        .load()
        .unwrap()
        .entries
        .values()
        .find(|entry| {
            entry.record.operation_id
                == OperationId::new("00000000-0000-4000-8000-000000000025").unwrap()
        })
        .unwrap()
        .record
        .backend_receipt
        .clone();
    assert_eq!(reconciled_receipt, retained_receipt);
}

#[test]
fn human_adapter_failure_is_unknown_and_never_replayed() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000022",
        "human-idem-2",
    );
    fixture
        .adapter
        .fail_human_dispatch
        .store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .submit_human(submission.clone(), TimestampMs(2_001), MonotonicMillis(201))
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    fixture
        .adapter
        .fail_human_dispatch
        .store(false, Ordering::SeqCst);
    let retry = fixture
        .runtime
        .submit_human(submission, TimestampMs(2_002), MonotonicMillis(202))
        .unwrap();
    assert_eq!(retry.state, OperationState::OutcomeUnknown);
    assert_eq!(retry.outcome, OperationOutcome::Unknown);
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture
            .audit
            .records()
            .iter()
            .filter(|record| matches!(
                &record.event,
                mgo_core::phase1::audit::AuditEvent::ActionResult {
                    result: mgo_core::phase1::audit::OperationResultSummary {
                        state: OperationState::OutcomeUnknown,
                        ..
                    },
                    ..
                }
            ))
            .count(),
        1
    );
}

#[test]
fn invalid_human_adapter_result_is_reconciled_as_unknown() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000023",
        "human-idem-3",
    );
    fixture
        .adapter
        .invalid_human_dispatch
        .store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .submit_human(submission.clone(), TimestampMs(2_001), MonotonicMillis(201))
            .unwrap_err()
            .code,
        ErrorCode::InternalError
    );
    let retry = fixture
        .runtime
        .submit_human(submission, TimestampMs(2_002), MonotonicMillis(202))
        .unwrap();
    assert_eq!(retry.state, OperationState::OutcomeUnknown);
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 1);
}

#[test]
fn human_audit_failure_after_reservation_terminalizes_without_dispatch() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000024",
        "human-idem-4",
    );
    fixture.audit_sink.fail_next.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .submit_human(submission.clone(), TimestampMs(2_001), MonotonicMillis(201))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 0);
    let handle = fixture
        .authority
        .authenticated_handle(
            &session.device_id,
            &session.session_id,
            MonotonicMillis(202),
        )
        .unwrap();
    let keys = fixture
        .authority
        .operation_keys(&session.device_id, &submission.operation_id);
    assert_eq!(keys.len(), 1);
    assert!(matches!(
        fixture
            .authority
            .lookup(&handle, &keys[0].scope, TimestampMs(2_002))
            .unwrap(),
        mgo_core::phase1::idempotency::IdempotencyLookupOutcome::Terminal { result, .. }
            if result.state == OperationState::Fenced
                && result.outcome == OperationOutcome::NotDispatched
    ));
}

#[test]
fn peer_port_is_delegated_and_stale_remote_authority_fails_after_host_fence() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let fixture = Fixture::new(Some(events.clone()));
    fixture.open();
    let pairing_id = PairingId::new("pair-1").unwrap();
    let peer_id = PeerId::new("peer-1").unwrap();
    let audit_hook = Arc::new(CountingAuditHook::default());
    let policy = Arc::new(MockEndpointPolicy::default());
    let port = Arc::new(MockPeerPort {
        events: Some(events.clone()),
        ..Default::default()
    });
    let integration = PeerIntegration::new(
        port.clone(),
        Arc::new(MockCredentials),
        policy,
        pairing_id.clone(),
        peer_id.clone(),
        audit_hook,
    );
    let authority: &dyn PeerRuntimeAuthority = &fixture.runtime;
    let opened = integration
        .open_session(
            authority,
            open_session_request(
                &pairing_id,
                &peer_id,
                &RemotePrincipalId::new("remote-1").unwrap(),
            ),
        )
        .unwrap();
    let peer_session = integration
        .renew_session(authority, SessionRequest { session: opened })
        .unwrap();
    assert_eq!(peer_session.session_generation, SessionGeneration::new(1));
    assert_eq!(peer_session.fence_epoch, FenceEpoch::new(2));
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(1)
    );
    let mapped = integration
        .map_remote_principal(
            authority,
            RemotePrincipalRequest {
                session: peer_session.clone(),
                asserted_actor_id: ActorId::new("spoofed-actor").unwrap(),
            },
        )
        .unwrap();
    assert_eq!(
        mapped.actor.actor_id,
        ActorId::new("attested-remote-1").unwrap()
    );
    integration
        .fence_session(
            authority,
            FenceRequest {
                session: peer_session.clone(),
                reason: "test-fence".to_string(),
                observed_at: TimestampMs(2_000),
            },
        )
        .unwrap();
    let normal_fence_trigger = fixture
        .audit
        .records()
        .iter()
        .rev()
        .find_map(|record| match &record.event {
            mgo_core::phase1::audit::AuditEvent::FenceChanged { transition } => {
                Some(transition.trigger)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(normal_fence_trigger, FenceTrigger::TransportChanged);
    let order = events.lock().unwrap().clone();
    assert!(
        order.iter().position(|event| event == "cleanup").unwrap()
            < order
                .iter()
                .position(|event| event == "peer-fence")
                .unwrap()
    );

    let stale = AuthorizeRemoteRequest {
        target_id: peer_session.target_id.clone(),
        authority_scope: peer_session.authority_scope.clone(),
        remote_lease_id: None,
        session: peer_session.clone(),
        actor_id: ActorId::new("attested-remote-1").unwrap(),
        operation_id: OperationId::new("00000000-0000-4000-8000-000000000006").unwrap(),
        idempotency_key: None,
        claim_id: peer_session.claim_id.clone(),
        claim_epoch: peer_session.claim_epoch,
        fence_epoch: peer_session.fence_epoch,
        requested_at: TimestampMs(2_001),
    };
    let peer_calls = port.calls.lock().unwrap().len();
    assert!(matches!(
        integration.authorize_remote_request(authority, stale.clone()),
        Err(PeerBridgeError::StaleFence)
    ));
    // The shared port was entered, but authority failed before any phone-side
    // authorization/dispatch operation was recorded or allowed.
    assert_eq!(port.calls.lock().unwrap().len(), peer_calls);
    assert!(matches!(
        fixture.runtime.authorize_remote_request(
            &stale,
            &ActorIdentity::ai_or_untrusted_same_user(ActorId::new("attested-remote-1").unwrap())
        ),
        Err(PeerBridgeError::StaleFence)
    ));
}

#[test]
fn remote_reconciliation_rejects_stale_host_state_before_ledger_mutation() {
    let fixture = Fixture::new(None);
    fixture.open();
    let integration = PeerIntegration::new(
        Arc::new(MockPeerPort::default()),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        PairingId::new("pair-reconcile").unwrap(),
        PeerId::new("peer-reconcile").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    let opened = integration
        .open_session(
            &fixture.runtime,
            open_session_request(
                &PairingId::new("pair-reconcile").unwrap(),
                &PeerId::new("peer-reconcile").unwrap(),
                &RemotePrincipalId::new("remote-reconcile").unwrap(),
            ),
        )
        .unwrap();
    let current = fixture.runtime.session().unwrap();
    assert!(matches!(
        fixture.runtime.emergency_fence(
            mgo_core::phase1::human::EmergencyFenceRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
                device_id: current.device_id,
                session_id: current.session_id,
                claim_id: current.claim_id,
                claim_epoch: current.claim_epoch,
                requested_at: TimestampMs(2_000),
            },
            MonotonicMillis(200)
        ),
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));
    let before = fixture.storage.load().unwrap();
    let persist_calls = fixture.storage.persist_calls.load(Ordering::SeqCst);
    assert!(matches!(
        fixture
            .runtime
            .reconcile_remote_state(&ReconcileRemoteRequest {
                session: opened,
                operation_id: OperationId::new("00000000-0000-4000-8000-000000000028").unwrap(),
                observed_at: TimestampMs(2_001),
            }),
        Err(PeerBridgeError::StaleFence)
    ));
    assert_eq!(
        fixture.storage.persist_calls.load(Ordering::SeqCst),
        persist_calls
    );
    assert_eq!(fixture.storage.load().unwrap(), before);
}

#[test]
fn fresh_runtime_recovery_preserves_fence_high_water() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(200)),
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));

    // A new authority/runtime has no in-memory session or pending-fence
    // evidence. It must still clean the durable owner and retain the fence
    // high-water mark.
    let recovered_authority = Arc::new(HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    let recovered_runtime = SessionRuntime::new(
        runtime_config(),
        recovered_authority.clone(),
        fixture.audit.clone(),
        fixture.adapter.clone(),
        Arc::new(MockVerifier::default()),
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    recovered_runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    assert!(recovered_runtime.session().is_none());

    let mut rollback = claim_request("session-2", "login-2", 300);
    rollback.fence_epoch = FenceEpoch::new(1);
    assert_eq!(
        recovered_authority
            .request_claim(rollback.clone())
            .unwrap_err()
            .code,
        ErrorCode::StaleFence
    );
    let recovered_snapshot = recovered_authority.ledger_snapshot().unwrap();
    assert!(recovered_snapshot.claims.is_empty());
    assert_eq!(
        recovered_snapshot.fence_epochs.get(&device()),
        Some(&FenceEpoch::new(2))
    );
    rollback.fence_epoch = FenceEpoch::new(2);
    let second = recovered_authority.request_claim(rollback).unwrap();
    assert_eq!(second.scope.claim_epoch, ClaimEpoch::new(2));
}

#[test]
fn restart_recovery_waits_for_main_audit_even_without_pending_fence() {
    let fixture = Fixture::new(None);
    fixture.open();
    let recovered_authority = Arc::new(HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    let recovered_runtime = SessionRuntime::new(
        runtime_config(),
        recovered_authority.clone(),
        fixture.audit.clone(),
        fixture.adapter.clone(),
        Arc::new(MockVerifier::default()),
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Unavailable;
    assert_eq!(
        recovered_runtime
            .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    assert!(
        recovered_authority
            .ledger_snapshot()
            .unwrap()
            .claims
            .values()
            .all(|claim| claim.cleanup_confirmed)
    );

    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Available;
    recovered_runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Available
    );
    assert!(recovered_runtime.session().is_none());
    assert!(recovered_runtime.check_peer_audit(false).is_ok());
}

#[test]
fn recovery_waits_for_fence_journal_and_correlated_main_audit() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    *fixture.journal.state.lock().unwrap() = FenceJournalState::Unavailable;
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Unavailable;
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(200)),
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded { .. }
    ));

    assert_eq!(
        fixture
            .runtime
            .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
            .unwrap_err()
            .code,
        ErrorCode::FenceJournalUnavailable
    );
    assert_eq!(
        fixture.authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    *fixture.journal.state.lock().unwrap() = FenceJournalState::Available;
    assert_eq!(
        fixture
            .runtime
            .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(
        fixture.authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );

    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Available;
    fixture
        .runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    assert_eq!(
        fixture.authority.status(),
        super::claim::ClaimAuthorityStatus::Available
    );
    assert!(fixture.runtime.session().is_none());
    assert_eq!(fixture.audit.fences().len(), 1);
}

#[test]
fn fresh_runtime_recovery_resolves_durable_partial_fence_evidence() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Unavailable;
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(200)),
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::AuditUnavailable,
            ..
        }
    ));
    assert_eq!(fixture.audit.fences().len(), 1);
    assert_eq!(fixture.authority.pending_fences().unwrap().len(), 1);
    assert!(!fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::FenceChanged { .. }
    )));

    // Reconstruct both authority and runtime from durable storage. The pending
    // evidence, not an in-memory session, drives correlated audit reconciliation.
    let recovered_authority = Arc::new(HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    assert_eq!(recovered_authority.pending_fences().unwrap().len(), 1);
    // Journal success alone is not enough to clear the obligation. The
    // correlated main-audit append must also be durably attested.
    assert_eq!(
        recovered_authority
            .clear_pending_fence(&session.device_id)
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
    let recovered_runtime = SessionRuntime::new(
        runtime_config(),
        recovered_authority.clone(),
        fixture.audit.clone(),
        fixture.adapter.clone(),
        Arc::new(MockVerifier::default()),
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Available;
    recovered_runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Available
    );
    assert!(recovered_authority.pending_fences().unwrap().is_empty());
    assert_eq!(
        fixture
            .audit
            .records()
            .iter()
            .filter(|record| matches!(
                &record.event,
                mgo_core::phase1::audit::AuditEvent::FenceChanged { .. }
            ))
            .count(),
        1
    );
}

#[test]
fn fence_journal_mark_failure_keeps_evidence_until_restart_reconciliation() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    // Fence evidence is the first persist; marking the successful journal write
    // is the second. Fail only that second write to model a crash window.
    fixture.storage.fail_persist_at.store(
        fixture.storage.persist_calls.load(Ordering::SeqCst) + 2,
        Ordering::SeqCst,
    );
    let fence = mgo_core::phase1::human::EmergencyFenceRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        device_id: session.device_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: session.claim_id.clone(),
        claim_epoch: session.claim_epoch,
        requested_at: TimestampMs(2_000),
    };
    assert!(matches!(
        fixture.runtime.emergency_fence(fence, MonotonicMillis(200)),
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::LedgerUnavailable,
            ..
        }
    ));
    assert_eq!(fixture.audit.fences().len(), 1);
    let durable = fixture.storage.load().unwrap();
    assert_eq!(durable.pending_fences.len(), 1);
    assert!(
        durable
            .pending_fences
            .get(&session.device_id)
            .unwrap()
            .journal
            .is_some()
    );
    assert!(fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::FenceChanged { transition }
            if transition.journaled
    )));

    let recovered_authority = Arc::new(HostClaimAuthority::new(
        fixture.storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    ));
    assert_eq!(
        recovered_authority.status(),
        super::claim::ClaimAuthorityStatus::Recovering
    );
    let recovered_runtime = SessionRuntime::new(
        runtime_config(),
        recovered_authority.clone(),
        fixture.audit.clone(),
        fixture.adapter.clone(),
        Arc::new(MockVerifier::default()),
        Arc::new(MockRemotePrincipals),
    )
    .unwrap();
    recovered_runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(300))
        .unwrap();
    assert!(recovered_authority.pending_fences().unwrap().is_empty());
    assert_eq!(fixture.audit.fences().len(), 2);
}

#[test]
fn human_takeover_cannot_grant_while_fence_evidence_is_pending() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    *fixture.journal.state.lock().unwrap() = FenceJournalState::Unavailable;
    let fenced = fixture.runtime.emergency_fence(
        mgo_core::phase1::human::EmergencyFenceRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(200),
    );
    assert!(matches!(
        fenced,
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::FenceJournalUnavailable,
            fence_advanced: true,
            ..
        }
    ));
    assert_eq!(fixture.authority.pending_fences().unwrap().len(), 1);

    *fixture.journal.state.lock().unwrap() = FenceJournalState::Available;
    let rejected = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential: credential.clone(),
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(201),
    );
    assert!(matches!(
        rejected,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::OwnershipUncertain,
            ..
        }
    ));
    assert!(!fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::HumanGrant { .. }
    )));

    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_001))
        .unwrap();
    // The pending-evidence rejection happened before verification, so the same
    // one-use credential remains available after explicit recovery.
    let accepted = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(2_002),
        },
        MonotonicMillis(202),
    );
    assert!(matches!(
        accepted,
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { .. }
    ));
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(3)
    );
    assert!(fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::HumanGrant { .. }
    )));
}

#[test]
fn human_takeover_cannot_bypass_sticky_audit_failure() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    let failed_audit = envelope(
        &session,
        "00000000-0000-4000-8000-000000000025",
        "human-sticky-audit",
        2_000,
    );
    fixture.audit_sink.fail_next.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .submit_ai(failed_audit, MonotonicMillis(200), TimestampMs(2_000))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );

    // The one-shot sink has recovered, but normal mutation remains fail-closed
    // until explicit fence/cleanup recovery completes.
    let rejected = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential: credential.clone(),
            requested_at: TimestampMs(2_001),
        },
        MonotonicMillis(201),
    );
    assert!(matches!(
        rejected,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::AuditUnavailable,
            ..
        }
    ));
    assert!(!fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::HumanGrant { .. }
    )));

    let fenced = fixture.runtime.emergency_fence(
        mgo_core::phase1::human::EmergencyFenceRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            requested_at: TimestampMs(2_002),
        },
        MonotonicMillis(202),
    );
    assert!(matches!(
        fenced,
        mgo_core::phase1::human::EmergencyFenceDecision::Fenced { .. }
    ));
    fixture
        .runtime
        .confirm_cleanup_and_ready(TimestampMs(2_003))
        .unwrap();

    // Sticky audit rejection also happens before credential consumption.
    let accepted = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(2_004),
        },
        MonotonicMillis(203),
    );
    assert!(matches!(
        accepted,
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { .. }
    ));
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(3)
    );
}

#[test]
fn human_takeover_rejects_known_main_audit_outage_before_consuming_credential() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Unavailable;

    let rejected = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential: credential.clone(),
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(200),
    );
    assert!(matches!(
        rejected,
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::AuditUnavailable,
            ..
        }
    ));

    *fixture.audit_sink.state.lock().unwrap() = AuditSinkState::Available;
    let accepted = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(2_001),
        },
        MonotonicMillis(201),
    );
    assert!(matches!(
        accepted,
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { .. }
    ));
}

#[test]
fn human_grant_release_fails_closed_when_audit_append_fails() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let submission = human_submission(
        &fixture,
        &session,
        "00000000-0000-4000-8000-000000000026",
        "human-release-audit",
    );
    fixture.audit_sink.fail_next.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .release_human_grant(&submission.request.grant_id, TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::AuditUnavailable
    );
    assert_eq!(
        fixture
            .runtime
            .human_grant(&submission.request.grant_id)
            .unwrap()
            .state,
        HumanGrantState::Released
    );
}

#[test]
fn pending_peer_open_requires_one_use_attestation_and_nonce_scoped_cancel() {
    let fixture = Fixture::new(None);
    fixture.open();
    let authority: &dyn PeerRuntimeAuthority = &fixture.runtime;
    let pairing_id = PairingId::new("pair-pending").unwrap();
    let peer_id = PeerId::new("peer-pending").unwrap();
    let remote_principal_id = RemotePrincipalId::new("remote-pending").unwrap();
    let generation = SessionGeneration::new(1);
    let first = authority
        .begin_peer_open(
            pairing_id.clone(),
            peer_id.clone(),
            remote_principal_id.clone(),
            generation,
        )
        .unwrap();
    let mut pending = peer_session_handle(open_session_request(
        &pairing_id,
        &peer_id,
        &remote_principal_id,
    ));
    pending.session_id = SessionId::new("pending-open").unwrap();
    pending.capabilities.session_id = pending.session_id.clone();
    let mut actual = pending.clone();
    actual.session_id = SessionId::new("peer-session-pending").unwrap();
    actual.capabilities.session_id = actual.session_id.clone();
    assert!(matches!(
        authority.bind_peer_session(actual.clone(), Some(first)),
        Err(PeerBridgeError::PermissionDenied)
    ));
    authority
        .map_remote_principal(&RemotePrincipalRequest {
            session: pending.clone(),
            asserted_actor_id: ActorId::new("spoofed").unwrap(),
        })
        .unwrap();
    assert!(matches!(
        authority.map_remote_principal(&RemotePrincipalRequest {
            session: pending.clone(),
            asserted_actor_id: ActorId::new("spoofed").unwrap(),
        }),
        Err(PeerBridgeError::PermissionDenied)
    ));

    authority.cancel_peer_open(first);
    let second = authority
        .begin_peer_open(pairing_id, peer_id, remote_principal_id, generation)
        .unwrap();
    authority.cancel_peer_open(first);
    authority
        .map_remote_principal(&RemotePrincipalRequest {
            session: pending,
            asserted_actor_id: ActorId::new("spoofed").unwrap(),
        })
        .unwrap();
    assert!(matches!(
        authority.bind_peer_session(actual.clone(), Some(first)),
        Err(PeerBridgeError::PermissionDenied)
    ));
    authority.bind_peer_session(actual, Some(second)).unwrap();
}

#[test]
fn peer_open_without_attestation_is_rejected_and_guard_is_cleared() {
    let fixture = Fixture::new(None);
    fixture.open();
    let port = Arc::new(MockPeerPort {
        skip_open_attestation: AtomicBool::new(true),
        ..Default::default()
    });
    let integration = PeerIntegration::new(
        port.clone(),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        PairingId::new("pair-skip-attest").unwrap(),
        PeerId::new("peer-skip-attest").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    let request = open_session_request(
        &PairingId::new("pair-skip-attest").unwrap(),
        &PeerId::new("peer-skip-attest").unwrap(),
        &RemotePrincipalId::new("remote-skip-attest").unwrap(),
    );
    assert!(matches!(
        integration.open_session(&fixture.runtime, request.clone()),
        Err(PeerBridgeError::PermissionDenied)
    ));
    port.skip_open_attestation.store(false, Ordering::SeqCst);
    assert!(integration.open_session(&fixture.runtime, request).is_ok());
}

#[test]
fn peer_credential_hook_rejects_invalid_proof_before_port_entry() {
    let fixture = Fixture::new(None);
    fixture.open();
    let port = Arc::new(MockPeerPort::default());
    let integration = PeerIntegration::new(
        port.clone(),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        PairingId::new("pair-credential").unwrap(),
        PeerId::new("peer-credential").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    let request = AuthenticateRequest {
        pairing_id: PairingId::new("pair-credential").unwrap(),
        peer_id: PeerId::new("peer-credential").unwrap(),
        proof: SecretProof::new(b"invalid-proof".to_vec()),
        presented_at: TimestampMs(1_000),
    };
    assert!(matches!(
        integration.authenticate(&fixture.runtime, request.clone()),
        Err(PeerBridgeError::Unauthenticated)
    ));
    assert!(port.calls.lock().unwrap().is_empty());

    let request = AuthenticateRequest {
        proof: SecretProof::new(b"valid-proof".to_vec()),
        ..request
    };
    let reply = integration.authenticate(&fixture.runtime, request).unwrap();
    assert_eq!(reply.peer_id, PeerId::new("peer-credential").unwrap());
    assert_eq!(
        port.calls.lock().unwrap().as_slice(),
        &[PeerBridgeOperation::Authenticate]
    );
}

#[test]
fn endpoint_policy_denial_blocks_peer_open_and_clears_pending_guard() {
    let fixture = Fixture::new(None);
    fixture.open();
    let policy = Arc::new(MockEndpointPolicy::default());
    policy.deny.store(true, Ordering::SeqCst);
    let integration = PeerIntegration::new(
        Arc::new(MockPeerPort::default()),
        Arc::new(MockCredentials),
        policy.clone(),
        PairingId::new("pair-policy").unwrap(),
        PeerId::new("peer-policy").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    let request = open_session_request(
        &PairingId::new("pair-policy").unwrap(),
        &PeerId::new("peer-policy").unwrap(),
        &RemotePrincipalId::new("remote-policy").unwrap(),
    );
    assert!(matches!(
        integration.open_session(&fixture.runtime, request.clone()),
        Err(PeerBridgeError::PermissionDenied)
    ));
    policy.deny.store(false, Ordering::SeqCst);
    assert!(integration.open_session(&fixture.runtime, request).is_ok());
}

#[test]
fn adapter_failure_audits_dispatch_and_unknown_result() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000012",
        "idem-12",
        2_000,
    );
    fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    fixture.adapter.fail_dispatch.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::OutcomeUnknown
    );
    assert_eq!(
        fixture
            .audit
            .records()
            .iter()
            .filter(|record| match &record.event {
                mgo_core::phase1::audit::AuditEvent::ActionDispatched { operation_id } => {
                    operation_id == &request.operation_id
                }
                _ => false,
            })
            .count(),
        1
    );
    assert!(fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::ActionResult { operation_id, result }
            if operation_id == &request.operation_id
                && result.state == OperationState::OutcomeUnknown
                && result.outcome == OperationOutcome::Unknown
    )));
}

#[test]
fn ledger_failure_after_dispatch_still_audits_dispatch_and_result() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000027",
        "idem-27",
        2_000,
    );
    fixture
        .runtime
        .submit_ai(request.clone(), MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    // The next write records dispatch intent; the following receipt write fails
    // after the adapter has already returned a concrete result.
    fixture.storage.fail_persist_at.store(
        fixture.storage.persist_calls.load(Ordering::SeqCst) + 2,
        Ordering::SeqCst,
    );
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::LedgerUnavailable
    );
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture
            .audit
            .records()
            .iter()
            .filter(|record| matches!(
                &record.event,
                mgo_core::phase1::audit::AuditEvent::ActionDispatched { operation_id }
                    if operation_id == &request.operation_id
            ))
            .count(),
        1
    );
    assert!(fixture.audit.records().iter().any(|record| matches!(
        &record.event,
        mgo_core::phase1::audit::AuditEvent::ActionResult { operation_id, result }
            if operation_id == &request.operation_id
                && result.state == OperationState::Completed
                && result.outcome == OperationOutcome::Completed
    )));
}

#[test]
fn fence_staging_failure_skips_journal_and_main_audit_but_attempts_cleanup() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let fixture = Fixture::new(Some(events.clone()));
    let session = fixture.open();
    let audit_records_before = fixture.audit.records().len();
    fixture.storage.fail_persist_at.store(
        fixture.storage.persist_calls.load(Ordering::SeqCst) + 1,
        Ordering::SeqCst,
    );

    let decision = fixture.runtime.emergency_fence(
        mgo_core::phase1::human::EmergencyFenceRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            requested_at: TimestampMs(2_000),
        },
        MonotonicMillis(200),
    );
    assert!(matches!(
        decision,
        mgo_core::phase1::human::EmergencyFenceDecision::Degraded {
            error: ErrorCode::LedgerUnavailable,
            fence_advanced: true,
            ..
        }
    ));
    // No fence was durably staged, so neither audit boundary may record it.
    assert_eq!(fixture.audit.records().len(), audit_records_before);
    assert!(fixture.audit.fences().is_empty());
    // Cleanup is still attempted, and the runtime remains fail-closed.
    assert!(events.lock().unwrap().contains(&"cleanup".to_string()));
    assert_eq!(
        fixture.runtime.session().unwrap().state,
        mgo_core::phase1::session::DeviceSessionState::Fenced
    );
    assert_eq!(
        fixture.authority.status(),
        super::claim::ClaimAuthorityStatus::Unavailable
    );
    assert!(fixture.storage.load().unwrap().pending_fences.is_empty());
}

#[test]
fn human_credential_rejection_audit_failure_blocks_normal_peer_operations() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let credential = human_credential(&session, &lease);
    let request = HumanTakeoverRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        credential: credential.clone(),
        requested_at: TimestampMs(2_000),
    };
    assert!(matches!(
        fixture
            .runtime
            .human_takeover(request.clone(), MonotonicMillis(200)),
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { .. }
    ));

    // The replay is rejected by the verifier, and its rejection audit then
    // fails. That audit failure must be sticky for later normal peer mutation.
    fixture.audit_sink.fail_next.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .runtime
            .human_takeover(request, MonotonicMillis(201)),
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::AuditUnavailable,
            ..
        }
    ));
    assert!(matches!(
        fixture.runtime.check_peer_audit(false),
        Err(PeerBridgeError::AuthorityUnavailable)
    ));
    // Emergency fencing remains available through the reserved journal.
    assert!(fixture.runtime.check_peer_audit(true).is_ok());
}

#[test]
fn monotonic_rollback_is_rejected_before_mutation() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    let ai = envelope(
        &session,
        "00000000-0000-4000-8000-000000000010",
        "monotonic-ai",
        2_000,
    );
    assert_eq!(
        fixture
            .runtime
            .submit_ai(ai.clone(), MonotonicMillis(99), TimestampMs(1_999))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(fixture.runtime.queued_actions(), 0);
    fixture
        .runtime
        .submit_ai(ai, MonotonicMillis(200), TimestampMs(2_000))
        .unwrap();
    assert_eq!(
        fixture
            .runtime
            .dispatch_next(MonotonicMillis(199), TimestampMs(2_001))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(fixture.adapter.dispatches.load(Ordering::SeqCst), 0);
    fixture
        .runtime
        .dispatch_next(MonotonicMillis(201), TimestampMs(2_001))
        .unwrap();

    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let takeover = HumanTakeoverRequest {
        actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
        credential: human_credential(&session, &lease),
        requested_at: TimestampMs(2_002),
    };
    assert!(matches!(
        fixture
            .runtime
            .human_takeover(takeover.clone(), MonotonicMillis(200)),
        mgo_core::phase1::human::HumanTakeoverDecision::Rejected {
            error: ErrorCode::InvalidRequest,
            ..
        }
    ));
    let accepted = fixture
        .runtime
        .human_takeover(takeover, MonotonicMillis(202));
    let grant = match accepted {
        mgo_core::phase1::human::HumanTakeoverDecision::Accepted { transition } => transition.grant,
        _ => panic!("human takeover must succeed after rejected rollback"),
    };
    let current = fixture.runtime.session().unwrap();
    let submission = HumanActionSubmission {
        operation_id: OperationId::new("00000000-0000-4000-8000-000000000011").unwrap(),
        idempotency_key: IdempotencyKey::new("monotonic-human").unwrap(),
        request: HumanActionRequest {
            grant_id: grant.grant_id,
            actor: ActorIdentity {
                actor_id: grant.actor_id,
                actor_class: ActorClass::HumanBrokerVerified,
                os_user_id: Some(grant.os_user_id),
                os_session_id: Some(grant.os_session_id),
                harness: None,
            },
            action: ActionPayload::Tap { x: 5, y: 6 },
            expected_fence_epoch: current.fence_epoch,
        },
    };
    assert_eq!(
        fixture
            .runtime
            .submit_human(submission.clone(), TimestampMs(2_002), MonotonicMillis(201))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 0);
    fixture
        .runtime
        .submit_human(submission, TimestampMs(2_003), MonotonicMillis(203))
        .unwrap();
    assert_eq!(fixture.adapter.human_dispatches.load(Ordering::SeqCst), 1);

    let current = fixture.runtime.session().unwrap();
    let fence_before = current.fence_epoch;
    assert!(matches!(
        fixture.runtime.emergency_fence(
            mgo_core::phase1::human::EmergencyFenceRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
                device_id: current.device_id.clone(),
                session_id: current.session_id.clone(),
                claim_id: current.claim_id.clone(),
                claim_epoch: current.claim_epoch,
                requested_at: TimestampMs(2_004),
            },
            MonotonicMillis(202),
        ),
        mgo_core::phase1::human::EmergencyFenceDecision::Rejected {
            error: ErrorCode::InvalidRequest,
            ..
        }
    ));
    assert_eq!(fixture.runtime.session().unwrap().fence_epoch, fence_before);
    assert_eq!(
        fixture
            .runtime
            .recover_after_restart(TimestampMs(3_000), MonotonicMillis(202))
            .unwrap_err()
            .code,
        ErrorCode::InvalidRequest
    );
    assert_eq!(fixture.runtime.session().unwrap().fence_epoch, fence_before);
    fixture
        .runtime
        .recover_after_restart(TimestampMs(3_000), MonotonicMillis(204))
        .unwrap();
    assert!(fixture.runtime.session().is_none());
}

#[test]
fn peer_lease_renewal_rejects_evidence_before_issuance() {
    let fixture = Fixture::new(None);
    fixture.open();
    let port = Arc::new(MockPeerPort::default());
    let integration = PeerIntegration::new(
        port.clone(),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        PairingId::new("pair-lease").unwrap(),
        PeerId::new("peer-lease").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    let lease = remote_lease();
    assert!(matches!(
        integration.renew_remote_lease(
            &fixture.runtime,
            RenewRemoteLeaseRequest {
                lease: lease.clone(),
                requested_ttl_ms: 5_000,
                observed_at: TimestampMs(999),
            },
        ),
        Err(PeerBridgeError::InvalidRequest)
    ));
    assert!(port.calls.lock().unwrap().is_empty());

    let renewed = integration
        .renew_remote_lease(
            &fixture.runtime,
            RenewRemoteLeaseRequest {
                lease,
                requested_ttl_ms: 5_000,
                observed_at: TimestampMs(1_000),
            },
        )
        .unwrap();
    assert_eq!(renewed.expires_at, TimestampMs(6_000));
    assert_eq!(
        port.calls.lock().unwrap().as_slice(),
        &[PeerBridgeOperation::RenewRemoteLease]
    );
}

#[test]
fn activation_status_reply_table_and_request_correlation_are_enforced() {
    let fixture = Fixture::new(None);
    fixture.open();
    let port = MockPeerPort::default();
    let session = peer_session_handle(open_session_request(
        &PairingId::new("pair-status").unwrap(),
        &PeerId::new("peer-status").unwrap(),
        &RemotePrincipalId::new("principal-status").unwrap(),
    ));
    let transfer_id = TransferId::new("transfer-status").unwrap();
    let request = ActivationStatusRequest {
        transfer_id: transfer_id.clone(),
        target_id: session.target_id.clone(),
        target_lineage_id: session.authority_scope.target_lineage_id.clone(),
        session,
        observed_at: TimestampMs(2_000),
    };
    *port.activation_status_reply.lock().unwrap() = Some(ActivationStatusReply {
        transfer_id: transfer_id.clone(),
        status: ActivationStatus::NotAuthorized,
        receipt: None,
        recovery_action: TransferRecoveryAction::ResolveActivationCommit,
    });
    let port = Arc::new(port);
    let integration = PeerIntegration::new(
        port.clone(),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        PairingId::new("pair-status").unwrap(),
        PeerId::new("peer-status").unwrap(),
        Arc::new(CountingAuditHook::default()),
    );
    assert!(matches!(
        integration.get_activation_status(&fixture.runtime, request.clone()),
        Err(PeerBridgeError::InvalidRequest)
    ));
    assert_eq!(
        port.calls.lock().unwrap().as_slice(),
        &[PeerBridgeOperation::GetActivationStatus]
    );

    *port.activation_status_reply.lock().unwrap() = Some(ActivationStatusReply {
        transfer_id: transfer_id.clone(),
        status: ActivationStatus::NotAuthorized,
        receipt: None,
        recovery_action: TransferRecoveryAction::ResumeSourceSeal,
    });
    assert!(
        integration
            .get_activation_status(&fixture.runtime, request.clone())
            .is_ok()
    );

    *port.activation_status_reply.lock().unwrap() = Some(ActivationStatusReply {
        transfer_id: TransferId::new("different-transfer").unwrap(),
        status: ActivationStatus::NotAuthorized,
        receipt: None,
        recovery_action: TransferRecoveryAction::ResumeSourceSeal,
    });
    assert!(matches!(
        integration.get_activation_status(&fixture.runtime, request),
        Err(PeerBridgeError::InvalidRequest)
    ));
}

#[test]
fn target_results_retain_full_shared_delivery_and_timestamp_semantics() {
    let lease = remote_lease();
    let result = TargetOperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        authority_scope: lease.authority_scope.clone(),
        session_id: lease.target_session_id.clone(),
        claim_id: lease.claim_id.clone(),
        claim_epoch: lease.claim_epoch,
        fence_epoch: lease.fence_epoch,
        actor_id: ActorId::new("target-actor").unwrap(),
        operation_id: OperationId::new("00000000-0000-4000-8000-000000000029").unwrap(),
        state: OperationState::OutcomeUnknown,
        outcome: OperationOutcome::Unknown,
        was_dispatched: WasDispatched::True,
        effect_confirmation: EffectConfirmation::Unknown,
        delivery_disposition: DeliveryDisposition::DeliveryUncertain,
        lease_invalidated: true,
        error: Some(ErrorCode::OutcomeUnknown),
        evidence: None,
        accepted_at: TimestampMs(1_000),
        dispatched_at: Some(TimestampMs(1_100)),
        finished_at: Some(TimestampMs(1_200)),
        reconciled_at: Some(TimestampMs(1_300)),
    };
    assert!(result.validate().is_ok());
    assert!(
        TargetOperationResult {
            dispatched_at: None,
            ..result
        }
        .validate()
        .is_err()
    );
}

#[test]
fn frozen_wp1_activation_and_fence_rules_are_consumed_without_reimplementation() {
    let integration = include_str!("peer_integration.rs");
    assert!(integration.contains("validate_peer_request(request)"));
    assert!(integration.contains("reply.validate().map_err(Self::contract_error)"));
    let frozen_peer = include_str!("../../../mgo-core/src/peer_ports.rs");
    assert!(frozen_peer.contains("request.observed_at < request.lease.issued_at"));
    assert!(frozen_peer.contains("request.receipt.activated_at < authorization.issued_at"));
    assert!(frozen_peer.contains("authorization.expires_at <= request.receipt.activated_at"));
    let frozen_target = include_str!("../../../mgo-core/src/phase1/target.rs");
    assert!(frozen_target.contains("TargetAction::EmergencyFence"));
    assert!(frozen_target.contains("self.emergency_only"));
}

#[test]
fn static_contract_keeps_peer_state_machine_out_of_production_wp3() {
    let production = [
        include_str!("claim.rs"),
        include_str!("runtime.rs"),
        include_str!("security.rs"),
        include_str!("human.rs"),
        include_str!("audit.rs"),
        include_str!("peer_integration.rs"),
    ]
    .join("\n");
    for forbidden in [
        "impl PeerBridgePort for",
        "trait PeerBridgePort",
        "struct PairingValidator",
        "struct RemoteTransport",
        "struct RemoteSession",
        "struct RemoteLease",
        "struct EndpointLifecycle",
        "TcpListener",
        "UdpSocket",
        "tokio::net",
        "quinn",
        "pairing_state",
        "remote_session_state",
        "remote_lease_state",
        "endpoint_lifecycle_state",
    ] {
        assert!(
            !production.contains(forbidden),
            "WP3 production code must not own {forbidden}"
        );
    }
    let integration = include_str!("peer_integration.rs")
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    for method in [
        "pair",
        "authenticate",
        "negotiate",
        "open_session",
        "renew_session",
        "fence_session",
        "revoke_pairing",
        "close_session",
        "map_remote_principal",
        "authorize_remote_request",
        "reconcile_remote_state",
        "issue_remote_lease",
        "renew_remote_lease",
        "fence_remote_lease",
        "revoke_remote_lease",
        "transfer_manifest",
        "authorize_activation",
        "commit_activation",
        "get_activation_status",
        "mark_destination_ready",
        "abort_transfer",
    ] {
        assert!(
            integration.contains(&format!("self.port.{method}")),
            "missing delegation for {method}"
        );
    }
}

#[test]
fn canonical_secret_proof_api_is_consumed_without_leaking_debug() {
    let proof = SecretProof::new(b"mock-secret-proof".to_vec());
    assert_eq!(proof.expose_to_authenticated_peer(), b"mock-secret-proof");
    assert_eq!(format!("{proof:?}"), "[redacted]");

    let fixture = Fixture::new(None);
    fixture.open();
    let pairing_id = PairingId::new("pair-secret-proof").unwrap();
    let peer_id = PeerId::new("peer-secret-proof").unwrap();
    let integration = PeerIntegration::new(
        Arc::new(MockPeerPort::default()),
        Arc::new(MockCredentials),
        Arc::new(MockEndpointPolicy::default()),
        pairing_id.clone(),
        peer_id.clone(),
        Arc::new(CountingAuditHook::default()),
    );
    let paired = integration
        .pair(
            &fixture.runtime,
            PairRequest {
                pairing_id: pairing_id.clone(),
                local_peer_id: peer_id,
                remote_peer_id: PeerId::new("remote-secret-proof").unwrap(),
                requested_at: TimestampMs(1_000),
                proof,
            },
        )
        .unwrap();
    assert_eq!(paired, pairing_id);
}

#[test]
fn canonical_source_snapshots_are_pinned() {
    assert_eq!(
        super::snapshots::PEER_PORTS_SHA256,
        "dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4"
    );
    assert_eq!(super::snapshots::WP1_SNAPSHOTS.len(), 17);
    assert_eq!(super::snapshots::WP4B_SNAPSHOTS.len(), 2);
    assert_eq!(PeerBridgeOperation::ALL.len(), 21);
    assert_eq!(PeerBridgeError::ALL.len(), 12);
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn canonical_sha256_vectors_are_stable() {
    assert_eq!(
        hex(&super::claim::sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(&super::claim::sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let fixture = Fixture::new(None);
    let session = fixture.open();
    let request = envelope(
        &session,
        "00000000-0000-4000-8000-000000000001",
        "idem-1",
        2_000,
    );
    let hash = super::claim::canonical_hash(&request).unwrap();
    assert_eq!(
        hex(hash.as_bytes()),
        "b1e384531c0fe79d12aee46b9e474bc73dfe8453d12f7b442ac868305e40f430"
    );

    // Session/claim/fence/request routing and the absolute deadline are excluded
    // from the canonical fingerprint; execution constraints remain included.
    let mut retry = request.clone();
    retry.operation_id = OperationId::new("00000000-0000-4000-8000-000000000002").unwrap();
    retry.session_id = SessionId::new("session-retry").unwrap();
    retry.claim_id = ClaimId::new("claim-retry").unwrap();
    retry.claim_epoch = ClaimEpoch::new(99);
    retry.fence_epoch = FenceEpoch::new(99);
    retry.deadline.millis = MonotonicMillis(9_000);
    retry.request_id = RequestId::new("request-retry").unwrap();
    retry.correlation_id = CorrelationId::new("correlation-retry").unwrap();
    assert_eq!(super::claim::canonical_hash(&retry).unwrap(), hash);

    retry.timeout_ms += 1;
    assert_ne!(super::claim::canonical_hash(&retry).unwrap(), hash);
}

/// The lease declares a heartbeat interval but the phone lane had no renewal
/// implementation, so a claim silently expired 13 s after it was granted and
/// every later takeover failed. Renewal extends the same lease only.
#[test]
fn lease_renewal_extends_the_same_lease_without_changing_claim_or_fence_epoch() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    // 14 s is past the 13 s dispatch-safe point of the original 15 s lease.
    let renewed = authority
        .renew_lease(&device(), &lease, MonotonicMillis(14_000))
        .unwrap();
    assert_eq!(renewed.scope.claim_epoch, lease.scope.claim_epoch);
    assert_eq!(renewed.scope.claim_id, lease.scope.claim_id);
    assert_eq!(
        renewed.scope.daemon_instance_id,
        lease.scope.daemon_instance_id
    );
    assert_eq!(renewed.scope.os_user_id, lease.scope.os_user_id);
    assert_eq!(renewed.scope.os_session_id, lease.scope.os_session_id);
    assert_eq!(renewed.issued_at, MonotonicMillis(14_000));
    assert_eq!(renewed.expires_at, MonotonicMillis(29_000));
    // The lifetime stays exactly `expiry_ms`; it never grows.
    assert_eq!(renewed.expires_at.0 - renewed.issued_at.0, 15_000);
    assert_eq!(lease.expires_at.0 - lease.issued_at.0, 15_000);
    // The renewed lease is still the current claim.
    let session_id = SessionId::new("session-1").unwrap();
    authority
        .validate_current(&renewed, &session_id, MonotonicMillis(14_000))
        .unwrap();
    // The durable ledger carries the renewed lease.
    let durable = storage.load().unwrap();
    let stored = durable.claims.get(&device()).unwrap();
    assert_eq!(stored.lease.expires_at, renewed.expires_at);
    assert_eq!(stored.lease.scope.claim_epoch, lease.scope.claim_epoch);
    assert_eq!(stored.fence_epoch, FenceEpoch::new(1));
}

/// A renewal must never be able to resurrect a lease that already expired.
#[test]
fn lease_renewal_refuses_an_expired_lease() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    // 15_010 ms is exactly the lease expiry (issued at 10 ms plus 15 s).
    assert_eq!(
        authority
            .renew_lease(&device(), &lease, MonotonicMillis(15_010))
            .unwrap_err()
            .code,
        ErrorCode::StaleClaim
    );
    // One millisecond before the expiry the lease may still be renewed.
    assert!(
        authority
            .renew_lease(&device(), &lease, MonotonicMillis(15_009))
            .is_ok()
    );
    // The refused renewal changed nothing before the successful one.
    let lease = authority.claim_for(&device()).unwrap();
    assert_eq!(lease.issued_at, MonotonicMillis(15_009));
    assert_eq!(lease.expires_at, MonotonicMillis(30_009));
}

/// Renewal is refused while the authority is in outage or recovery, so a
/// missing peer can never be papered over by a renewal.
#[test]
fn lease_renewal_refuses_during_outage_and_recovery() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    authority.begin_outage(AuthorityHealth::OwnershipUncertain);
    assert_eq!(
        authority
            .renew_lease(&device(), &lease, MonotonicMillis(12_000))
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
    authority.begin_recovery();
    assert_eq!(
        authority
            .renew_lease(&device(), &lease, MonotonicMillis(12_000))
            .unwrap_err()
            .code,
        ErrorCode::OwnershipUncertain
    );
}

/// A claim held by another session is never renewed by this authority.
#[test]
fn lease_renewal_refuses_a_claim_owned_by_another_session() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    // A competing session cannot take the claim while it is active.
    assert_eq!(
        authority
            .request_claim(claim_request("session-2", "login-2", 20))
            .unwrap_err()
            .code,
        ErrorCode::DeviceClaimed
    );
    // The original lease is still the one that can be renewed.
    let renewed = authority
        .renew_lease(&device(), &lease, MonotonicMillis(12_000))
        .unwrap();
    assert_eq!(renewed.scope.claim_epoch, ClaimEpoch::new(1));
    assert_eq!(
        authority.claim_for(&device()).unwrap().scope.claim_epoch,
        ClaimEpoch::new(1)
    );
}

/// A revoked or handed-off claim is never renewed.
#[test]
fn lease_renewal_refuses_a_revoked_claim() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    authority.revoke(&lease.scope.device_id).unwrap();
    // A revoked lease is no longer the active lease, so the renewal is refused
    // with the same `stale_claim` the contract reports for a revoked claim.
    assert_eq!(
        authority
            .renew_lease(&device(), &lease, MonotonicMillis(12_000))
            .unwrap_err()
            .code,
        ErrorCode::StaleClaim
    );
}

/// The takeover route must remain reachable past the 13 s dispatch-safe point
/// of the original lease, with the same tap/swipe/release scope. Before the
/// lease renewal existed, every takeover after 13 s failed with
/// `ownership_uncertain` even though the service and the frames were alive.
#[test]
fn takeover_succeeds_past_the_original_lease_window_after_a_renewal() {
    let fixture = Fixture::new(None);
    let session = fixture.open();
    // 14 s is past the original 13 s dispatch-safe point.
    fixture
        .runtime
        .renew_claim_lease(&session.device_id, MonotonicMillis(14_000))
        .unwrap();
    let lease = fixture.authority.claim_for(&session.device_id).unwrap();
    let mut credential = human_credential(&session, &lease);
    credential.scope = HumanActionScope::new(vec![
        HumanActionKind::Tap,
        HumanActionKind::Swipe,
        HumanActionKind::Release,
    ])
    .unwrap();
    credential.expires_at = TimestampMs(30_000);
    let decision = fixture.runtime.human_takeover(
        HumanTakeoverRequest {
            actor: ActorIdentity::ai_or_untrusted_same_user(actor()),
            credential,
            requested_at: TimestampMs(14_500),
        },
        MonotonicMillis(14_500),
    );
    let mgo_core::phase1::human::HumanTakeoverDecision::Accepted { transition } = decision else {
        panic!("takeover after renewal must be accepted");
    };
    // The scope is still the limited human input scope, never a launch scope.
    assert_eq!(
        transition.grant.scope,
        HumanActionScope::new(vec![
            HumanActionKind::Tap,
            HumanActionKind::Swipe,
            HumanActionKind::Release,
        ])
        .unwrap()
    );
    assert!(
        !transition
            .grant
            .scope
            .allowed_actions
            .contains(&HumanActionKind::LaunchApp)
    );
    assert_eq!(transition.previous_fence_epoch, FenceEpoch::new(1));
    assert_eq!(transition.fence_epoch, FenceEpoch::new(2));
}

/// A renewal must never extend a lease that another session now holds, and a
/// refused renewal must leave the original lease exactly as it was.
#[test]
fn lease_renewal_refuses_a_lease_held_by_another_session() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage,
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let first = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    // Build a genuinely foreign lease: same device, different session/claim.
    let foreign = {
        let mut lease = first.clone();
        lease.scope = ClaimScope {
            device_id: device(),
            claim_id: ClaimId::new("claim-session-2").unwrap(),
            claim_epoch: first.scope.claim_epoch,
            daemon_instance_id: first.scope.daemon_instance_id.clone(),
            os_user_id: first.scope.os_user_id.clone(),
            os_session_id: OsSessionId::new("login-2").unwrap(),
            transport_generation: first.scope.transport_generation,
        };
        lease
    };
    assert_eq!(
        authority
            .renew_lease(&device(), &foreign, MonotonicMillis(12_000))
            .unwrap_err()
            .code,
        ErrorCode::StaleClaim
    );
    // The real lease is untouched by the refused renewal.
    let stored = authority.claim_for(&device()).unwrap();
    assert_eq!(stored, first);
    assert_eq!(stored.issued_at, MonotonicMillis(10));
    assert_eq!(stored.expires_at, MonotonicMillis(15_010));
}

/// A refused renewal must never change the original lease, and the renewed
/// lease must never outlive the configured `expiry_ms` window.
#[test]
fn lease_renewal_never_changes_the_original_lease_or_grows_its_lifetime() {
    let storage = Arc::new(MemoryStorage::new());
    let authority = HostClaimAuthority::new(
        storage.clone(),
        Arc::new(AllowClaimAuth),
        ClaimAuthorityConfig::default(),
    );
    let lease = authority
        .request_claim(claim_request("session-1", "login-1", 10))
        .unwrap();
    let before = lease.clone();
    // Refused: the caller's copy is stale.
    let stale = {
        let mut stale = lease.clone();
        stale.issued_at = MonotonicMillis(11_000);
        stale
    };
    assert_eq!(
        authority
            .renew_lease(&device(), &stale, MonotonicMillis(12_000))
            .unwrap_err()
            .code,
        ErrorCode::StaleClaim
    );
    assert_eq!(authority.claim_for(&device()).unwrap(), before);
    // Accepted: the lifetime stays exactly `expiry_ms` and the epochs never move.
    let renewed = authority
        .renew_lease(&device(), &lease, MonotonicMillis(12_000))
        .unwrap();
    assert_eq!(renewed.expires_at.0 - renewed.issued_at.0, 15_000);
    assert_eq!(renewed.scope.claim_epoch, before.scope.claim_epoch);
    assert_eq!(
        storage
            .load()
            .unwrap()
            .claims
            .get(&device())
            .unwrap()
            .fence_epoch,
        FenceEpoch::new(1)
    );
}
