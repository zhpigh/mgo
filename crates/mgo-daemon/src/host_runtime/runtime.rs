//! Single-owner host runtime for one target session.
//!
//! Queue admission and dispatch are serialized with fencing. Every mutation
//! revalidates the host claim, session, fence, audit admission, and cleanup state.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use mgo_core::{
    peer_ports::{
        AuthorizeRemoteReply, AuthorizeRemoteRequest, PeerAuthorityHook, PeerBridgeError,
        PeerSessionHandle, ReconcileRemoteRequest, RemotePrincipalMapping, RemotePrincipalRequest,
    },
    phase1::{
        action::{
            ActionEnvelope, ActionPayload, DispatchAcceptance, DispatchReceipt, RedactionPolicy,
            redact_action, validate_action_envelope,
        },
        audit::{
            AuditActor, AuditEvent, ClaimAuditTransition, FenceAuditTransition, FenceJournalRecord,
            FenceTrigger, HumanCredentialAuditOutcome, HumanGrantAuditOutcome,
            OperationResultSummary, SessionAuditTransition, SessionTransitionReason,
        },
        capability::CapabilitySnapshot,
        claim::{ClaimLease, ClaimState},
        domain::AuthorityScope,
        error::{ErrorCode, ProtocolError},
        human::{
            ActorClass, ActorIdentity, CredentialExpectation, EmergencyFenceDecision,
            EmergencyFenceRequest, HumanActionGrant, HumanActionRequest, HumanGrantState,
            HumanTakeoverDecision, HumanTakeoverRequest, HumanTakeoverVerifier,
            VerifiedHumanIdentity, validate_emergency_fence_decision, validate_human_action,
        },
        idempotency::{
            ClaimScopedIdempotencyAuthority, DispatchIntent, IdempotencyKeyScope,
            IdempotencyLookupOutcome, IdempotencyReservationRequest, IdempotencyReserveOutcome,
            OriginalOperationScope,
        },
        identity::{
            ActorId, BackendInstanceId, BootId, CapabilityRevision, ClaimEpoch, ClaimId, DeviceId,
            FenceEpoch, GrantId, IdempotencyKey, MonotonicMillis, OperationId, PairingId, PeerId,
            RemotePrincipalId, SessionGeneration, SessionId, TimestampMs,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        session::{DeviceSession, DeviceSessionState, advance_fence},
        target::TargetClaimScope,
        version::ProtocolVersion,
    },
};

use super::{
    audit::{
        AuditContext, AuditService, AuditSink, FenceJournal, PendingFenceEvidence,
        PendingHumanGrantAudit,
    },
    claim::{AuthorityHealth, ClaimLedgerStorage, ClaimRequest, HostClaimAuthority},
    human,
    security::RemotePrincipalAuthenticator,
};

#[derive(Debug, Clone)]
pub struct AdapterDispatch {
    pub receipt: DispatchReceipt,
    pub result: OperationResult,
}

/// WP1's human request intentionally has no operation identity. The host
/// supplies it at this boundary so admission, dispatch, audit, and reconciliation
/// share one durable identity.
#[derive(Debug, Clone)]
pub struct HumanActionSubmission {
    pub operation_id: OperationId,
    pub idempotency_key: IdempotencyKey,
    pub request: HumanActionRequest,
}

/// Cleanup-only identity issued exclusively from durable claim authority after
/// restart. It deliberately cannot authorize AI or human input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryBinding {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
}

/// Input adapter boundary. Implementations own only backend I/O, never claims,
/// session/fence epochs, idempotency, human authority, or peer state machines.
pub trait InputAdapter: Send + Sync {
    /// Adopt a runtime-issued ready session without advancing its fence. The
    /// default preserves compatibility with adapters that need no extra binding.
    fn bind_session(&self, _session: &DeviceSession) -> Result<(), ErrorCode> {
        Ok(())
    }

    /// Install cleanup-only identity during fresh-process recovery. Default
    /// adapters continue to accept the existing cancellation tuple.
    fn bind_recovery(&self, _binding: &RecoveryBinding) -> Result<(), ErrorCode> {
        Ok(())
    }

    /// Clear platform-local transient human state after the runtime revokes a
    /// grant. This never advances a fence or grants authority; the default is a
    /// no-op for adapters without such state.
    fn release_human_grant(
        &self,
        _session: &DeviceSession,
        _grant_id: &GrantId,
    ) -> Result<(), ErrorCode> {
        Ok(())
    }

    /// Optional launch capability. The default fails closed so existing
    /// adapters cannot accidentally acquire package-launch authority.
    fn supports_launch(&self) -> bool {
        false
    }
    fn dispatch_launch(
        &self,
        _envelope: &ActionEnvelope,
        _at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        Err(ErrorCode::UnsupportedCapability)
    }
    fn dispatch(
        &self,
        envelope: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode>;
    fn dispatch_human(
        &self,
        session: &DeviceSession,
        submission: &HumanActionSubmission,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode>;
    fn cancel_and_confirm(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode>;
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub authority_scope: AuthorityScope,
    pub daemon_boot_id: BootId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionOutcome {
    Admitted { operation_id: OperationId },
    DuplicateInProgress { operation_id: OperationId },
    DuplicateTerminal { result: Box<OperationResult> },
}

struct FenceCommit<'a> {
    device_id: &'a DeviceId,
    session_id: &'a SessionId,
    claim_id: &'a mgo_core::phase1::identity::ClaimId,
    claim_epoch: ClaimEpoch,
    actor: &'a ActorIdentity,
    trigger: FenceTrigger,
    at: TimestampMs,
    now: MonotonicMillis,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceSummary {
    pub previous_fence_epoch: FenceEpoch,
    pub fence_epoch: FenceEpoch,
    pub queued_ai_removed: u64,
    pub cancellation_requested: bool,
    pub committed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceAttempt {
    pub summary: FenceSummary,
    pub error: Option<ErrorCode>,
}

#[derive(Debug, Clone)]
struct QueuedAction {
    envelope: ActionEnvelope,
    key_scope: IdempotencyKeyScope,
    accepted_at: TimestampMs,
}

/// Host-side guard while the shared peer port attests a prospective session.
/// The port still owns the remote session identifier and fence assignment.
#[derive(Clone)]
struct PendingPeerOpen {
    nonce: u64,
    pairing_id: PairingId,
    peer_id: PeerId,
    remote_principal_id: RemotePrincipalId,
    session_generation: SessionGeneration,
    attested: bool,
}

impl PendingPeerOpen {
    fn matches(&self, session: &PeerSessionHandle) -> bool {
        self.pairing_id == session.pairing_id
            && self.peer_id == session.peer_id
            && self.remote_principal_id == session.remote_principal_id
            && self.session_generation == session.session_generation
    }
}

struct RuntimeInner {
    session: Option<DeviceSession>,
    lease: Option<ClaimLease>,
    queue: VecDeque<QueuedAction>,
    grants: BTreeMap<GrantId, HumanActionGrant>,
    cleanup_confirmed: bool,
    audit_blocked: bool,
    pending_fence: Option<PendingFenceEvidence>,
    peer_session: Option<PeerSessionHandle>,
    peer_open: Option<PendingPeerOpen>,
    next_peer_open: u64,
    last_now: MonotonicMillis,
    next_grant: u64,
}

/// The production application creates exactly one instance per target session.
pub struct SessionRuntime<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> {
    config: RuntimeConfig,
    authority: Arc<HostClaimAuthority<S>>,
    audit: Arc<AuditService<A, J>>,
    adapter: Arc<dyn InputAdapter>,
    verifier: Arc<dyn HumanTakeoverVerifier>,
    remote_principals: Arc<dyn RemotePrincipalAuthenticator>,
    /// Re-reads the host clock after the human presence gate returns.
    ///
    /// The presence gate blocks for up to eight seconds while the owner's
    /// fingerprint is being collected. A claim lease that is renewed during
    /// that window slides its own `issued_at` forward, so the timestamp the
    /// request was issued with no longer describes the current lease. The
    /// takeover path therefore needs the *current* time once the gate is
    /// through, not the time the request was minted.
    ///
    /// This is a separate seam rather than a `RuntimeConfig` field so the
    /// frozen backend crates keep constructing `RuntimeConfig` unchanged. When
    /// it is unset the takeover path validates against exactly the
    /// caller-supplied `now`, reproducing the previous behaviour bit for bit,
    /// which is what the deterministic tests rely on.
    ///
    /// The seam only ever moves the validation point *forward*. It never
    /// moves it backwards, so it cannot make an expired lease look live, and
    /// it does not touch the expiry comparison itself.
    post_gate_now: Mutex<Option<Arc<dyn Fn() -> MonotonicMillis + Send + Sync>>>,
    inner: Mutex<RuntimeInner>,
}

impl<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> SessionRuntime<S, A, J> {
    pub fn new(
        config: RuntimeConfig,
        authority: Arc<HostClaimAuthority<S>>,
        audit: Arc<AuditService<A, J>>,
        adapter: Arc<dyn InputAdapter>,
        verifier: Arc<dyn HumanTakeoverVerifier>,
        remote_principals: Arc<dyn RemotePrincipalAuthenticator>,
    ) -> Result<Self, ProtocolError> {
        config
            .authority_scope
            .validate()
            .map_err(ProtocolError::from)?;
        Ok(Self {
            config,
            authority,
            audit,
            adapter,
            verifier,
            remote_principals,
            post_gate_now: Mutex::new(None),
            inner: Mutex::new(RuntimeInner {
                session: None,
                lease: None,
                queue: VecDeque::new(),
                grants: BTreeMap::new(),
                cleanup_confirmed: false,
                audit_blocked: false,
                pending_fence: None,
                peer_session: None,
                peer_open: None,
                next_peer_open: 1,
                last_now: MonotonicMillis(0),
                next_grant: 1,
            }),
        })
    }

    /// Install the clock the takeover path re-reads once the presence gate
    /// returns.
    ///
    /// The seam exists because the human presence gate blocks for up to eight
    /// seconds. A lease renewed during that window slides its own `issued_at`
    /// forward, so the timestamp carried by the request no longer describes
    /// the lease that is being validated. Re-reading the clock after the gate
    /// makes the validation describe the lease as it is *now*.
    ///
    /// The injected clock only supplies the later of two times; it can never
    /// make the validation point earlier than the caller's `now`. That keeps
    /// the change one-directional: an expired lease stays expired, and a
    /// lease that has passed its expiry is still refused.
    pub fn set_post_gate_clock(&self, clock: Arc<dyn Fn() -> MonotonicMillis + Send + Sync>) {
        *self.post_gate_now.lock().unwrap() = Some(clock);
    }

    pub fn open_claimed_session(
        &self,
        request: ClaimRequest,
        session_generation: SessionGeneration,
        capability_revision: CapabilityRevision,
        created_at: TimestampMs,
    ) -> Result<DeviceSession, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .session
            .as_ref()
            .is_some_and(|current| current.state != DeviceSessionState::Closed)
        {
            return Err(ProtocolError::new(ErrorCode::DeviceClaimed));
        }
        let lease = self
            .authority
            .request_claim(request.clone())
            .map_err(|failure| {
                let mut error = ProtocolError::new(failure.code);
                error.owner_class = failure.owner_class;
                error.device_id = Some(request.device_id.clone());
                error
            })?;
        let session = DeviceSession {
            session_id: request.session_id.clone(),
            device_id: request.device_id.clone(),
            daemon_boot_id: self.config.daemon_boot_id.clone(),
            backend_instance_id: self.config.backend_instance_id.clone(),
            claim_id: lease.scope.claim_id.clone(),
            claim_epoch: lease.scope.claim_epoch,
            session_generation,
            protocol_version: self.config.protocol_version,
            capabilities: CapabilitySnapshot {
                device_id: request.device_id.clone(),
                session_id: request.session_id.clone(),
                revision: capability_revision,
                records: BTreeMap::new(),
            },
            fence_epoch: request.fence_epoch,
            created_at,
            last_seen_at: created_at,
            state: DeviceSessionState::Ready,
        };
        if let Err(error) = self.adapter.bind_session(&session) {
            inner.session = Some(DeviceSession {
                state: DeviceSessionState::Fenced,
                ..session.clone()
            });
            inner.cleanup_confirmed = false;
            drop(inner);
            let _ = self.adapter.cancel_and_confirm(
                &session.device_id,
                &session.session_id,
                session.fence_epoch,
            );
            self.authority
                .begin_outage(AuthorityHealth::OwnershipUncertain);
            return Err(ProtocolError::new(error));
        }
        inner.session = Some(session.clone());
        inner.lease = Some(lease.clone());
        inner.last_now = request.now;
        inner.cleanup_confirmed = true;
        inner.audit_blocked = false;
        inner.pending_fence = None;
        inner.peer_session = None;
        inner.peer_open = None;
        let actor = AuditActor {
            actor_id: Some(request.actor_id.clone()),
            actor_class: ActorClass::AiOrUntrustedSameUser,
        };
        let context = audit_context(actor, &session, None, None);
        let claim_event = AuditEvent::ClaimChanged {
            transition: ClaimAuditTransition {
                claim_id: lease.scope.claim_id.clone(),
                claim_epoch: lease.scope.claim_epoch,
                from: ClaimState::Reserved,
                to: ClaimState::Granted,
                reason: None,
            },
        };
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed
            || self
                .audit
                .record(context.clone(), claim_event, created_at)
                .is_err()
            || self
                .audit
                .record(
                    context,
                    AuditEvent::SessionChanged {
                        transition: SessionAuditTransition {
                            from: DeviceSessionState::Starting,
                            to: DeviceSessionState::Ready,
                            reason: SessionTransitionReason::ClaimGranted,
                        },
                    },
                    created_at,
                )
                .is_err()
        {
            inner.audit_blocked = true;
            inner.session.as_mut().unwrap().state = DeviceSessionState::Fenced;
            inner.cleanup_confirmed = false;
            drop(inner);
            let _ = self.adapter.cancel_and_confirm(
                &session.device_id,
                &session.session_id,
                session.fence_epoch,
            );
            self.authority
                .begin_outage(AuthorityHealth::OwnershipUncertain);
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        Ok(session)
    }

    /// Immutable target authority scope used to validate additive daemon-local
    /// request conversion without creating a second scope owner.
    pub fn authority_scope(&self) -> &AuthorityScope {
        &self.config.authority_scope
    }

    pub fn session(&self) -> Option<DeviceSession> {
        self.inner.lock().unwrap().session.clone()
    }

    /// The heartbeat interval the active claim lease declares.
    ///
    /// The lease states its own renewal cadence, so a caller that keeps a
    /// session alive renews on the lease's schedule rather than on a cadence
    /// of its own. There is no lease yet before the first claim, so `None` is
    /// returned then.
    pub fn claim_heartbeat_interval(&self) -> Option<std::time::Duration> {
        let inner = self.inner.lock().unwrap();
        let lease = inner.lease.as_ref()?;
        Some(std::time::Duration::from_millis(
            lease.heartbeat_interval_ms,
        ))
    }

    /// The active claim lease for `device_id`, as the runtime holds it.
    ///
    /// This is the runtime's own copy of the one lease the authority owns. It
    /// is a read of existing state; it creates no claim, fence or grant.
    pub fn lease_for(&self, device_id: &DeviceId) -> Option<ClaimLease> {
        let inner = self.inner.lock().unwrap();
        let lease = inner.lease.as_ref()?;
        if lease.scope.device_id != *device_id {
            return None;
        }
        Some(lease.clone())
    }

    /// Put the claim authority into an outage.
    ///
    /// The authority stops accepting claim work, and every active claim
    /// becomes uncertain. It is the runtime's own authority state, not a
    /// second one: the runtime forwards to the single authority it holds.
    pub fn begin_authority_outage(&self, health: AuthorityHealth) {
        self.authority.begin_outage(health);
    }

    /// Revoke the active claim for `device_id`.
    ///
    /// The authority owns the claim; this forwards to the single authority the
    /// runtime holds. A revoked claim is no longer `Granted`, so a renewal of
    /// it is refused.
    pub fn revoke_claim(&self, device_id: &DeviceId) -> Result<(), ProtocolError> {
        self.authority.revoke(device_id)
    }

    /// Renew the active claim lease for `device_id`.
    ///
    /// The authority owns the lease; this only keeps the runtime's copy of the
    /// same lease in step with the renewed one. It creates no claim, fence or
    /// grant, and never changes `claim_epoch` or `fence_epoch`. A refused
    /// renewal leaves the existing lease untouched and keeps the original
    /// error semantics.
    pub fn renew_claim_lease(
        &self,
        device_id: &DeviceId,
        now: MonotonicMillis,
    ) -> Result<(), ProtocolError> {
        // The runtime lock is held across the authority renewal so the
        // runtime's copy of the lease and the authority's copy can never
        // disagree: a concurrent renewal would otherwise observe the
        // authority's already-renewed lease, be refused as a stale copy, and
        // leave the runtime holding the old one. The lock order
        // runtime-then-authority is the one the rest of the runtime uses.
        let mut inner = self.inner.lock().unwrap();
        let Some(expected) = inner.lease.clone() else {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        };
        if expected.scope.device_id != *device_id {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        let renewed = self.authority.renew_lease(device_id, &expected, now)?;
        let Some(lease) = inner.lease.as_mut() else {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        };
        *lease = renewed;
        Ok(())
    }

    pub fn human_grant(&self, grant_id: &GrantId) -> Option<HumanActionGrant> {
        self.inner.lock().unwrap().grants.get(grant_id).cloned()
    }

    pub fn queued_actions(&self) -> usize {
        self.inner.lock().unwrap().queue.len()
    }

    /// Whether an active human grant currently excludes AI work.
    ///
    /// This is the same exclusivity rule `submit_ai` applies, exposed so a
    /// caller can refuse AI work *before* it asks the owner for a second
    /// biometric confirmation. Asking the owner to approve a launch that the
    /// runtime is going to refuse anyway spends the owner's fingerprint for
    /// nothing.
    ///
    /// The check reads the same grant table and the same expiry comparison
    /// `submit_ai` uses, so a caller that consults it and then calls
    /// `submit_ai` cannot see a different answer: the grant is still checked
    /// again at admission. A race between the two reads can only make the
    /// second check stricter, never looser.
    pub fn ai_excluded_by_human_grant(&self, at: TimestampMs) -> bool {
        let inner = self.inner.lock().unwrap();
        inner
            .grants
            .values()
            .any(|grant| grant.state == HumanGrantState::Active && at < grant.expires_at)
    }

    pub fn submit_ai(
        &self,
        envelope: ActionEnvelope,
        now: MonotonicMillis,
        at: TimestampMs,
    ) -> Result<AdmissionOutcome, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if now < inner.last_now {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        inner.last_now = now;
        let session = inner
            .session
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleSession))?;
        let lease = inner
            .lease
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        if !inner.cleanup_confirmed {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if inner.audit_blocked {
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if inner
            .grants
            .values()
            .any(|grant| grant.state == HumanGrantState::Active && at < grant.expires_at)
        {
            return Err(ProtocolError::new(ErrorCode::HumanActionNotAuthorized));
        }
        validate_action_envelope(&envelope, session, now)
            .map_err(|error| ProtocolError::new(error.into()))?;
        self.authority
            .validate_current(lease, &session.session_id, now)?;
        if matches!(envelope.action, ActionPayload::LaunchApp { .. })
            && (!self.adapter.supports_launch()
                || envelope.authority_scope != self.config.authority_scope)
        {
            return Err(ProtocolError::new(ErrorCode::UnsupportedCapability));
        }
        let idempotency_key = envelope
            .idempotency_key
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidRequest))?;
        let handle =
            self.authority
                .authenticated_handle(&session.device_id, &session.session_id, now)?;
        let original_scope = OriginalOperationScope {
            authority: self.authority_scope_for(&session.device_id),
            actor_id: envelope.actor.actor_id.clone(),
            claim_scope: Some(lease.scope.clone()),
            claim_id: lease.scope.claim_id.clone(),
            session_id: session.session_id.clone(),
            session_generation: session.session_generation,
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
        };
        let request = IdempotencyReservationRequest {
            device_id: Some(envelope.device_id.clone()),
            actor_id: envelope.actor.actor_id.clone(),
            original_scope,
            idempotency_key: idempotency_key.clone(),
            canonical_hash: super::claim::canonical_hash(&envelope)?,
            operation_id: envelope.operation_id.clone(),
            requested_at: at,
        };
        let key_scope = request.key_scope().map_err(ProtocolError::from)?;
        let reserve = self
            .authority
            .reserve(&handle, &request, at)
            .map_err(ProtocolError::from)?;
        let outcome = match reserve {
            IdempotencyReserveOutcome::Conflict { .. } => {
                return Err(ProtocolError::new(ErrorCode::IdempotencyConflict));
            }
            IdempotencyReserveOutcome::DuplicateTerminal { result, .. } => {
                return Ok(AdmissionOutcome::DuplicateTerminal {
                    result: Box::new(result),
                });
            }
            IdempotencyReserveOutcome::Reserved { .. } => AdmissionOutcome::Admitted {
                operation_id: envelope.operation_id.clone(),
            },
            IdempotencyReserveOutcome::DuplicateInProgress { record } => {
                if record.dispatch_intent != DispatchIntent::NotRecorded {
                    return Err(ProtocolError::new(ErrorCode::OutcomeUnknown));
                }
                // The first admission already owns this durable key. Never
                // audit or enqueue the same action twice while it is pending.
                return Ok(AdmissionOutcome::DuplicateInProgress {
                    operation_id: record.operation_id,
                });
            }
        };
        let audit_context = audit_context(
            audit_actor(&envelope.actor),
            session,
            Some(envelope.operation_id.clone()),
            None,
        );
        if self
            .audit
            .record(
                audit_context,
                AuditEvent::ActionAdmitted {
                    operation_id: envelope.operation_id.clone(),
                    action: redact_action(&envelope.action, &RedactionPolicy::default()),
                },
                at,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            // No dispatch intent exists, so reconciliation can durably mark
            // this admission fenced/not-dispatched instead of leaving a key
            // permanently stuck in progress after an audit failure.
            self.authority
                .reconcile(&handle, &key_scope, at)
                .map_err(ProtocolError::from)?;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        inner.queue.push_back(QueuedAction {
            envelope,
            key_scope,
            accepted_at: at,
        });
        Ok(outcome)
    }

    /// Dispatch at most one admitted action. The dispatch-intent ledger write is
    /// durable before adapter invocation; uncertainty is never retried blindly.
    pub fn dispatch_next(
        &self,
        now: MonotonicMillis,
        at: TimestampMs,
    ) -> Result<Option<OperationResult>, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if now < inner.last_now {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        inner.last_now = now;
        if !inner.cleanup_confirmed {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if inner.audit_blocked {
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        let Some(queued) = inner.queue.front().cloned() else {
            return Ok(None);
        };
        let session = inner
            .session
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleSession))?
            .clone();
        let lease = inner
            .lease
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?
            .clone();
        let handle =
            self.authority
                .authenticated_handle(&session.device_id, &session.session_id, now)?;
        if inner
            .grants
            .values()
            .any(|grant| grant.state == HumanGrantState::Active && at < grant.expires_at)
        {
            for queued in &inner.queue {
                self.authority
                    .reconcile(&handle, &queued.key_scope, at)
                    .map_err(ProtocolError::from)?;
            }
            inner.queue.clear();
            return Err(ProtocolError::new(ErrorCode::HumanActionNotAuthorized));
        }
        if let Err(error) = validate_action_envelope(&queued.envelope, &session, now) {
            inner.queue.pop_front();
            // Validation failed before any dispatch intent was recorded. Make
            // the retained key terminal so a later retry cannot redispatch it.
            self.authority
                .reconcile(&handle, &queued.key_scope, at)
                .map_err(ProtocolError::from)?;
            return Err(ProtocolError::new(error.into()));
        }
        self.authority
            .validate_current(&lease, &session.session_id, now)?;
        self.authority
            .record_dispatch_intent(&handle, &queued.key_scope, &queued.envelope.operation_id)
            .map_err(ProtocolError::from)?;
        inner.queue.pop_front();

        let dispatch = if matches!(queued.envelope.action, ActionPayload::LaunchApp { .. }) {
            self.adapter.dispatch_launch(&queued.envelope, at)
        } else {
            self.adapter.dispatch(&queued.envelope, at)
        };
        let dispatch = match dispatch {
            Ok(mut dispatch) => {
                // `accepted_at` is the immutable authority admission time, not
                // the later adapter invocation time retained by WP1's ledger.
                dispatch.result.accepted_at = queued.accepted_at;
                dispatch
            }
            Err(_) => {
                let unknown = self.record_unknown_outcome(
                    &handle,
                    &queued.key_scope,
                    &queued.envelope.operation_id,
                    at,
                );
                let summary = match &unknown {
                    Ok(result) => OperationResultSummary::from(result),
                    Err(_) => unknown_result_summary(),
                };
                let event_context = audit_context(
                    audit_actor(&queued.envelope.actor),
                    &session,
                    Some(queued.envelope.operation_id.clone()),
                    None,
                );
                if self
                    .audit_dispatch_and_summary(
                        event_context,
                        &queued.envelope.operation_id,
                        summary,
                        at,
                    )
                    .is_err()
                {
                    inner.audit_blocked = true;
                    return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
                }
                // Preserve a ledger failure after making a best-effort audit
                // record of the uncertain dispatch.
                unknown?;
                return Err(ProtocolError::new(ErrorCode::OutcomeUnknown));
            }
        };
        if dispatch
            .receipt
            .validate_against_result(&dispatch.result)
            .is_err()
            || dispatch.result.operation_id != queued.envelope.operation_id
            || dispatch.result.device_id != queued.envelope.device_id
            || dispatch.result.session_id != queued.envelope.session_id
            || dispatch.result.claim_id != queued.envelope.claim_id
            || dispatch.result.claim_epoch != queued.envelope.claim_epoch
            || dispatch.result.fence_epoch != queued.envelope.fence_epoch
            || dispatch.result.actor_id != queued.envelope.actor.actor_id
        {
            let unknown = self.record_unknown_outcome(
                &handle,
                &queued.key_scope,
                &queued.envelope.operation_id,
                at,
            );
            let summary = match &unknown {
                Ok(result) => OperationResultSummary::from(result),
                Err(_) => unknown_result_summary(),
            };
            let event_context = audit_context(
                audit_actor(&queued.envelope.actor),
                &session,
                Some(queued.envelope.operation_id.clone()),
                None,
            );
            if self
                .audit_dispatch_and_summary(
                    event_context,
                    &queued.envelope.operation_id,
                    summary,
                    at,
                )
                .is_err()
            {
                inner.audit_blocked = true;
                return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
            }
            unknown?;
            return Err(ProtocolError::new(ErrorCode::InternalError));
        }
        let ledger_result = self
            .authority
            .record_backend_receipt(
                &handle,
                &queued.key_scope,
                &queued.envelope.operation_id,
                dispatch.receipt.clone(),
            )
            .and_then(|_| {
                self.authority.complete(
                    &handle,
                    &queued.key_scope,
                    &queued.envelope.operation_id,
                    dispatch.result.clone(),
                )
            });
        let event_context = audit_context(
            audit_actor(&queued.envelope.actor),
            &session,
            Some(queued.envelope.operation_id.clone()),
            None,
        );
        if self
            .audit_dispatch_and_result(
                event_context,
                &queued.envelope.operation_id,
                &dispatch.result,
                at,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        let record = ledger_result.map_err(ProtocolError::from)?;
        if record.state != mgo_core::phase1::idempotency::IdempotencyRecordState::Terminal {
            return Err(ProtocolError::new(ErrorCode::InternalError));
        }
        Ok(Some(dispatch.result))
    }

    pub fn human_takeover(
        &self,
        request: HumanTakeoverRequest,
        now: MonotonicMillis,
    ) -> HumanTakeoverDecision {
        let credential_id = request.credential.credential_id.clone();
        if self.audit.admission(true, true) == mgo_core::phase1::audit::AuditAdmission::Denied {
            return human::rejected_decision(
                ErrorCode::FenceJournalUnavailable,
                Some(credential_id),
            );
        }
        // Takeover must issue a grant and correlated credential/grant audit
        // events, so a known main-audit outage rejects before consuming the
        // one-time credential. Emergency fencing remains journal-only.
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed {
            return human::rejected_decision(ErrorCode::AuditUnavailable, Some(credential_id));
        }
        let (session, lease) = {
            let inner = self.inner.lock().unwrap();
            if now < inner.last_now {
                return human::rejected_decision(ErrorCode::InvalidRequest, Some(credential_id));
            }
            // A prior main-audit failure is sticky until explicit recovery.
            // Human takeover must not consume a credential and then bypass that
            // fail-closed state merely because the sink has recovered.
            if inner.audit_blocked {
                return human::rejected_decision(ErrorCode::AuditUnavailable, Some(credential_id));
            }
            // Do not consume a human credential when an earlier fence still
            // owes journal or correlated main-audit evidence.
            if inner.pending_fence.is_some() {
                return human::rejected_decision(
                    ErrorCode::OwnershipUncertain,
                    Some(credential_id),
                );
            }
            match (inner.session.clone(), inner.lease.clone()) {
                (Some(session), Some(lease)) => (session, lease),
                _ => return human::rejected_decision(ErrorCode::StaleSession, Some(credential_id)),
            }
        };
        let credential = &request.credential;
        if request.actor.actor_class != ActorClass::AiOrUntrustedSameUser
            || credential.device_id != session.device_id
            || credential.session_id != session.session_id
            || credential.claim_id != session.claim_id
            || credential.claim_epoch != session.claim_epoch
            || credential.os_user_id != lease.scope.os_user_id
            || credential.os_session_id != lease.scope.os_session_id
            || request.requested_at < credential.issued_at
            || request.requested_at >= credential.expires_at
        {
            return human::rejected_decision(
                ErrorCode::HumanCredentialWrongScope,
                Some(credential_id),
            );
        }
        if let Err(error) = self
            .authority
            .validate_current(&lease, &session.session_id, now)
        {
            return human::rejected_decision(error.code, Some(credential_id));
        }
        let expected = CredentialExpectation {
            actor_id: credential.subject_actor_id.clone(),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            os_user_id: lease.scope.os_user_id.clone(),
            os_session_id: lease.scope.os_session_id.clone(),
            now: request.requested_at,
        };
        let verified = match self.verifier.verify_and_consume(credential, &expected) {
            Ok(verified) => verified,
            Err(error) => {
                let outcome = credential_audit_outcome(error);
                let context = audit_context(audit_actor(&request.actor), &session, None, None);
                let mut inner = self.inner.lock().unwrap();
                if self
                    .audit
                    .record(
                        context,
                        AuditEvent::HumanCredential {
                            credential_id: credential.credential_id.clone(),
                            outcome,
                        },
                        request.requested_at,
                    )
                    .is_err()
                {
                    inner.audit_blocked = true;
                    return human::rejected_decision(
                        ErrorCode::AuditUnavailable,
                        Some(credential_id),
                    );
                }
                return human::rejected_decision(error.into(), Some(credential_id));
            }
        };
        let verified_actor = ActorIdentity {
            actor_id: verified.actor_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
            os_user_id: Some(lease.scope.os_user_id.clone()),
            os_session_id: Some(lease.scope.os_session_id.clone()),
            harness: None,
        };
        if verified.actor_id != credential.subject_actor_id {
            return human::rejected_decision(
                ErrorCode::HumanCredentialWrongScope,
                Some(credential_id),
            );
        }
        // The presence gate above blocked for up to eight seconds. A lease
        // renewed during that window slid its own `issued_at` forward, so the
        // request's `now` no longer describes the lease being validated and
        // `validate_claim` would read it as "before the lease was issued" and
        // refuse a legitimate takeover with `stale_claim`.
        //
        // Re-read the clock *after* the gate and validate against the later of
        // the two. The clock only ever moves the validation point forward:
        // an expired lease still fails the expiry comparison, a revoked or
        // superseded lease still fails the identity comparison, and a lease
        // whose window has genuinely closed is still refused. Only the
        // "the request predates the current lease window" case changes.
        let fenced_now = match self.post_gate_now.lock().unwrap().as_ref() {
            Some(clock) => std::cmp::max(now, clock()),
            None => now,
        };
        {
            let mut inner = self.inner.lock().unwrap();
            if self
                .audit
                .record(
                    audit_context(audit_actor(&verified_actor), &session, None, None),
                    AuditEvent::HumanCredential {
                        credential_id: credential.credential_id.clone(),
                        outcome: HumanCredentialAuditOutcome::Accepted,
                    },
                    request.requested_at,
                )
                .is_err()
            {
                inner.audit_blocked = true;
                return human::rejected_decision(ErrorCode::AuditUnavailable, Some(credential_id));
            }
        }
        let attempt = match self.commit_fence(FenceCommit {
            device_id: &session.device_id,
            session_id: &session.session_id,
            claim_id: &session.claim_id,
            claim_epoch: session.claim_epoch,
            actor: &verified_actor,
            trigger: FenceTrigger::HumanTakeover,
            at: request.requested_at,
            now: fenced_now,
        }) {
            Ok(attempt) => attempt,
            Err(error) => return human::rejected_decision(error, Some(credential_id)),
        };
        if let Some(error) = attempt.error {
            return human::rejected_decision(error, Some(credential_id));
        }
        let grant_id = match GrantId::new(format!(
            "human-grant-{}",
            self.inner.lock().unwrap().next_grant
        )) {
            Ok(id) => id,
            Err(_) => {
                return human::rejected_decision(ErrorCode::InternalError, Some(credential_id));
            }
        };
        let grant = match human::issue_grant(
            credential,
            &VerifiedHumanIdentity {
                actor_id: verified.actor_id,
                credential_id: verified.credential_id,
                actor_class: ActorClass::HumanBrokerVerified,
            },
            &verified_actor,
            grant_id.clone(),
            attempt.summary.previous_fence_epoch,
            attempt.summary.fence_epoch,
            attempt.summary.committed_at,
        ) {
            Ok(grant) => grant,
            Err(error) => return human::rejected_decision(error.into(), Some(credential_id)),
        };
        let transition = mgo_core::phase1::human::TakeoverFenceTransition {
            credential_id: credential.credential_id.clone(),
            actor: verified_actor.clone(),
            previous_fence_epoch: attempt.summary.previous_fence_epoch,
            fence_epoch: attempt.summary.fence_epoch,
            queued_ai_removed: attempt.summary.queued_ai_removed,
            cancellation_requested: attempt.summary.cancellation_requested,
            committed_at: attempt.summary.committed_at,
            grant: grant.clone(),
        };
        let decision = match human::accepted_decision(transition, &request) {
            Ok(decision) => decision,
            Err(error) => return human::rejected_decision(error.into(), Some(credential_id)),
        };
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(current) = inner.session.as_ref().cloned() else {
                return human::rejected_decision(
                    ErrorCode::StaleSession,
                    Some(credential_id.clone()),
                );
            };
            if current.fence_epoch != attempt.summary.fence_epoch
                || !inner.cleanup_confirmed
                || inner.pending_fence.is_some()
                || inner.audit_blocked
            {
                return human::rejected_decision(
                    ErrorCode::StaleFence,
                    Some(credential_id.clone()),
                );
            }
            // Consume the grant identity before auditing so overflow fails
            // closed without recording an issued grant that cannot be activated.
            inner.next_grant = match inner.next_grant.checked_add(1) {
                Some(next) => next,
                None => {
                    return human::rejected_decision(
                        ErrorCode::InternalError,
                        Some(credential_id.clone()),
                    );
                }
            };
            // Grant audit and activation are serialized with fencing. Otherwise
            // a concurrent fence could land after the audit append but before
            // activation, leaving an audit trail for a grant that never became
            // usable and no correlated revocation event.
            if self
                .audit
                .record(
                    audit_context(audit_actor(&verified_actor), &current, None, None),
                    AuditEvent::HumanGrant {
                        grant_id: grant_id.clone(),
                        credential_id: credential.credential_id.clone(),
                        state: HumanGrantState::Active,
                        outcome: HumanGrantAuditOutcome::Issued,
                    },
                    attempt.summary.committed_at,
                )
                .is_err()
            {
                inner.audit_blocked = true;
                return human::rejected_decision(ErrorCode::AuditUnavailable, Some(credential_id));
            }
            inner.grants.insert(grant_id, grant);
            if let Some(session) = inner.session.as_mut() {
                session.state = DeviceSessionState::Ready;
            }
            inner.audit_blocked = false;
        }
        decision
    }

    pub fn submit_human(
        &self,
        submission: HumanActionSubmission,
        now: TimestampMs,
        monotonic_now: MonotonicMillis,
    ) -> Result<OperationResult, ProtocolError> {
        if matches!(submission.request.action, ActionPayload::LaunchApp { .. }) {
            return Err(ProtocolError::new(ErrorCode::UnsupportedCapability));
        }
        let mut inner = self.inner.lock().unwrap();
        if monotonic_now < inner.last_now {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        inner.last_now = monotonic_now;
        if inner.audit_blocked {
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        let session = inner
            .session
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleSession))?
            .clone();
        let lease = inner
            .lease
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?
            .clone();
        if !inner.cleanup_confirmed {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        self.authority
            .validate_current(&lease, &session.session_id, monotonic_now)?;
        let request = &submission.request;
        let grant = inner
            .grants
            .get(&request.grant_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::HumanActionNotAuthorized))?
            .clone();
        validate_human_action(request, &grant, &session, &lease.scope, now)
            .map_err(|error| ProtocolError::new(error.into()))?;
        let handle = self.authority.authenticated_handle(
            &session.device_id,
            &session.session_id,
            monotonic_now,
        )?;
        let authority_scope = self.authority_scope_for(&session.device_id);
        let reservation = IdempotencyReservationRequest {
            device_id: Some(session.device_id.clone()),
            actor_id: request.actor.actor_id.clone(),
            original_scope: OriginalOperationScope {
                authority: authority_scope.clone(),
                actor_id: request.actor.actor_id.clone(),
                claim_scope: Some(lease.scope.clone()),
                claim_id: lease.scope.claim_id.clone(),
                session_id: session.session_id.clone(),
                session_generation: session.session_generation,
                claim_epoch: session.claim_epoch,
                fence_epoch: session.fence_epoch,
            },
            idempotency_key: submission.idempotency_key.clone(),
            canonical_hash: super::claim::canonical_human_hash(
                request,
                &session,
                &lease,
                &authority_scope,
                &submission.operation_id,
                &submission.idempotency_key,
            )?,
            operation_id: submission.operation_id.clone(),
            requested_at: now,
        };
        let key_scope = reservation.key_scope().map_err(ProtocolError::from)?;
        match self
            .authority
            .reserve(&handle, &reservation, now)
            .map_err(ProtocolError::from)?
        {
            IdempotencyReserveOutcome::Conflict { .. } => {
                return Err(ProtocolError::new(ErrorCode::IdempotencyConflict));
            }
            IdempotencyReserveOutcome::DuplicateTerminal { result, .. } => return Ok(result),
            IdempotencyReserveOutcome::DuplicateInProgress { .. } => {
                // A retained key is never blindly dispatched again. Reconcile
                // from its existing dispatch intent/receipt: undispatched work
                // becomes fenced/not-dispatched, while dispatched or uncertain
                // work remains explicitly unknown. Never overwrite a receipt
                // left by the original attempt.
                self.authority
                    .reconcile(&handle, &key_scope, now)
                    .map_err(ProtocolError::from)?;
                return self.terminal_result(&handle, &key_scope, now);
            }
            IdempotencyReserveOutcome::Reserved { .. } => {}
        }
        let context = audit_context(
            audit_actor(&request.actor),
            &session,
            Some(submission.operation_id.clone()),
            None,
        );
        if self
            .audit
            .record(
                context.clone(),
                AuditEvent::ActionAdmitted {
                    operation_id: submission.operation_id.clone(),
                    action: redact_action(&request.action, &RedactionPolicy::default()),
                },
                now,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            self.authority
                .reconcile(&handle, &key_scope, now)
                .map_err(ProtocolError::from)?;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        self.authority
            .record_dispatch_intent(&handle, &key_scope, &submission.operation_id)
            .map_err(ProtocolError::from)?;
        let dispatch = self.adapter.dispatch_human(&session, &submission, now);
        let dispatch = match dispatch {
            Ok(dispatch) => dispatch,
            Err(_) => {
                let unknown =
                    self.record_unknown_outcome(&handle, &key_scope, &submission.operation_id, now);
                let summary = match &unknown {
                    Ok(result) => OperationResultSummary::from(result),
                    Err(_) => unknown_result_summary(),
                };
                if self
                    .audit_dispatch_and_summary(context, &submission.operation_id, summary, now)
                    .is_err()
                {
                    inner.audit_blocked = true;
                    return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
                }
                unknown?;
                return Err(ProtocolError::new(ErrorCode::OutcomeUnknown));
            }
        };
        if dispatch
            .receipt
            .validate_against_result(&dispatch.result)
            .is_err()
            || dispatch.result.operation_id != submission.operation_id
            || dispatch.result.device_id != session.device_id
            || dispatch.result.session_id != session.session_id
            || dispatch.result.claim_id != session.claim_id
            || dispatch.result.claim_epoch != session.claim_epoch
            || dispatch.result.fence_epoch != session.fence_epoch
            || dispatch.result.actor_id != request.actor.actor_id
        {
            let unknown =
                self.record_unknown_outcome(&handle, &key_scope, &submission.operation_id, now);
            let summary = match &unknown {
                Ok(result) => OperationResultSummary::from(result),
                Err(_) => unknown_result_summary(),
            };
            if self
                .audit_dispatch_and_summary(context, &submission.operation_id, summary, now)
                .is_err()
            {
                inner.audit_blocked = true;
                return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
            }
            unknown?;
            return Err(ProtocolError::new(ErrorCode::InternalError));
        }
        let ledger_result = self
            .authority
            .record_backend_receipt(
                &handle,
                &key_scope,
                &submission.operation_id,
                dispatch.receipt.clone(),
            )
            .and_then(|_| {
                self.authority.complete(
                    &handle,
                    &key_scope,
                    &submission.operation_id,
                    dispatch.result.clone(),
                )
            });
        if self
            .audit_dispatch_and_result(context, &submission.operation_id, &dispatch.result, now)
            .is_err()
        {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        ledger_result.map_err(ProtocolError::from)?;
        Ok(dispatch.result)
    }

    pub fn emergency_fence(
        &self,
        request: EmergencyFenceRequest,
        now: MonotonicMillis,
    ) -> EmergencyFenceDecision {
        let result = self.commit_fence(FenceCommit {
            device_id: &request.device_id,
            session_id: &request.session_id,
            claim_id: &request.claim_id,
            claim_epoch: request.claim_epoch,
            actor: &request.actor,
            trigger: FenceTrigger::EmergencyFence,
            at: request.requested_at,
            now,
        });
        let decision = match result {
            Err(error) => EmergencyFenceDecision::Rejected { error },
            Ok(attempt) => match attempt.error {
                Some(error) => EmergencyFenceDecision::Degraded {
                    error,
                    fence_advanced: true,
                },
                None => EmergencyFenceDecision::Fenced {
                    previous_fence_epoch: attempt.summary.previous_fence_epoch,
                    fence_epoch: attempt.summary.fence_epoch,
                    queued_ai_removed: attempt.summary.queued_ai_removed,
                    cancellation_requested: attempt.summary.cancellation_requested,
                    journaled: true,
                    committed_at: attempt.summary.committed_at,
                },
            },
        };
        let _ = validate_emergency_fence_decision(&decision, &request);
        decision
    }

    pub fn confirm_cleanup_and_ready(&self, at: TimestampMs) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        let session = inner
            .session
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleSession))?
            .clone();
        let lease = inner
            .lease
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?
            .clone();
        if session.state != DeviceSessionState::Fenced {
            return Err(ProtocolError::new(ErrorCode::StaleFence));
        }
        self.authority
            .validate_current(&lease, &session.session_id, inner.last_now)?;

        // A fence is not recoverable merely because backend cleanup succeeded.
        // Retry any failed reserved journal write and correlated main-audit event
        // before allowing the session to leave the fail-closed Fenced state.
        let pending = match inner.pending_fence.clone() {
            Some(pending) => Some(pending),
            None => self
                .authority
                .pending_fences()?
                .into_iter()
                .find(|pending| pending.context.session_id == Some(session.session_id.clone())),
        };
        if let Some(pending) = pending {
            self.resolve_pending_fence(&mut inner, pending)?;
        }

        self.adapter
            .cancel_and_confirm(&session.device_id, &session.session_id, session.fence_epoch)
            .map_err(ProtocolError::new)?;
        inner.cleanup_confirmed = true;
        if self
            .audit
            .record(
                audit_context(system_audit_actor(), &session, None, None),
                AuditEvent::SessionChanged {
                    transition: SessionAuditTransition {
                        from: DeviceSessionState::Fenced,
                        to: DeviceSessionState::Ready,
                        reason: SessionTransitionReason::RecoveryCompleted,
                    },
                },
                at,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if let Some(current) = inner.session.as_mut() {
            current.state = DeviceSessionState::Ready;
        }
        inner.audit_blocked = false;
        Ok(())
    }

    fn resolve_pending_fence(
        &self,
        inner: &mut RuntimeInner,
        mut pending: PendingFenceEvidence,
    ) -> Result<(), ProtocolError> {
        let device_id = pending
            .context
            .device_id
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerCorrupt))?;
        inner.pending_fence = Some(pending.clone());
        if let Some(journal) = pending.journal.clone() {
            if let Err(error) = self.audit.record_fence_journal(journal) {
                inner.audit_blocked = true;
                return Err(ProtocolError::new(error));
            }
            pending.journal = None;
            pending.transition.journaled = true;
        }
        // Persist the successful journal result before the correlated main
        // audit. This is idempotent when a prior attempt already marked it.
        if let Err(error) = self.authority.mark_pending_fence_journaled(&device_id) {
            inner.audit_blocked = true;
            return Err(error);
        }
        inner.pending_fence = Some(pending.clone());
        if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if self
            .audit
            .record(
                pending.context.clone(),
                AuditEvent::FenceChanged {
                    transition: pending.transition.clone(),
                },
                pending.occurred_at,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if let Err(error) = self.audit_pending_human_grants(inner, &mut pending) {
            inner.pending_fence = Some(pending);
            return Err(ProtocolError::new(error));
        }
        if let Err(error) = self.authority.mark_pending_fence_audited(&device_id) {
            inner.audit_blocked = true;
            return Err(error);
        }
        pending.correlated_audit_recorded = true;
        inner.pending_fence = Some(pending.clone());
        if let Err(error) = self.authority.clear_pending_fence(&device_id) {
            inner.audit_blocked = true;
            return Err(error);
        }
        inner.pending_fence = None;
        inner.audit_blocked = false;
        Ok(())
    }

    fn audit_pending_human_grants(
        &self,
        inner: &mut RuntimeInner,
        pending: &mut PendingFenceEvidence,
    ) -> Result<(), ErrorCode> {
        let grants = std::mem::take(&mut pending.human_grants);
        let mut index = 0;
        while index < grants.len() {
            let grant = &grants[index];
            if let Err(error) = self.audit.record(
                grant.context.clone(),
                AuditEvent::HumanGrant {
                    grant_id: grant.grant_id.clone(),
                    credential_id: grant.credential_id.clone(),
                    state: HumanGrantState::Fenced,
                    outcome: HumanGrantAuditOutcome::Fenced,
                },
                pending.occurred_at,
            ) {
                // Preserve the failed obligation and every later grant in
                // order. A restart may replay earlier successful appends
                // at-least-once, but can never drop the missing audit event.
                pending.human_grants = grants[index..].to_vec();
                inner.audit_blocked = true;
                return Err(error);
            }
            index += 1;
        }
        let device_id = pending
            .context
            .device_id
            .as_ref()
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if let Err(error) = self
            .authority
            .mark_pending_fence_human_grants_audited(device_id)
        {
            inner.audit_blocked = true;
            return Err(error.code);
        }
        Ok(())
    }

    /// Fail-closed same-process recovery. Every retained owner is cleaned and
    /// confirmed before durable ownership is cleared and a fresh claim is allowed.
    /// `authority_observed_at` is the recovery process's actual wall-clock
    /// observation and is used for durable unknown-outcome reconciliation.
    pub fn begin_recovery(
        &self,
        authority_observed_at: TimestampMs,
        now: MonotonicMillis,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if now < inner.last_now {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        inner.last_now = now;
        // Keep the runtime -> authority lock order used by normal mutation.
        // Holding the runtime lock here also prevents dispatch from racing the
        // transition into the fail-closed Recovering state.
        self.authority.begin_recovery();
        inner.queue.clear();
        for grant in inner.grants.values_mut() {
            grant.state = HumanGrantState::Revoked;
        }
        if let Some(session) = inner.session.as_mut() {
            session.state = DeviceSessionState::Recovering;
            inner.cleanup_confirmed = false;
        }
        inner.peer_session = None;
        inner.peer_open = None;
        drop(inner);
        self.finish_recovery(authority_observed_at)
    }

    /// Crash recovery is fail-closed: cleanup every persisted owner, clear the
    /// durable ownership record, and require a fresh claim/session generation.
    pub fn recover_after_restart(
        &self,
        authority_observed_at: TimestampMs,
        now: MonotonicMillis,
    ) -> Result<(), ProtocolError> {
        self.begin_recovery(authority_observed_at, now)
    }

    fn finish_recovery(&self, authority_observed_at: TimestampMs) -> Result<(), ProtocolError> {
        let claims = self.authority.recovery_bindings();
        for binding in claims {
            self.adapter
                .bind_recovery(&binding)
                .map_err(ProtocolError::new)?;
            self.adapter
                .cancel_and_confirm(&binding.device_id, &binding.session_id, binding.fence_epoch)
                .map_err(ProtocolError::new)?;
            self.authority.confirm_cleanup(&binding.device_id)?;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            let mut pending_fences = self.authority.pending_fences()?;
            if let Some(local) = inner.pending_fence.clone() {
                // Durable evidence is authoritative. A local copy may contain
                // partial grant-audit progress; never enqueue it as a second
                // obligation for the same device after a failed append.
                if !pending_fences
                    .iter()
                    .any(|pending| pending.context.device_id == local.context.device_id)
                {
                    pending_fences.push(local);
                }
            }
            // Cleanup alone is insufficient: finish every durable reserved
            // journal write and correlated main-audit event before releasing
            // recovery, including evidence loaded by a fresh process.
            for pending in pending_fences {
                self.resolve_pending_fence(&mut inner, pending)?;
            }
            // Recovery terminalizes retained operations and releases durable
            // ownership, so it is a normal mutation from the audit policy's
            // perspective. Cleanup may proceed during an outage, but final
            // recovery must remain fail-closed until main audit is available.
            if self.audit.admission(true, false) != mgo_core::phase1::audit::AuditAdmission::Allowed
            {
                inner.audit_blocked = true;
                return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
            }
        }
        self.authority.complete_recovery(authority_observed_at)?;
        let mut inner = self.inner.lock().unwrap();
        inner.session = None;
        inner.lease = None;
        inner.queue.clear();
        inner.grants.clear();
        inner.cleanup_confirmed = false;
        inner.pending_fence = None;
        inner.peer_session = None;
        inner.peer_open = None;
        inner.audit_blocked = false;
        Ok(())
    }

    pub fn release_human_grant(
        &self,
        grant_id: &GrantId,
        at: TimestampMs,
    ) -> Result<HumanActionGrant, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        let session = inner
            .session
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleSession))?
            .clone();
        let grant = inner
            .grants
            .get(grant_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::HumanActionNotAuthorized))?;
        if grant.state != HumanGrantState::Active {
            return Err(ProtocolError::new(ErrorCode::HumanActionNotAuthorized));
        }
        let mut released = grant.clone();
        released.state = HumanGrantState::Released;
        released.revoked_at = Some(at);
        // Revoke in memory before adapter cleanup or the audit write. If either
        // is unavailable the grant must not remain usable merely because its
        // release could not be fully recorded; cleanup uncertainty blocks later
        // mutation until recovery, and audit failure remains sticky.
        inner.grants.insert(grant_id.clone(), released.clone());
        let adapter_error = self.adapter.release_human_grant(&session, grant_id).err();
        if adapter_error.is_some() {
            inner.cleanup_confirmed = false;
        }
        if self
            .audit
            .record(
                audit_context(
                    AuditActor {
                        actor_id: Some(released.actor_id.clone()),
                        actor_class: ActorClass::HumanBrokerVerified,
                    },
                    &session,
                    None,
                    None,
                ),
                AuditEvent::HumanGrant {
                    grant_id: released.grant_id.clone(),
                    credential_id: released.credential_id.clone(),
                    state: HumanGrantState::Released,
                    outcome: HumanGrantAuditOutcome::Released,
                },
                at,
            )
            .is_err()
        {
            inner.audit_blocked = true;
            return Err(ProtocolError::new(ErrorCode::AuditUnavailable));
        }
        if let Some(error) = adapter_error {
            return Err(ProtocolError::new(error));
        }
        Ok(released)
    }

    fn commit_fence(&self, request: FenceCommit<'_>) -> Result<FenceAttempt, ErrorCode> {
        let FenceCommit {
            device_id,
            session_id,
            claim_id,
            claim_epoch,
            actor,
            trigger,
            at,
            now,
        } = request;
        let mut inner = self.inner.lock().unwrap();
        if now < inner.last_now {
            return Err(ErrorCode::InvalidRequest);
        }
        inner.last_now = now;
        if inner.pending_fence.is_some()
            || self
                .authority
                .pending_fences()
                .map_err(|error| error.code)?
                .into_iter()
                .any(|pending| pending.context.device_id.as_ref() == Some(device_id))
        {
            // A later fence cannot supersede a fence whose reserved journal or
            // correlated main-audit evidence is still unresolved.
            return Err(ErrorCode::OwnershipUncertain);
        }
        let session = inner
            .session
            .as_ref()
            .ok_or(ErrorCode::StaleSession)?
            .clone();
        let lease = inner.lease.as_ref().ok_or(ErrorCode::StaleClaim)?.clone();
        if session.device_id != *device_id
            || session.session_id != *session_id
            || session.claim_id != *claim_id
            || session.claim_epoch != claim_epoch
        {
            return Err(ErrorCode::StaleClaim);
        }
        self.authority
            .validate_current(&lease, session_id, now)
            .map_err(|error| error.code)?;
        let previous = session.fence_epoch;
        let next_fence = advance_fence(previous).map_err(ErrorCode::from)?;
        let mut reconciliation_error: Option<ErrorCode> = None;
        if !inner.queue.is_empty() {
            match self
                .authority
                .authenticated_handle(&session.device_id, &session.session_id, now)
            {
                Ok(handle) => {
                    for queued in &inner.queue {
                        if let Err(error) = self.authority.reconcile(&handle, &queued.key_scope, at)
                        {
                            reconciliation_error = Some(error.into());
                            break;
                        }
                    }
                }
                Err(error) => reconciliation_error = Some(error.code),
            }
        }
        let removed = inner.queue.len() as u64;
        inner.queue.clear();
        let fenced_grants = inner
            .grants
            .values()
            .filter(|grant| grant.state == HumanGrantState::Active)
            .cloned()
            .collect::<Vec<_>>();
        for grant in inner.grants.values_mut() {
            if grant.state == HumanGrantState::Active {
                grant.state = HumanGrantState::Fenced;
                grant.revoked_at = Some(at);
            }
        }
        inner.cleanup_confirmed = false;
        inner.peer_session = None;
        inner.peer_open = None;
        if let Some(current) = inner.session.as_mut() {
            current.fence_epoch = next_fence;
            current.state = DeviceSessionState::Fenced;
        }
        let session_after = inner.session.as_ref().unwrap().clone();
        let human_grants = fenced_grants
            .into_iter()
            .map(|grant| PendingHumanGrantAudit {
                context: audit_context(
                    AuditActor {
                        actor_id: Some(grant.actor_id.clone()),
                        actor_class: ActorClass::HumanBrokerVerified,
                    },
                    &session_after,
                    None,
                    None,
                ),
                grant_id: grant.grant_id,
                credential_id: grant.credential_id,
            })
            .collect::<Vec<_>>();
        let mut transition = FenceAuditTransition {
            previous_fence_epoch: previous,
            fence_epoch: next_fence,
            trigger,
            queued_ai_removed: removed,
            cancellation_requested: true,
            journaled: false,
        };
        let mut journal_transition = transition.clone();
        // A journal record is valid only when it attests to a successful
        // reserved, fsynced write. The correlated main-audit event below keeps
        // the actual outcome instead of assuming the journal succeeded.
        journal_transition.journaled = true;
        let journal = FenceJournalRecord {
            journal_sequence: mgo_core::phase1::identity::EventSequence::new(0),
            device_id: device_id.clone(),
            session_id: session_id.clone(),
            transition: journal_transition,
            reserved_bytes: 1,
            fsynced_before_ack: true,
            recorded_at: at,
            reconciled: false,
        };
        let mut pending = PendingFenceEvidence {
            journal: Some(journal.clone()),
            transition: transition.clone(),
            context: audit_context(audit_actor(actor), &session_after, None, None),
            occurred_at: at,
            human_grants,
            correlated_audit_recorded: false,
        };
        inner.pending_fence = Some(pending.clone());
        // Fence advancement and partial evidence are one durable transaction:
        // a restart can never observe the new fence without its journal/audit
        // reconciliation obligation. If that transaction fails, do not perform
        // journal or main-audit I/O against a fence that was never durably staged.
        if let Err(failure) =
            self.authority
                .commit_fence_evidence(device_id, session_id, next_fence, pending.clone())
        {
            inner.pending_fence = None;
            let mut error = reconciliation_error.or(Some(failure.code));
            if self
                .adapter
                .cancel_and_confirm(device_id, session_id, next_fence)
                .is_err()
            {
                error.get_or_insert(ErrorCode::OwnershipUncertain);
            }
            inner.cleanup_confirmed = false;
            return Ok(FenceAttempt {
                summary: FenceSummary {
                    previous_fence_epoch: previous,
                    fence_epoch: next_fence,
                    queued_ai_removed: removed,
                    cancellation_requested: true,
                    committed_at: at,
                },
                error,
            });
        }
        let mut error = reconciliation_error;
        let mut journal_marked = false;
        transition.journaled = self.audit.record_fence_journal(journal).is_ok();
        pending.transition = transition.clone();
        if transition.journaled {
            pending.journal = None;
            if let Err(failure) = self.authority.mark_pending_fence_journaled(device_id) {
                error.get_or_insert(failure.code);
            } else {
                journal_marked = true;
            }
        } else {
            error.get_or_insert(ErrorCode::FenceJournalUnavailable);
        }
        inner.pending_fence = Some(pending.clone());
        if self
            .adapter
            .cancel_and_confirm(device_id, session_id, next_fence)
            .is_err()
        {
            error.get_or_insert(ErrorCode::OwnershipUncertain);
        } else if error.is_none() {
            inner.cleanup_confirmed = true;
        }
        if self.audit.health().main_sink == mgo_core::phase1::audit::AuditSinkState::Available {
            if self
                .audit
                .record(
                    pending.context.clone(),
                    AuditEvent::FenceChanged {
                        transition: pending.transition.clone(),
                    },
                    at,
                )
                .is_ok()
            {
                if journal_marked {
                    if let Err(failure) = self.audit_pending_human_grants(&mut inner, &mut pending)
                    {
                        inner.pending_fence = Some(pending);
                        error.get_or_insert(failure);
                    } else {
                        match self.authority.mark_pending_fence_audited(device_id) {
                            Ok(()) => {
                                pending.correlated_audit_recorded = true;
                                match self.authority.clear_pending_fence(device_id) {
                                    Ok(()) => inner.pending_fence = None,
                                    Err(failure) => {
                                        inner.pending_fence = Some(pending);
                                        error.get_or_insert(failure.code);
                                    }
                                }
                            }
                            Err(failure) => {
                                inner.pending_fence = Some(pending);
                                error.get_or_insert(failure.code);
                            }
                        }
                    }
                } else {
                    // Journal I/O may have succeeded, but its durable mark did
                    // not. Retain the obligation rather than clearing it early.
                    inner.pending_fence = Some(pending);
                }
            } else {
                // Keep the evidence pending so recovery cannot silently reopen
                // a session whose correlated main-audit fence event is missing.
                inner.pending_fence = Some(pending);
                inner.audit_blocked = true;
                error.get_or_insert(ErrorCode::AuditUnavailable);
            }
        } else {
            inner.pending_fence = Some(pending);
            inner.audit_blocked = true;
            error.get_or_insert(ErrorCode::AuditUnavailable);
        }
        Ok(FenceAttempt {
            summary: FenceSummary {
                previous_fence_epoch: previous,
                fence_epoch: next_fence,
                queued_ai_removed: removed,
                cancellation_requested: true,
                committed_at: at,
            },
            error,
        })
    }

    fn terminal_result(
        &self,
        handle: &mgo_core::phase1::claim::AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        at: TimestampMs,
    ) -> Result<OperationResult, ProtocolError> {
        match self
            .authority
            .lookup(handle, key_scope, at)
            .map_err(ProtocolError::from)?
        {
            IdempotencyLookupOutcome::Terminal { result, .. } => Ok(result),
            _ => Err(ProtocolError::new(ErrorCode::InternalError)),
        }
    }

    fn audit_dispatch_and_result(
        &self,
        context: AuditContext,
        operation_id: &OperationId,
        result: &OperationResult,
        at: TimestampMs,
    ) -> Result<(), ErrorCode> {
        self.audit_dispatch_and_summary(
            context,
            operation_id,
            OperationResultSummary::from(result),
            at,
        )
    }

    fn audit_dispatch_and_summary(
        &self,
        context: AuditContext,
        operation_id: &OperationId,
        result: OperationResultSummary,
        at: TimestampMs,
    ) -> Result<(), ErrorCode> {
        self.audit.record(
            context.clone(),
            AuditEvent::ActionDispatched {
                operation_id: operation_id.clone(),
            },
            at,
        )?;
        self.audit.record(
            context,
            AuditEvent::ActionResult {
                operation_id: operation_id.clone(),
                result,
            },
            at,
        )?;
        Ok(())
    }

    fn record_unknown_outcome(
        &self,
        handle: &mgo_core::phase1::claim::AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        at: TimestampMs,
    ) -> Result<OperationResult, ProtocolError> {
        let receipt = DispatchReceipt {
            acceptance: DispatchAcceptance::Unknown,
            observed_at: at,
            accepted_at: None,
            evidence: None,
        };
        self.authority
            .record_backend_receipt(handle, key_scope, operation_id, receipt)
            .map_err(ProtocolError::from)?;
        self.authority
            .reconcile(handle, key_scope, at)
            .map_err(ProtocolError::from)?;
        self.terminal_result(handle, key_scope, at)
    }

    fn authority_scope_for(&self, device_id: &DeviceId) -> AuthorityScope {
        let mut scope = self.config.authority_scope.clone();
        if scope.device_id.is_some() {
            scope.device_id = Some(device_id.clone());
        }
        scope
    }
}

fn audit_actor(actor: &ActorIdentity) -> AuditActor {
    AuditActor {
        actor_id: Some(actor.actor_id.clone()),
        actor_class: actor.actor_class,
    }
}

fn system_audit_actor() -> AuditActor {
    AuditActor {
        actor_id: None,
        actor_class: ActorClass::AiOrUntrustedSameUser,
    }
}

fn unknown_result_summary() -> OperationResultSummary {
    OperationResultSummary {
        state: OperationState::OutcomeUnknown,
        outcome: OperationOutcome::Unknown,
        was_dispatched: WasDispatched::Unknown,
        lease_invalidated: true,
        error: Some(ErrorCode::OutcomeUnknown),
    }
}

fn audit_context(
    actor: AuditActor,
    session: &DeviceSession,
    operation_id: Option<OperationId>,
    fence_epoch: Option<FenceEpoch>,
) -> AuditContext {
    AuditContext {
        actor,
        device_id: Some(session.device_id.clone()),
        session_id: Some(session.session_id.clone()),
        claim_id: Some(session.claim_id.clone()),
        claim_epoch: Some(session.claim_epoch),
        fence_epoch: fence_epoch.or(Some(session.fence_epoch)),
        operation_id,
    }
}

fn credential_audit_outcome(
    error: mgo_core::phase1::human::HumanCredentialError,
) -> HumanCredentialAuditOutcome {
    use mgo_core::phase1::human::HumanCredentialError;
    match error {
        HumanCredentialError::Invalid => HumanCredentialAuditOutcome::Invalid,
        HumanCredentialError::Expired => HumanCredentialAuditOutcome::Expired,
        HumanCredentialError::Replayed => HumanCredentialAuditOutcome::Replayed,
        HumanCredentialError::WrongScope => HumanCredentialAuditOutcome::WrongScope,
        HumanCredentialError::BrokerUnavailable => HumanCredentialAuditOutcome::BrokerUnavailable,
        HumanCredentialError::Revoked => HumanCredentialAuditOutcome::Revoked,
    }
}

/// Runtime authority surface consumed by the real shared PeerBridgePort. All
/// remote operations remain delegated to that port; this only supplies hooks.
pub trait PeerRuntimeAuthority: PeerAuthorityHook {
    fn begin_peer_open(
        &self,
        pairing_id: PairingId,
        peer_id: PeerId,
        remote_principal_id: RemotePrincipalId,
        session_generation: SessionGeneration,
    ) -> Result<u64, PeerBridgeError>;
    fn cancel_peer_open(&self, open_nonce: u64);
    fn bind_peer_session(
        &self,
        session: PeerSessionHandle,
        open_nonce: Option<u64>,
    ) -> Result<(), PeerBridgeError>;
    fn fence_for_peer(
        &self,
        session: &PeerSessionHandle,
        reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError>;
    fn fence_peer_if_current(
        &self,
        session: &PeerSessionHandle,
        reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError>;
    fn fence_current_peer(
        &self,
        reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError>;
    fn check_peer_audit(&self, emergency: bool) -> Result<(), PeerBridgeError>;
}

impl<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> PeerRuntimeAuthority
    for SessionRuntime<S, A, J>
{
    fn begin_peer_open(
        &self,
        pairing_id: PairingId,
        peer_id: PeerId,
        remote_principal_id: RemotePrincipalId,
        session_generation: SessionGeneration,
    ) -> Result<u64, PeerBridgeError> {
        let mut inner = self.inner.lock().unwrap();
        self.current_peer_host_session(&inner)?;
        if inner.peer_session.is_some() || inner.peer_open.is_some() {
            return Err(PeerBridgeError::StaleSession);
        }
        let nonce = inner.next_peer_open;
        inner.next_peer_open = nonce.checked_add(1).ok_or(PeerBridgeError::Internal)?;
        inner.peer_open = Some(PendingPeerOpen {
            nonce,
            pairing_id,
            peer_id,
            remote_principal_id,
            session_generation,
            attested: false,
        });
        Ok(nonce)
    }

    fn cancel_peer_open(&self, open_nonce: u64) {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .peer_open
            .as_ref()
            .is_some_and(|pending| pending.nonce == open_nonce)
        {
            inner.peer_open = None;
        }
    }

    fn bind_peer_session(
        &self,
        session: PeerSessionHandle,
        open_nonce: Option<u64>,
    ) -> Result<(), PeerBridgeError> {
        let mut inner = self.inner.lock().unwrap();
        self.current_peer_host_session(&inner)?;
        if let Some(pending) = inner.peer_open.as_ref() {
            if open_nonce != Some(pending.nonce) || !pending.attested || !pending.matches(&session)
            {
                return Err(PeerBridgeError::PermissionDenied);
            }
        } else {
            if open_nonce.is_some() {
                return Err(PeerBridgeError::StaleSession);
            }
            let current = inner
                .peer_session
                .as_ref()
                .ok_or(PeerBridgeError::StaleSession)?;
            if current.pairing_id != session.pairing_id
                || current.peer_id != session.peer_id
                || current.session_id != session.session_id
                || current.remote_principal_id != session.remote_principal_id
                || current.session_generation != session.session_generation
            {
                return Err(PeerBridgeError::StaleSession);
            }
        }
        inner.peer_open = None;
        inner.peer_session = Some(session);
        Ok(())
    }

    fn fence_for_peer(
        &self,
        peer_session: &PeerSessionHandle,
        _reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError> {
        let (session, actor, now) = {
            let inner = self.inner.lock().unwrap();
            if inner.peer_session.as_ref() != Some(peer_session) {
                return Err(PeerBridgeError::StaleSession);
            }
            let session = inner
                .session
                .as_ref()
                .ok_or(PeerBridgeError::StaleSession)?
                .clone();
            let actor = ActorIdentity::ai_or_untrusted_same_user(
                ActorId::new("peer-runtime").map_err(|_| PeerBridgeError::Internal)?,
            );
            (session, actor, inner.last_now)
        };
        let attempt = self
            .commit_fence(FenceCommit {
                device_id: &session.device_id,
                session_id: &session.session_id,
                claim_id: &session.claim_id,
                claim_epoch: session.claim_epoch,
                actor: &actor,
                trigger,
                at,
                now,
            })
            .map_err(|_| PeerBridgeError::AuthorityUnavailable)?;
        attempt
            .error
            .map_or(Ok(()), |error| Err(error.into_peer_bridge()))
    }

    fn fence_peer_if_current(
        &self,
        peer_session: &PeerSessionHandle,
        reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError> {
        let current = self.inner.lock().unwrap().peer_session.clone();
        match current {
            None => Ok(()),
            Some(current) if &current == peer_session => {
                self.fence_for_peer(peer_session, reason, trigger, at)
            }
            Some(_) => Err(PeerBridgeError::StaleSession),
        }
    }

    fn fence_current_peer(
        &self,
        reason: &str,
        trigger: FenceTrigger,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError> {
        let current = self.inner.lock().unwrap().peer_session.clone();
        match current {
            Some(current) => self.fence_for_peer(&current, reason, trigger, at),
            None => Ok(()),
        }
    }

    fn check_peer_audit(&self, emergency: bool) -> Result<(), PeerBridgeError> {
        // Emergency fencing remains available to recover from a prior main-audit
        // failure. Normal peer operations must not bypass the sticky fail-closed
        // state merely because the sink's health has since recovered.
        if !emergency && self.inner.lock().unwrap().audit_blocked {
            return Err(PeerBridgeError::AuthorityUnavailable);
        }
        match self.audit.admission(!emergency, emergency) {
            mgo_core::phase1::audit::AuditAdmission::Allowed => Ok(()),
            mgo_core::phase1::audit::AuditAdmission::FenceJournalOnly if emergency => Ok(()),
            _ => Err(PeerBridgeError::AuthorityUnavailable),
        }
    }
}

impl<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> SessionRuntime<S, A, J> {
    fn current_peer_host_session(
        &self,
        inner: &RuntimeInner,
    ) -> Result<DeviceSession, PeerBridgeError> {
        let session = inner
            .session
            .as_ref()
            .ok_or(PeerBridgeError::StaleSession)?
            .clone();
        let lease = inner
            .lease
            .as_ref()
            .ok_or(PeerBridgeError::AuthorityUnavailable)?;
        if !inner.cleanup_confirmed
            || inner.audit_blocked
            || !matches!(
                session.state,
                DeviceSessionState::Ready | DeviceSessionState::Degraded
            )
        {
            return Err(PeerBridgeError::StaleFence);
        }
        self.authority
            .validate_current(lease, &session.session_id, inner.last_now)
            .map_err(|error| error.code.into_peer_bridge())?;
        Ok(session)
    }

    fn current_peer_session(
        &self,
        inner: &RuntimeInner,
        peer_session: &PeerSessionHandle,
    ) -> Result<DeviceSession, PeerBridgeError> {
        self.current_peer_host_session(inner)?;
        // Remote-session and host-input fence epochs are distinct authorities.
        // The exact bound handle is the correlation; a host fence clears it.
        if inner.peer_session.as_ref() != Some(peer_session) {
            return Err(PeerBridgeError::StaleSession);
        }
        Ok(inner.session.as_ref().unwrap().clone())
    }

    fn current_peer_mapping_session(
        &self,
        inner: &RuntimeInner,
        request: &RemotePrincipalRequest,
    ) -> Result<(DeviceSession, bool), PeerBridgeError> {
        if let Some(pending) = inner.peer_open.as_ref()
            && pending.matches(&request.session)
        {
            if pending.attested {
                return Err(PeerBridgeError::PermissionDenied);
            }
            return Ok((self.current_peer_host_session(inner)?, true));
        }
        Ok((self.current_peer_session(inner, &request.session)?, false))
    }

    fn current_remote_request(
        &self,
        inner: &RuntimeInner,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
    ) -> Result<(DeviceSession, ClaimLease), PeerBridgeError> {
        let session = self.current_peer_session(inner, &request.session)?;
        let lease = inner
            .lease
            .as_ref()
            .ok_or(PeerBridgeError::AuthorityUnavailable)?
            .clone();
        if request.actor_id != actor.actor_id
            || request.claim_id != session.claim_id
            || request.claim_epoch != session.claim_epoch
        {
            return Err(PeerBridgeError::StaleFence);
        }
        Ok((session, lease))
    }
}

impl<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> PeerAuthorityHook
    for SessionRuntime<S, A, J>
{
    fn map_remote_principal(
        &self,
        request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        {
            let inner = self.inner.lock().unwrap();
            self.current_peer_mapping_session(&inner, request)?;
        }
        let actor = self.remote_principals.attest(request)?;
        // Attestation is external and may block. Revalidate the exact bound
        // session or one-use pending-open context after it returns.
        let mut inner = self.inner.lock().unwrap();
        let (session, pending_open) = self.current_peer_mapping_session(&inner, request)?;
        if pending_open {
            inner.peer_open.as_mut().unwrap().attested = true;
        }
        Ok(RemotePrincipalMapping {
            remote_principal_id: request.session.remote_principal_id.clone(),
            pairing_id: request.session.pairing_id.clone(),
            peer_id: request.session.peer_id.clone(),
            session_id: request.session.session_id.clone(),
            session_generation: request.session.session_generation,
            target_id: request.session.target_id.clone(),
            actor,
            mapped_at: session.last_seen_at,
            evidence: None,
        })
    }

    fn authorize_remote_request(
        &self,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        {
            let inner = self.inner.lock().unwrap();
            self.current_remote_request(&inner, request, actor)?;
        }
        let principal_request = RemotePrincipalRequest {
            session: request.session.clone(),
            asserted_actor_id: request.actor_id.clone(),
        };
        let attested = self.remote_principals.attest(&principal_request)?;
        if &attested != actor {
            return Err(PeerBridgeError::PermissionDenied);
        }
        let inner = self.inner.lock().unwrap();
        let (_, lease) = self.current_remote_request(&inner, request, actor)?;
        Ok(AuthorizeRemoteReply {
            operation_id: request.operation_id.clone(),
            authorized_at: request.requested_at,
            claim_scope: TargetClaimScope {
                authority_scope: request.authority_scope.clone(),
                claim_id: lease.scope.claim_id,
                claim_epoch: lease.scope.claim_epoch,
                fence_epoch: request.fence_epoch,
                device_id: Some(lease.scope.device_id),
            },
        })
    }

    fn reconcile_remote_state(
        &self,
        request: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        let (device_id, session_id, now, observed_at) = {
            let inner = self.inner.lock().unwrap();
            // Reconciliation mutates the durable ledger, so validate cleanup,
            // session/fence, sticky audit state, and authority before doing so.
            let session = self.current_peer_session(&inner, &request.session)?;
            (
                session.device_id.clone(),
                session.session_id.clone(),
                inner.last_now,
                request.observed_at,
            )
        };
        let handle = self
            .authority
            .authenticated_handle(&device_id, &session_id, now)
            .map_err(|error| error.code.into_peer_bridge())?;
        self.authority
            .reconcile_operation(&handle, &device_id, &request.operation_id, observed_at)
            .map_err(|error| ErrorCode::from(error).into_peer_bridge())?;
        let inner = self.inner.lock().unwrap();
        self.current_peer_session(&inner, &request.session)?;
        Ok(Some(observed_at))
    }
}

trait PeerBridgeErrorExt {
    fn into_peer_bridge(self) -> PeerBridgeError;
}

impl PeerBridgeErrorExt for ErrorCode {
    fn into_peer_bridge(self) -> PeerBridgeError {
        match self {
            ErrorCode::StaleClaim => PeerBridgeError::StaleSession,
            ErrorCode::StaleSession => PeerBridgeError::StaleSession,
            ErrorCode::StaleFence | ErrorCode::InvalidLease | ErrorCode::LeaseExpired => {
                PeerBridgeError::StaleFence
            }
            ErrorCode::PermissionDenied | ErrorCode::ActorMismatch => {
                PeerBridgeError::PermissionDenied
            }
            ErrorCode::LedgerUnavailable
            | ErrorCode::LedgerCorrupt
            | ErrorCode::IdempotencyUnavailable
            | ErrorCode::OwnershipUncertain
            | ErrorCode::AuditUnavailable
            | ErrorCode::FenceJournalUnavailable => PeerBridgeError::AuthorityUnavailable,
            ErrorCode::OutcomeUnknown => PeerBridgeError::OutcomeUnknown,
            ErrorCode::ProtocolVersionMismatch | ErrorCode::ProtocolVersionIncompatible => {
                PeerBridgeError::VersionMismatch
            }
            ErrorCode::InvalidRequest => PeerBridgeError::InvalidRequest,
            _ => PeerBridgeError::Internal,
        }
    }
}
