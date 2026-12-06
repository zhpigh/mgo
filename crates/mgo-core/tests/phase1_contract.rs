use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use mgo_core::phase1::{
    action::{
        ActionEnvelope, ActionPayload, CancelOutcome, CancelResult, Deadline, DispatchAcceptance,
        DispatchReceipt, RedactedValue, RedactionPolicy, SensitiveText, redact_action,
        validate_action_envelope,
    },
    audit::{AuditHealth, AuditSinkState, FenceJournalState, audit_admission},
    capability::{
        CancellationSemantics, CapabilitySnapshot, EvidenceKind, EvidenceReference, Sha256,
    },
    claim::{AuthenticatedClaimHandle, ClaimLease, ClaimScope, ClaimState, validate_claim},
    error::{ContractError, ErrorCode},
    human::{
        ActorClass, ActorIdentity, CredentialExpectation, CredentialProof, EmergencyFenceDecision,
        EmergencyFenceRequest, HumanActionGrant, HumanActionKind, HumanActionRequest,
        HumanActionScope, HumanActionValidationError, HumanCredentialError, HumanGrantState,
        HumanTakeoverCredential, HumanTakeoverDecision, HumanTakeoverRequest,
        HumanTakeoverVerifier, TakeoverFenceTransition, VerifiedHumanIdentity,
        validate_emergency_fence_decision, validate_human_action, validate_takeover_decision,
        validate_takeover_transition,
    },
    idempotency::{
        CanonicalRequestHash, ClaimScopedIdempotencyAuthority, CurrentValidity, DispatchIntent,
        IdempotencyAuthorityError, IdempotencyKeyScope, IdempotencyLookupOutcome,
        IdempotencyReconcileOutcome, IdempotencyRecord, IdempotencyRecordState,
        IdempotencyReservationRequest, IdempotencyReserveOutcome, OriginalOperationScope,
        validate_claim_handle,
    },
    identity::{
        ActorId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId, CredentialId,
        DaemonInstanceId, DeviceId, FenceEpoch, GrantId, IdempotencyKey, MonotonicMillis, NodeId,
        Nonce, OperationId, OsSessionId, OsUserId, RequestId, SessionGeneration, SessionId,
        StreamId, SubscriptionId, TimestampMs, TransportGeneration, TreeId, UiRevision,
    },
    observation::{
        FrameCreditGrant, FrameDeliveryToken, FrameDrop, FrameDropReason, FrameMetadata,
        FrameStreamEvent, FrameSubscriptionKey, ScreenRotation, TreeInvalidated,
        TreeInvalidationReason, UiNodeReference, UiNodeSummary, UiTreeCachePolicy, UiTreeSnapshot,
        validate_frame_stream_event, validate_tree_invalidation, validate_ui_reference,
        validate_ui_tree, validate_ui_tree_cache_policy,
    },
    result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
    session::{
        DeviceSession, DeviceSessionState, Lease, LeaseKey, LeaseState, validate_lease,
        validate_session,
    },
    version::{CompatibilityWindow, ProtocolVersion, SchemaVersion},
};

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new("evidence-mock").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-mock".to_string(),
        source_version: "1".to_string(),
        observed_at: TimestampMs(1),
        hash: Sha256::from_bytes([0; 32]),
        interpretation: "Contract-only evidence; no device behavior claim.".to_string(),
    }
}

fn claim_scope() -> ClaimScope {
    ClaimScope {
        device_id: DeviceId::new("device-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        daemon_instance_id: DaemonInstanceId::new("daemon-a").unwrap(),
        os_user_id: OsUserId::new("user-a").unwrap(),
        os_session_id: OsSessionId::new("login-a").unwrap(),
        transport_generation: TransportGeneration::new(1),
    }
}

fn claim_lease() -> ClaimLease {
    ClaimLease {
        scope: claim_scope(),
        state: ClaimState::Granted,
        issued_at: MonotonicMillis(0),
        expires_at: MonotonicMillis(100_000),
        heartbeat_interval_ms: 5_000,
        safety_margin_ms: 2_000,
        backend_exclusivity: Some(evidence()),
    }
}

fn session() -> DeviceSession {
    DeviceSession {
        session_id: SessionId::new("session-a").unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        daemon_boot_id: BootId::new("boot-a").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        session_generation: SessionGeneration::new(1),
        protocol_version: ProtocolVersion::CURRENT,
        capabilities: CapabilitySnapshot {
            device_id: DeviceId::new("device-a").unwrap(),
            session_id: SessionId::new("session-a").unwrap(),
            revision: mgo_core::phase1::identity::CapabilityRevision::new(1),
            records: BTreeMap::new(),
        },
        fence_epoch: FenceEpoch::new(7),
        created_at: TimestampMs(1),
        last_seen_at: TimestampMs(1),
        state: DeviceSessionState::Ready,
    }
}

fn actor() -> ActorIdentity {
    ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-a").unwrap())
}

fn action_envelope() -> ActionEnvelope {
    ActionEnvelope {
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174000").unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        authority_scope: test_authority_scope(),
        target_id: mgo_core::phase1::identity::TargetId::new("target-a").unwrap(),
        surface_id: None,
        session_id: SessionId::new("session-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        fence_epoch: FenceEpoch::new(7),
        actor: actor(),
        action: ActionPayload::Tap { x: 10, y: 20 },
        preconditions: Vec::new(),
        wait_predicate: None,
        postconditions: Vec::new(),
        held_inputs: Vec::new(),
        deadline: Deadline {
            clock_id: BootId::new("boot-a").unwrap(),
            millis: MonotonicMillis(50_000),
        },
        timeout_ms: 1_000,
        idempotency_key: Some(IdempotencyKey::new("retry-a").unwrap()),
        request_id: RequestId::new("request-a").unwrap(),
        correlation_id: CorrelationId::new("correlation-a").unwrap(),
        cancellation_token: None,
    }
}

fn unknown_result() -> OperationResult {
    OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174001").unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        fence_epoch: FenceEpoch::new(7),
        actor_id: ActorId::new("actor-a").unwrap(),
        state: OperationState::OutcomeUnknown,
        outcome: OperationOutcome::Unknown,
        was_dispatched: WasDispatched::Unknown,
        effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::Unknown,
        delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::Unknown,
        lease_invalidated: true,
        error: Some(ErrorCode::OutcomeUnknown),
        evidence: None,
        accepted_at: TimestampMs(1),
        dispatched_at: None,
        finished_at: Some(TimestampMs(3)),
        reconciled_at: Some(TimestampMs(3)),
    }
}

#[test]
fn stale_claim_session_and_fence_are_rejected_independently() {
    let session = session();
    let claim = claim_lease();
    validate_claim(&claim, &claim.scope, MonotonicMillis(1_000)).unwrap();
    validate_session(&session, &claim, MonotonicMillis(1_000)).unwrap();

    let mut stale_claim = action_envelope();
    stale_claim.claim_epoch = ClaimEpoch::new(2);
    assert!(matches!(
        validate_action_envelope(&stale_claim, &session, MonotonicMillis(1_000)),
        Err(mgo_core::phase1::action::ActionValidationError::StaleClaim)
    ));

    let mut stale_session = action_envelope();
    stale_session.session_id = SessionId::new("session-old").unwrap();
    assert!(matches!(
        validate_action_envelope(&stale_session, &session, MonotonicMillis(1_000)),
        Err(mgo_core::phase1::action::ActionValidationError::StaleSession)
    ));

    let mut stale_fence = action_envelope();
    stale_fence.fence_epoch = FenceEpoch::new(6);
    assert!(matches!(
        validate_action_envelope(&stale_fence, &session, MonotonicMillis(1_000)),
        Err(mgo_core::phase1::action::ActionValidationError::StaleFence)
    ));

    let lease = Lease {
        key: LeaseKey {
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            lease_id: mgo_core::phase1::identity::LeaseId::new("lease-a").unwrap(),
            actor_id: ActorId::new("actor-a").unwrap(),
            fence_epoch: session.fence_epoch,
        },
        issued_at: MonotonicMillis(0),
        expires_at: MonotonicMillis(50_000),
        state: LeaseState::Active,
    };
    validate_lease(
        &lease,
        &session,
        &ActorId::new("actor-a").unwrap(),
        MonotonicMillis(1_000),
    )
    .unwrap();
    let mut newer_session = session.clone();
    newer_session.fence_epoch = FenceEpoch::new(8);
    assert!(matches!(
        validate_lease(
            &lease,
            &newer_session,
            &ActorId::new("actor-a").unwrap(),
            MonotonicMillis(1_000)
        ),
        Err(mgo_core::phase1::session::LeaseValidationError::StaleFence)
    ));
}

#[test]
fn unknown_outcome_is_explicit_and_dispatched_work_cannot_become_not_dispatched() {
    unknown_result().validate().unwrap();
    let mut invalid = unknown_result();
    invalid.state = OperationState::Fenced;
    invalid.outcome = OperationOutcome::NotDispatched;
    invalid.was_dispatched = WasDispatched::True;
    invalid.dispatched_at = Some(TimestampMs(2));
    assert_eq!(
        invalid.validate(),
        Err(ContractError::InvalidResultTransition)
    );

    let mut dispatched = unknown_result();
    dispatched.was_dispatched = WasDispatched::True;
    dispatched.dispatched_at = Some(TimestampMs(2));
    let reconciled = dispatched
        .mark_unknown_after_restart(TimestampMs(4), None)
        .unwrap();
    assert_eq!(reconciled.state, OperationState::OutcomeUnknown);
    assert_eq!(reconciled.outcome, OperationOutcome::Unknown);
    assert_eq!(reconciled.was_dispatched, WasDispatched::True);
    assert_eq!(reconciled.dispatched_at, Some(TimestampMs(2)));
}

#[test]
fn outcome_unknown_dispatch_tristate_matches_the_architecture_table() {
    let cases = [
        (
            "unknown dispatch without backend evidence",
            WasDispatched::Unknown,
            None,
            None,
            true,
        ),
        (
            "unknown dispatch with backend evidence",
            WasDispatched::Unknown,
            None,
            Some(evidence()),
            true,
        ),
        (
            "known dispatch with timestamp but no backend evidence",
            WasDispatched::True,
            Some(TimestampMs(2)),
            None,
            true,
        ),
        (
            "known dispatch with timestamp and backend evidence",
            WasDispatched::True,
            Some(TimestampMs(2)),
            Some(evidence()),
            true,
        ),
        (
            "not dispatched cannot have unknown outcome",
            WasDispatched::False,
            None,
            None,
            false,
        ),
        (
            "not dispatched cannot have unknown outcome even with evidence",
            WasDispatched::False,
            None,
            Some(evidence()),
            false,
        ),
        (
            "known dispatch requires timestamp",
            WasDispatched::True,
            None,
            Some(evidence()),
            false,
        ),
        (
            "uncertain dispatch cannot have timestamp",
            WasDispatched::Unknown,
            Some(TimestampMs(2)),
            Some(evidence()),
            false,
        ),
        (
            "not-dispatched fact cannot have dispatch timestamp",
            WasDispatched::False,
            Some(TimestampMs(2)),
            None,
            false,
        ),
    ];

    for (case, was_dispatched, dispatched_at, dispatch_evidence, expected_valid) in cases {
        let mut result = unknown_result();
        result.was_dispatched = was_dispatched;
        result.dispatched_at = dispatched_at;
        result.evidence = dispatch_evidence;
        assert_eq!(
            result.validate().is_ok(),
            expected_valid,
            "unexpected result validation for {case}"
        );
    }
}

#[test]
fn failed_unknown_dispatch_tristate_matches_the_architecture_table() {
    let cases = [
        (
            "proven non-dispatch",
            WasDispatched::False,
            None,
            None,
            false,
        ),
        (
            "evidence cannot override proven non-dispatch",
            WasDispatched::False,
            None,
            Some(evidence()),
            false,
        ),
        (
            "uncertain dispatch",
            WasDispatched::Unknown,
            None,
            None,
            true,
        ),
        (
            "uncertain dispatch with backend evidence",
            WasDispatched::Unknown,
            None,
            Some(evidence()),
            true,
        ),
        (
            "proven dispatch with timestamp",
            WasDispatched::True,
            Some(TimestampMs(2)),
            None,
            true,
        ),
        (
            "proven dispatch with timestamp and backend evidence",
            WasDispatched::True,
            Some(TimestampMs(2)),
            Some(evidence()),
            true,
        ),
        (
            "proven dispatch requires timestamp",
            WasDispatched::True,
            None,
            None,
            false,
        ),
        (
            "evidence cannot replace dispatch timestamp",
            WasDispatched::True,
            None,
            Some(evidence()),
            false,
        ),
        (
            "uncertain dispatch cannot have timestamp",
            WasDispatched::Unknown,
            Some(TimestampMs(2)),
            None,
            false,
        ),
        (
            "evidence cannot justify uncertain dispatch timestamp",
            WasDispatched::Unknown,
            Some(TimestampMs(2)),
            Some(evidence()),
            false,
        ),
        (
            "proven non-dispatch cannot have timestamp",
            WasDispatched::False,
            Some(TimestampMs(2)),
            None,
            false,
        ),
        (
            "evidence cannot justify non-dispatch timestamp",
            WasDispatched::False,
            Some(TimestampMs(2)),
            Some(evidence()),
            false,
        ),
        (
            "dispatch timestamp cannot precede acceptance",
            WasDispatched::True,
            Some(TimestampMs(0)),
            Some(evidence()),
            false,
        ),
        (
            "dispatch timestamp cannot follow termination",
            WasDispatched::True,
            Some(TimestampMs(4)),
            Some(evidence()),
            false,
        ),
        (
            "dispatch timestamp may equal acceptance",
            WasDispatched::True,
            Some(TimestampMs(1)),
            None,
            true,
        ),
        (
            "dispatch timestamp may equal termination",
            WasDispatched::True,
            Some(TimestampMs(3)),
            Some(evidence()),
            true,
        ),
    ];

    for (case, was_dispatched, dispatched_at, dispatch_evidence, expected_valid) in cases {
        let mut result = unknown_result();
        result.state = OperationState::Failed;
        result.reconciled_at = None;
        result.was_dispatched = was_dispatched;
        result.dispatched_at = dispatched_at;
        result.evidence = dispatch_evidence;
        assert_eq!(
            result.validate().is_ok(),
            expected_valid,
            "unexpected result validation for {case}"
        );
    }
}

struct MockIdempotencyAuthority {
    records: Mutex<BTreeMap<IdempotencyKeyScope, IdempotencyRecord>>,
    current_scope: Mutex<ClaimScope>,
    ledger_accesses: AtomicUsize,
}

impl Default for MockIdempotencyAuthority {
    fn default() -> Self {
        Self::with_current_scope(claim_scope())
    }
}

impl MockIdempotencyAuthority {
    fn with_current_scope(current_scope: ClaimScope) -> Self {
        Self {
            records: Mutex::new(BTreeMap::new()),
            current_scope: Mutex::new(current_scope),
            ledger_accesses: AtomicUsize::new(0),
        }
    }
}

impl MockIdempotencyAuthority {
    /// Explicit test-authority handoff: retain the device/OS-user namespace and
    /// authorize only advancing claim and transport generations.
    fn authorize_successor(&self, successor: ClaimScope) -> Result<(), IdempotencyAuthorityError> {
        let mut current = self.current_scope.lock().unwrap();
        if successor.device_id != current.device_id
            || successor.os_user_id != current.os_user_id
            || successor.claim_epoch <= current.claim_epoch
            || successor.transport_generation <= current.transport_generation
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        *current = successor;
        Ok(())
    }

    fn validate_claim_scope(
        &self,
        claim: &AuthenticatedClaimHandle,
        device_id: Option<&DeviceId>,
    ) -> Result<(), IdempotencyAuthorityError> {
        let current = self.current_scope.lock().unwrap();
        validate_claim_handle(claim, &current)?;
        if device_id == Some(&claim.scope().device_id) {
            Ok(())
        } else {
            Err(IdempotencyAuthorityError::WrongClaimScope)
        }
    }

    fn validate_key_scope(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
    ) -> Result<(), IdempotencyAuthorityError> {
        let current = self.current_scope.lock().unwrap();
        validate_claim_handle(claim, &current)?;
        key_scope
            .authority_scope()
            .validate()
            .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        if key_scope.target_id() != &key_scope.authority_scope().target_id
            || key_scope
                .authority_scope()
                .device_id
                .as_ref()
                .is_some_and(|device_id| device_id != &claim.scope().device_id)
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        Ok(())
    }

    fn enter_ledger(&self) {
        self.ledger_accesses.fetch_add(1, Ordering::SeqCst);
    }

    fn ledger_access_count(&self) -> usize {
        self.ledger_accesses.load(Ordering::SeqCst)
    }

    fn ledger_snapshot(&self) -> BTreeMap<IdempotencyKeyScope, IdempotencyRecord> {
        self.records.lock().unwrap().clone()
    }

    fn replace_record_for_test(&self, key: IdempotencyKeyScope, record: IdempotencyRecord) {
        self.records.lock().unwrap().insert(key, record);
    }

    fn remove_record_for_test(&self, key: &IdempotencyKeyScope) {
        self.records.lock().unwrap().remove(key);
    }

    /// Persist the authenticated operation scope with dispatch intent, before a
    /// backend call. The intent is not itself proof that dispatch occurred.
    fn record_dispatch_intent_with_scope(
        &self,
        claim: &AuthenticatedClaimHandle,
        action: &ActionEnvelope,
        session: &DeviceSession,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        self.validate_claim_scope(claim, Some(&action.device_id))?;
        if session.device_id != claim.scope().device_id
            || session.claim_id != claim.scope().claim_id
            || session.claim_epoch != claim.scope().claim_epoch
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        validate_action_envelope(action, session, MonotonicMillis(1_000))
            .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        let idempotency_key = action
            .idempotency_key
            .clone()
            .ok_or(IdempotencyAuthorityError::Internal)?;
        let key = IdempotencyKeyScope::new(
            action.authority_scope.clone(),
            action.target_id.clone(),
            action.actor.actor_id.clone(),
            idempotency_key,
        )
        .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        self.validate_key_scope(claim, &key)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        let stored = records
            .get(&key)
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        stored
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if stored.operation_id != action.operation_id
            || stored.device_id != Some(action.device_id.clone())
            || stored.actor_id != action.actor.actor_id
            || stored.original_scope.claim_scope != Some(claim.scope().clone())
            || stored.original_scope.session_id != action.session_id
            || stored.original_scope.fence_epoch != action.fence_epoch
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let mut candidate = stored.clone();
        candidate.dispatch_intent = DispatchIntent::Recorded;
        candidate
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key, candidate.clone());
        Ok(candidate)
    }
}

impl ClaimScopedIdempotencyAuthority for MockIdempotencyAuthority {
    fn reserve(
        &self,
        claim: &AuthenticatedClaimHandle,
        request: &IdempotencyReservationRequest,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReserveOutcome, IdempotencyAuthorityError> {
        self.validate_claim_scope(claim, request.device_id.as_ref())?;
        request
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        if authority_observed_at < request.requested_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        let key = request
            .key_scope()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        if let Some(record) = records.get(&key) {
            record
                .validate()
                .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
            if record.canonical_hash != request.canonical_hash {
                return Ok(IdempotencyReserveOutcome::Conflict {
                    stored_hash: record.canonical_hash,
                    supplied_hash: request.canonical_hash,
                });
            }
            return Ok(match record.state {
                IdempotencyRecordState::InProgress => {
                    IdempotencyReserveOutcome::DuplicateInProgress {
                        record: record.clone(),
                    }
                }
                IdempotencyRecordState::Terminal => IdempotencyReserveOutcome::DuplicateTerminal {
                    result: record.terminal_result.clone().unwrap(),
                    validity: CurrentValidity {
                        claim_current: false,
                        session_current: false,
                        lease_valid: false,
                        reconciled_at: authority_observed_at,
                    },
                },
            });
        }
        let record = IdempotencyRecord {
            device_id: request.device_id.clone(),
            actor_id: request.actor_id.clone(),
            original_scope: request.original_scope.clone(),
            idempotency_key: request.idempotency_key.clone(),
            canonical_hash: request.canonical_hash,
            operation_id: request.operation_id.clone(),
            state: IdempotencyRecordState::InProgress,
            accepted_at: request.requested_at,
            dispatch_intent: DispatchIntent::NotRecorded,
            backend_receipt: None,
            terminal_result: None,
            target_terminal_result: None,
        };
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        records.insert(key, record.clone());
        Ok(IdempotencyReserveOutcome::Reserved { record })
    }

    fn record_dispatch_intent(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        self.validate_key_scope(claim, key_scope)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        let stored = records
            .get(key_scope)
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        stored
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if &stored.operation_id != operation_id {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let mut candidate = stored.clone();
        candidate.dispatch_intent = DispatchIntent::Recorded;
        candidate
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key_scope.clone(), candidate.clone());
        Ok(candidate)
    }

    fn record_backend_receipt(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        receipt: DispatchReceipt,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        self.validate_key_scope(claim, key_scope)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        let stored = records
            .get(key_scope)
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        stored
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if &stored.operation_id != operation_id {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let mut candidate = stored.clone();
        candidate.dispatch_intent = DispatchIntent::Recorded;
        candidate.backend_receipt = Some(receipt);
        candidate
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key_scope.clone(), candidate.clone());
        Ok(candidate)
    }

    fn complete(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        result: OperationResult,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        self.validate_key_scope(claim, key_scope)?;
        result
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        let stored = records
            .get(key_scope)
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        stored
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if &stored.operation_id != operation_id
            || result.operation_id != *operation_id
            || stored.device_id.as_ref() != Some(&result.device_id)
            || result.actor_id != stored.actor_id
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let mut candidate = stored.clone();
        candidate.state = IdempotencyRecordState::Terminal;
        candidate.terminal_result = Some(result);
        candidate
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key_scope.clone(), candidate.clone());
        Ok(candidate)
    }

    fn lookup(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyLookupOutcome, IdempotencyAuthorityError> {
        self.validate_key_scope(claim, key_scope)?;
        self.enter_ledger();
        let records = self.records.lock().unwrap();
        let Some(record) = records.get(key_scope) else {
            return Ok(IdempotencyLookupOutcome::NotFound);
        };
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if authority_observed_at < record.accepted_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        Ok(match record.state {
            IdempotencyRecordState::InProgress => IdempotencyLookupOutcome::InProgress {
                record: record.clone(),
            },
            IdempotencyRecordState::Terminal => IdempotencyLookupOutcome::Terminal {
                result: record.terminal_result.clone().unwrap(),
                validity: CurrentValidity {
                    claim_current: false,
                    session_current: false,
                    lease_valid: false,
                    reconciled_at: authority_observed_at,
                },
            },
        })
    }

    fn reconcile(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReconcileOutcome, IdempotencyAuthorityError> {
        self.validate_key_scope(claim, key_scope)?;
        self.enter_ledger();
        let mut records = self.records.lock().unwrap();
        let stored = records
            .get(key_scope)
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        stored
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if authority_observed_at < stored.accepted_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        if stored.state == IdempotencyRecordState::Terminal
            || stored.dispatch_intent == DispatchIntent::NotRecorded
        {
            return Ok(IdempotencyReconcileOutcome::Unchanged);
        }
        let original_scope = stored.original_scope.clone();
        if original_scope.authority.device_id != stored.device_id
            || original_scope.actor_id != stored.actor_id
        {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        let (was_dispatched, dispatched_at) = match stored.backend_receipt.as_ref() {
            Some(receipt) if receipt.acceptance == DispatchAcceptance::Accepted => {
                (WasDispatched::True, Some(receipt.observed_at))
            }
            _ => (WasDispatched::Unknown, None),
        };
        let evidence = stored
            .backend_receipt
            .as_ref()
            .and_then(|receipt| receipt.evidence.clone());
        let mut result = OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id: stored.operation_id.clone(),
            device_id: stored
                .device_id
                .clone()
                .expect("legacy connected-phone result requires a device"),
            session_id: original_scope.session_id,
            claim_id: original_scope.claim_id,
            claim_epoch: original_scope.claim_epoch,
            fence_epoch: original_scope.fence_epoch,
            actor_id: stored.actor_id.clone(),
            state: OperationState::OutcomeUnknown,
            outcome: OperationOutcome::Unknown,
            was_dispatched,
            effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::Unknown,
            delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::Unknown,
            lease_invalidated: true,
            error: Some(ErrorCode::OutcomeUnknown),
            evidence,
            accepted_at: stored.accepted_at,
            dispatched_at,
            finished_at: None,
            reconciled_at: None,
        };
        result = result
            .mark_unknown_after_restart(authority_observed_at, None)
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        let mut candidate = stored.clone();
        candidate.state = IdempotencyRecordState::Terminal;
        candidate.terminal_result = Some(result.clone());
        candidate
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key_scope.clone(), candidate);
        Ok(IdempotencyReconcileOutcome::MarkedUnknown { result })
    }
}

fn test_authority_scope() -> mgo_core::phase1::AuthorityScope {
    use mgo_core::phase1::{
        domain::{ControlDirection, DeploymentMode, TargetKind},
        identity::{TargetId, TargetLineageId},
    };
    mgo_core::phase1::AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-a").unwrap(),
        target_id: TargetId::new("target-a").unwrap(),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(DeviceId::new("device-a").unwrap()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn test_original_scope(
    claim: ClaimScope,
    session_id: SessionId,
    fence_epoch: FenceEpoch,
) -> OriginalOperationScope {
    use mgo_core::phase1::identity::SessionGeneration;
    OriginalOperationScope {
        authority: test_authority_scope(),
        actor_id: ActorId::new("actor-a").unwrap(),
        claim_id: claim.claim_id.clone(),
        claim_epoch: claim.claim_epoch,
        claim_scope: Some(claim),
        session_id,
        session_generation: SessionGeneration::new(1),
        fence_epoch,
    }
}

fn reservation(operation: u8, hash: u8) -> IdempotencyReservationRequest {
    let session = SessionId::new("session-a").unwrap();
    IdempotencyReservationRequest {
        device_id: Some(DeviceId::new("device-a").unwrap()),
        actor_id: ActorId::new("actor-a").unwrap(),
        original_scope: test_original_scope(claim_scope(), session, FenceEpoch::new(7)),
        idempotency_key: IdempotencyKey::new("retry-a").unwrap(),
        canonical_hash: CanonicalRequestHash::from_bytes([hash; 32]),
        operation_id: OperationId::new(format!("123e4567-e89b-42d3-a456-42661417400{}", operation))
            .unwrap(),
        requested_at: TimestampMs(10),
    }
}

struct RecoveryFixture {
    authority: MockIdempotencyAuthority,
    original_handle: AuthenticatedClaimHandle,
    action: ActionEnvelope,
    device_session: DeviceSession,
    request: IdempotencyReservationRequest,
}

fn recovery_fixture() -> RecoveryFixture {
    let mut original_scope = claim_scope();
    original_scope.claim_id = ClaimId::new("claim-original").unwrap();
    original_scope.claim_epoch = ClaimEpoch::new(4);
    original_scope.daemon_instance_id = DaemonInstanceId::new("daemon-original").unwrap();
    original_scope.transport_generation = TransportGeneration::new(3);
    let authority = MockIdempotencyAuthority::with_current_scope(original_scope.clone());
    let original_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(original_scope.clone());

    let mut action = action_envelope();
    action.session_id = SessionId::new("session-original").unwrap();
    action.claim_id = original_scope.claim_id.clone();
    action.claim_epoch = original_scope.claim_epoch;
    action.fence_epoch = FenceEpoch::new(9);
    let mut device_session = session();
    device_session.session_id = action.session_id.clone();
    device_session.capabilities.session_id = action.session_id.clone();
    device_session.claim_id = action.claim_id.clone();
    device_session.claim_epoch = action.claim_epoch;
    device_session.fence_epoch = action.fence_epoch;

    let mut request = reservation(0, 9);
    request.operation_id = action.operation_id.clone();
    request.original_scope = test_original_scope(
        original_scope.clone(),
        action.session_id.clone(),
        action.fence_epoch,
    );
    authority
        .reserve(&original_handle, &request, TimestampMs(10))
        .unwrap();
    RecoveryFixture {
        authority,
        original_handle,
        action,
        device_session,
        request,
    }
}

fn reconcile_recovery(
    fixture: &RecoveryFixture,
    handle: &AuthenticatedClaimHandle,
) -> OperationResult {
    match fixture
        .authority
        .reconcile(
            handle,
            &fixture.request.key_scope().unwrap(),
            TimestampMs(100),
        )
        .unwrap()
    {
        IdempotencyReconcileOutcome::MarkedUnknown { result } => result,
        other => panic!("unexpected reconciliation: {other:?}"),
    }
}

#[test]
fn intent_only_crash_recovery_keeps_dispatch_unknown_without_timestamp() {
    let fixture = recovery_fixture();
    fixture
        .authority
        .record_dispatch_intent_with_scope(
            &fixture.original_handle,
            &fixture.action,
            &fixture.device_session,
        )
        .unwrap();

    // Crash after durable intent but before any backend receipt or call.
    let result = reconcile_recovery(&fixture, &fixture.original_handle);
    assert_eq!(result.state, OperationState::OutcomeUnknown);
    assert_eq!(result.outcome, OperationOutcome::Unknown);
    assert_eq!(result.was_dispatched, WasDispatched::Unknown);
    assert_eq!(result.dispatched_at, None);
    assert_eq!(result.finished_at, Some(TimestampMs(100)));
    assert_eq!(result.reconciled_at, Some(TimestampMs(100)));
    assert_eq!(result.evidence, None);

    match fixture
        .authority
        .lookup(
            &fixture.original_handle,
            &fixture.request.key_scope().unwrap(),
            TimestampMs(100),
        )
        .unwrap()
    {
        IdempotencyLookupOutcome::Terminal {
            result: retained,
            validity,
        } => {
            assert_eq!(retained, result);
            assert_eq!(validity.reconciled_at, TimestampMs(100));
            assert!(validity.reconciled_at > retained.accepted_at);
            assert!(validity.reconciled_at >= retained.finished_at.unwrap());
        }
        other => panic!("unexpected lookup after reconciliation: {other:?}"),
    }
    assert!(matches!(
        fixture
            .authority
            .reconcile(
                &fixture.original_handle,
                &fixture.request.key_scope().unwrap(),
                TimestampMs(101),
            )
            .unwrap(),
        IdempotencyReconcileOutcome::Unchanged
    ));
}

#[test]
fn receipt_and_terminal_result_are_consistent_in_either_mutation_order() {
    use mgo_core::phase1::action::DispatchAcceptance;

    let fixture = recovery_fixture();
    let result = OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id: fixture.request.operation_id.clone(),
        device_id: fixture
            .request
            .device_id
            .clone()
            .expect("connected-phone fixture"),
        session_id: fixture.request.original_scope.session_id.clone(),
        claim_id: fixture.request.original_scope.claim_id.clone(),
        claim_epoch: fixture.request.original_scope.claim_epoch,
        fence_epoch: fixture.request.original_scope.fence_epoch,
        actor_id: fixture.request.actor_id.clone(),
        state: OperationState::Completed,
        outcome: OperationOutcome::Completed,
        was_dispatched: WasDispatched::True,
        effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::NotRequested,
        delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::DeliveredUnverified,
        lease_invalidated: false,
        error: None,
        evidence: None,
        accepted_at: TimestampMs(10),
        dispatched_at: Some(TimestampMs(12)),
        finished_at: Some(TimestampMs(13)),
        reconciled_at: None,
    };
    result.validate().unwrap();
    let receipt = DispatchReceipt {
        acceptance: DispatchAcceptance::Accepted,
        observed_at: TimestampMs(12),
        accepted_at: Some(TimestampMs(11)),
        evidence: None,
    };

    let mut receipt_first = fixture
        .authority
        .ledger_snapshot()
        .values()
        .next()
        .unwrap()
        .clone();
    receipt_first.dispatch_intent = mgo_core::phase1::idempotency::DispatchIntent::Recorded;
    receipt_first.backend_receipt = Some(receipt.clone());
    receipt_first.validate().unwrap();
    receipt_first.state = IdempotencyRecordState::Terminal;
    receipt_first.terminal_result = Some(result.clone());
    receipt_first.validate().unwrap();

    let mut result_first = fixture
        .authority
        .ledger_snapshot()
        .values()
        .next()
        .unwrap()
        .clone();
    result_first.dispatch_intent = mgo_core::phase1::idempotency::DispatchIntent::Recorded;
    result_first.state = IdempotencyRecordState::Terminal;
    result_first.terminal_result = Some(result.clone());
    result_first.validate().unwrap();
    result_first.backend_receipt = Some(receipt.clone());
    result_first.validate().unwrap();

    let mut mismatched_status = result.clone();
    mismatched_status.was_dispatched = WasDispatched::False;
    mismatched_status.dispatched_at = None;
    assert!(receipt.validate_against_result(&mismatched_status).is_err());

    let mut mismatched_timestamp = result;
    mismatched_timestamp.dispatched_at = Some(TimestampMs(14));
    assert!(
        receipt
            .validate_against_result(&mismatched_timestamp)
            .is_err()
    );

    let not_accepted = DispatchReceipt {
        acceptance: DispatchAcceptance::NotAccepted,
        observed_at: TimestampMs(12),
        accepted_at: None,
        evidence: None,
    };
    assert!(
        not_accepted
            .validate_against_result(&OperationResult {
                was_dispatched: WasDispatched::True,
                ..mismatched_timestamp
            })
            .is_err()
    );
}

#[test]
fn authority_trait_enforces_receipt_result_consistency_atomically_in_both_orders() {
    use mgo_core::phase1::action::DispatchAcceptance;

    let fixture = recovery_fixture();
    let key = fixture.request.key_scope().unwrap();
    let receipt = DispatchReceipt {
        acceptance: DispatchAcceptance::Accepted,
        observed_at: TimestampMs(12),
        accepted_at: Some(TimestampMs(11)),
        evidence: None,
    };
    let matching_result = OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id: fixture.request.operation_id.clone(),
        device_id: fixture
            .request
            .device_id
            .clone()
            .expect("connected-phone fixture"),
        session_id: fixture.request.original_scope.session_id.clone(),
        claim_id: fixture.request.original_scope.claim_id.clone(),
        claim_epoch: fixture.request.original_scope.claim_epoch,
        fence_epoch: fixture.request.original_scope.fence_epoch,
        actor_id: fixture.request.actor_id.clone(),
        state: OperationState::Completed,
        outcome: OperationOutcome::Completed,
        was_dispatched: WasDispatched::True,
        effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::NotRequested,
        delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::DeliveredUnverified,
        lease_invalidated: false,
        error: None,
        evidence: None,
        accepted_at: TimestampMs(10),
        dispatched_at: Some(TimestampMs(12)),
        finished_at: Some(TimestampMs(13)),
        reconciled_at: None,
    };
    let mut mismatched_timestamp = matching_result.clone();
    mismatched_timestamp.dispatched_at = Some(TimestampMs(14));
    mismatched_timestamp.finished_at = Some(TimestampMs(15));

    // Receipt first: a contradictory terminal result must not replace or
    // partially mutate the retained receipt-backed in-progress record.
    fixture
        .authority
        .record_dispatch_intent(
            &fixture.original_handle,
            &key,
            &fixture.request.operation_id,
        )
        .unwrap();
    fixture
        .authority
        .record_backend_receipt(
            &fixture.original_handle,
            &key,
            &fixture.request.operation_id,
            receipt.clone(),
        )
        .unwrap();
    let receipt_first_before = fixture.authority.ledger_snapshot();
    assert_eq!(
        fixture.authority.complete(
            &fixture.original_handle,
            &key,
            &fixture.request.operation_id,
            mismatched_timestamp.clone(),
        ),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(fixture.authority.ledger_snapshot(), receipt_first_before);
    fixture
        .authority
        .complete(
            &fixture.original_handle,
            &key,
            &fixture.request.operation_id,
            matching_result.clone(),
        )
        .unwrap();

    // Result first: a contradictory late receipt must leave the terminal result
    // unchanged rather than producing a half-mutated record.
    let result_first = recovery_fixture();
    let result_first_key = result_first.request.key_scope().unwrap();
    result_first
        .authority
        .record_dispatch_intent(
            &result_first.original_handle,
            &result_first_key,
            &result_first.request.operation_id,
        )
        .unwrap();
    result_first
        .authority
        .complete(
            &result_first.original_handle,
            &result_first_key,
            &result_first.request.operation_id,
            mismatched_timestamp,
        )
        .unwrap();
    let result_first_before = result_first.authority.ledger_snapshot();
    assert_eq!(
        result_first.authority.record_backend_receipt(
            &result_first.original_handle,
            &result_first_key,
            &result_first.request.operation_id,
            receipt,
        ),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(
        result_first.authority.ledger_snapshot(),
        result_first_before
    );

    // Dispatch-status mismatch is also rejected before commit.
    let status_fixture = recovery_fixture();
    let status_key = status_fixture.request.key_scope().unwrap();
    status_fixture
        .authority
        .record_dispatch_intent(
            &status_fixture.original_handle,
            &status_key,
            &status_fixture.request.operation_id,
        )
        .unwrap();
    status_fixture
        .authority
        .record_backend_receipt(
            &status_fixture.original_handle,
            &status_key,
            &status_fixture.request.operation_id,
            DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: TimestampMs(12),
                accepted_at: None,
                evidence: None,
            },
        )
        .unwrap();
    let not_dispatched_result = OperationResult {
        state: OperationState::Failed,
        outcome: OperationOutcome::FailedNoEffect,
        was_dispatched: WasDispatched::False,
        delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::NotDelivered,
        dispatched_at: None,
        ..matching_result
    };
    let status_before = status_fixture.authority.ledger_snapshot();
    assert_eq!(
        status_fixture.authority.complete(
            &status_fixture.original_handle,
            &status_key,
            &status_fixture.request.operation_id,
            not_dispatched_result,
        ),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(status_fixture.authority.ledger_snapshot(), status_before);
}

#[test]
fn authority_trait_fails_closed_for_missing_or_corrupt_original_scope() {
    let missing = recovery_fixture();
    let missing_key = missing.request.key_scope().unwrap();
    missing.authority.remove_record_for_test(&missing_key);
    assert_eq!(
        missing.authority.record_dispatch_intent(
            &missing.original_handle,
            &missing_key,
            &missing.request.operation_id,
        ),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(
        missing
            .authority
            .reconcile(&missing.original_handle, &missing_key, TimestampMs(100)),
        Err(IdempotencyAuthorityError::Corrupt)
    );

    let corrupt = recovery_fixture();
    let corrupt_key = corrupt.request.key_scope().unwrap();
    let mut record = corrupt
        .authority
        .ledger_snapshot()
        .get(&corrupt_key)
        .unwrap()
        .clone();
    record.original_scope.authority.device_id = None;
    corrupt
        .authority
        .replace_record_for_test(corrupt_key.clone(), record);
    let corrupt_before = corrupt.authority.ledger_snapshot();
    assert_eq!(
        corrupt
            .authority
            .lookup(&corrupt.original_handle, &corrupt_key, TimestampMs(100)),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(
        corrupt
            .authority
            .reconcile(&corrupt.original_handle, &corrupt_key, TimestampMs(100)),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(
        corrupt
            .authority
            .reserve(&corrupt.original_handle, &corrupt.request, TimestampMs(100),),
        Err(IdempotencyAuthorityError::Corrupt)
    );
    assert_eq!(corrupt.authority.ledger_snapshot(), corrupt_before);
}

#[test]
fn durable_key_survives_remote_reconnect_but_separates_target_and_pairing() {
    use mgo_core::phase1::identity::{PairingId, PeerId, RemotePrincipalId};

    let authority = MockIdempotencyAuthority::default();
    let handle = AuthenticatedClaimHandle::from_authenticated_transport(claim_scope());
    let mut first = reservation(0, 1);
    first.original_scope.authority.origin_peer_id = Some(PeerId::new("peer-a").unwrap());
    first.original_scope.authority.pairing_id = Some(PairingId::new("pairing-a").unwrap());
    first.original_scope.authority.remote_principal_id =
        Some(RemotePrincipalId::new("principal-a").unwrap());
    first.original_scope.authority.remote_session_generation = Some(SessionGeneration::new(1));
    authority.reserve(&handle, &first, TimestampMs(10)).unwrap();

    let mut reconnect = first.clone();
    reconnect.operation_id = OperationId::new("123e4567-e89b-42d3-a456-426614174001").unwrap();
    reconnect.original_scope.authority.remote_session_generation = Some(SessionGeneration::new(2));
    reconnect.original_scope.session_generation = SessionGeneration::new(2);
    match authority
        .reserve(&handle, &reconnect, TimestampMs(20))
        .unwrap()
    {
        IdempotencyReserveOutcome::DuplicateInProgress { record } => {
            assert_eq!(record.operation_id, first.operation_id);
            assert_eq!(
                record.original_scope.authority.remote_session_generation,
                Some(SessionGeneration::new(1))
            );
        }
        other => panic!("reconnect split the durable ledger: {other:?}"),
    }

    let mut other_target = first.clone();
    other_target.operation_id = OperationId::new("123e4567-e89b-42d3-a456-426614174002").unwrap();
    other_target.original_scope.authority.target_id =
        mgo_core::phase1::identity::TargetId::new("target-b").unwrap();
    assert!(matches!(
        authority
            .reserve(&handle, &other_target, TimestampMs(20))
            .unwrap(),
        IdempotencyReserveOutcome::Reserved { .. }
    ));

    let mut other_pairing = first;
    other_pairing.operation_id = OperationId::new("123e4567-e89b-42d3-a456-426614174003").unwrap();
    other_pairing.original_scope.authority.pairing_id = Some(PairingId::new("pairing-b").unwrap());
    assert!(matches!(
        authority
            .reserve(&handle, &other_pairing, TimestampMs(20))
            .unwrap(),
        IdempotencyReserveOutcome::Reserved { .. }
    ));
}

#[test]
fn receipt_backed_recovery_uses_receipt_dispatch_time_and_evidence() {
    let fixture = recovery_fixture();
    fixture
        .authority
        .record_dispatch_intent_with_scope(
            &fixture.original_handle,
            &fixture.action,
            &fixture.device_session,
        )
        .unwrap();
    let receipt = DispatchReceipt {
        acceptance: DispatchAcceptance::Accepted,
        observed_at: TimestampMs(12),
        accepted_at: None,
        evidence: Some(evidence()),
    };
    fixture
        .authority
        .record_backend_receipt(
            &fixture.original_handle,
            &fixture.request.key_scope().unwrap(),
            &fixture.request.operation_id,
            receipt.clone(),
        )
        .unwrap();

    let result = reconcile_recovery(&fixture, &fixture.original_handle);
    assert_eq!(result.state, OperationState::OutcomeUnknown);
    assert_eq!(result.outcome, OperationOutcome::Unknown);
    assert_eq!(result.was_dispatched, WasDispatched::True);
    assert_eq!(result.dispatched_at, Some(receipt.observed_at));
    assert_eq!(result.finished_at, Some(TimestampMs(100)));
    assert_eq!(result.reconciled_at, Some(TimestampMs(100)));
    assert_eq!(result.evidence, receipt.evidence);
}

#[test]
fn reconciliation_preserves_original_authenticated_operation_scope() {
    let fixture = recovery_fixture();
    fixture
        .authority
        .record_dispatch_intent_with_scope(
            &fixture.original_handle,
            &fixture.action,
            &fixture.device_session,
        )
        .unwrap();
    let original_scope = fixture.original_handle.scope().clone();
    let mut successor_scope = original_scope.clone();
    successor_scope.claim_id = ClaimId::new("claim-successor").unwrap();
    successor_scope.claim_epoch = ClaimEpoch::new(5);
    successor_scope.daemon_instance_id = DaemonInstanceId::new("daemon-successor").unwrap();
    successor_scope.os_session_id = OsSessionId::new("login-successor").unwrap();
    successor_scope.transport_generation = TransportGeneration::new(4);
    fixture
        .authority
        .authorize_successor(successor_scope.clone())
        .unwrap();
    let successor_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(successor_scope.clone());

    let result = reconcile_recovery(&fixture, &successor_handle);
    assert_eq!(result.device_id, fixture.action.device_id);
    assert_eq!(result.session_id, fixture.action.session_id);
    assert_eq!(result.claim_id, fixture.action.claim_id);
    assert_eq!(result.claim_epoch, fixture.action.claim_epoch);
    assert_eq!(result.fence_epoch, fixture.action.fence_epoch);
    assert_eq!(result.actor_id, fixture.action.actor.actor_id);
    assert_eq!(result.operation_id, fixture.action.operation_id);

    let key = fixture.request.key_scope().unwrap();
    let stored_scope = fixture
        .authority
        .ledger_snapshot()
        .get(&key)
        .unwrap()
        .original_scope
        .clone();
    assert_eq!(stored_scope.claim_scope, Some(original_scope));
    assert_eq!(stored_scope.session_id, fixture.action.session_id);
    assert_eq!(stored_scope.fence_epoch, fixture.action.fence_epoch);
    assert_ne!(stored_scope.claim_scope, Some(successor_scope));
}

#[test]
fn duplicate_idempotency_survives_generation_change_and_hash_conflict_is_rejected() {
    let authority = MockIdempotencyAuthority::default();
    let first_scope = claim_scope();
    let first_handle = AuthenticatedClaimHandle::from_authenticated_transport(first_scope.clone());
    let first = authority
        .reserve(&first_handle, &reservation(0, 1), TimestampMs(10))
        .unwrap();
    assert!(matches!(first, IdempotencyReserveOutcome::Reserved { .. }));

    let mut successor_scope = first_scope;
    successor_scope.claim_epoch = ClaimEpoch::new(2);
    successor_scope.transport_generation = TransportGeneration::new(2);
    let successor_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(successor_scope.clone());
    let accesses_before_unauthorized_successor = authority.ledger_access_count();
    assert_eq!(
        authority.reserve(&successor_handle, &reservation(1, 1), TimestampMs(20)),
        Err(IdempotencyAuthorityError::WrongClaimScope)
    );
    assert_eq!(
        authority.ledger_access_count(),
        accesses_before_unauthorized_successor
    );
    authority.authorize_successor(successor_scope).unwrap();
    let accesses_after_successor_authorization = authority.ledger_access_count();
    assert_eq!(
        authority.reserve(&first_handle, &reservation(7, 1), TimestampMs(20)),
        Err(IdempotencyAuthorityError::WrongClaimScope)
    );
    assert_eq!(
        authority.ledger_access_count(),
        accesses_after_successor_authorization
    );
    let duplicate = authority
        .reserve(&successor_handle, &reservation(1, 1), TimestampMs(20))
        .unwrap();
    match duplicate {
        IdempotencyReserveOutcome::DuplicateInProgress { record } => {
            assert_eq!(
                record.operation_id,
                OperationId::new("123e4567-e89b-42d3-a456-426614174000").unwrap()
            );
        }
        other => panic!("unexpected outcome: {other:?}"),
    }

    let mut terminal = unknown_result();
    terminal.operation_id = OperationId::new("123e4567-e89b-42d3-a456-426614174000").unwrap();
    terminal.state = OperationState::Completed;
    terminal.outcome = OperationOutcome::Completed;
    terminal.reconciled_at = None;
    terminal.was_dispatched = WasDispatched::True;
    terminal.dispatched_at = Some(TimestampMs(12));
    terminal.finished_at = Some(TimestampMs(12));
    terminal.accepted_at = TimestampMs(10);
    terminal.lease_invalidated = false;
    terminal.error = None;
    let key = reservation(0, 1).key_scope().unwrap();
    authority
        .record_dispatch_intent(&successor_handle, &key, &terminal.operation_id)
        .unwrap();
    authority
        .record_backend_receipt(
            &successor_handle,
            &key,
            &terminal.operation_id,
            DispatchReceipt {
                acceptance: mgo_core::phase1::action::DispatchAcceptance::Accepted,
                observed_at: TimestampMs(12),
                accepted_at: None,
                evidence: Some(evidence()),
            },
        )
        .unwrap();
    authority
        .complete(
            &successor_handle,
            &key,
            &terminal.operation_id.clone(),
            terminal,
        )
        .unwrap();
    assert!(matches!(
        authority
            .reserve(&successor_handle, &reservation(3, 1), TimestampMs(20))
            .unwrap(),
        IdempotencyReserveOutcome::DuplicateTerminal { .. }
    ));

    match authority
        .reserve(&successor_handle, &reservation(2, 2), TimestampMs(20))
        .unwrap()
    {
        IdempotencyReserveOutcome::Conflict {
            stored_hash,
            supplied_hash,
        } => {
            assert_eq!(stored_hash, CanonicalRequestHash::from_bytes([1; 32]));
            assert_eq!(supplied_hash, CanonicalRequestHash::from_bytes([2; 32]));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }
}

#[test]
fn successor_authorization_rejects_namespace_changes_and_nonadvancing_generations() {
    let authority = MockIdempotencyAuthority::default();
    let current_scope = claim_scope();
    let current_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(current_scope.clone());

    let mut wrong_device = current_scope.clone();
    wrong_device.device_id = DeviceId::new("device-b").unwrap();
    wrong_device.claim_epoch = ClaimEpoch::new(2);
    wrong_device.transport_generation = TransportGeneration::new(2);
    let mut wrong_os_user = current_scope.clone();
    wrong_os_user.os_user_id = OsUserId::new("user-b").unwrap();
    wrong_os_user.claim_epoch = ClaimEpoch::new(2);
    wrong_os_user.transport_generation = TransportGeneration::new(2);
    let mut same_claim_epoch = current_scope.clone();
    same_claim_epoch.transport_generation = TransportGeneration::new(2);
    let mut same_transport_generation = current_scope;
    same_transport_generation.claim_epoch = ClaimEpoch::new(2);

    for successor in [
        wrong_device,
        wrong_os_user,
        same_claim_epoch,
        same_transport_generation,
    ] {
        assert_eq!(
            authority.authorize_successor(successor),
            Err(IdempotencyAuthorityError::WrongClaimScope)
        );
    }

    assert!(matches!(
        authority.reserve(&current_handle, &reservation(8, 8), TimestampMs(10)),
        Ok(IdempotencyReserveOutcome::Reserved { .. })
    ));
    let mut unapproved_successor = claim_scope();
    unapproved_successor.claim_epoch = ClaimEpoch::new(2);
    unapproved_successor.transport_generation = TransportGeneration::new(2);
    let unapproved_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(unapproved_successor);
    let accesses_before = authority.ledger_access_count();
    assert_eq!(
        authority.reserve(&unapproved_handle, &reservation(9, 8), TimestampMs(20)),
        Err(IdempotencyAuthorityError::WrongClaimScope)
    );
    assert_eq!(authority.ledger_access_count(), accesses_before);
}

#[test]
fn idempotency_authority_rejects_every_noncurrent_claim_scope_before_ledger_access() {
    let authority = MockIdempotencyAuthority::default();
    let current_scope = claim_scope();
    let current_handle =
        AuthenticatedClaimHandle::from_authenticated_transport(current_scope.clone());
    authority
        .reserve(&current_handle, &reservation(5, 5), TimestampMs(10))
        .unwrap();
    let ledger_before = authority.ledger_snapshot();
    let accesses_before = authority.ledger_access_count();
    let key = reservation(5, 5).key_scope().unwrap();

    let mut wrong_os_user = current_scope.clone();
    wrong_os_user.os_user_id = OsUserId::new("user-b").unwrap();
    let mut wrong_daemon = current_scope.clone();
    wrong_daemon.daemon_instance_id = DaemonInstanceId::new("daemon-b").unwrap();
    let mut wrong_transport = current_scope.clone();
    wrong_transport.transport_generation = TransportGeneration::new(2);
    let mut wrong_os_session = current_scope.clone();
    wrong_os_session.os_session_id = OsSessionId::new("login-b").unwrap();
    let mut wrong_device = current_scope.clone();
    wrong_device.device_id = DeviceId::new("device-b").unwrap();
    let mut wrong_claim_id = current_scope.clone();
    wrong_claim_id.claim_id = ClaimId::new("claim-b").unwrap();
    let mut wrong_epoch = current_scope;
    wrong_epoch.claim_epoch = ClaimEpoch::new(2);

    let invalid_scopes = [
        ("OS user", wrong_os_user),
        ("daemon instance", wrong_daemon),
        ("transport generation", wrong_transport),
        ("OS session", wrong_os_session),
        ("device", wrong_device),
        ("claim ID", wrong_claim_id),
        ("claim epoch", wrong_epoch),
    ];
    for (changed_component, invalid_scope) in invalid_scopes {
        let invalid_handle = AuthenticatedClaimHandle::from_authenticated_transport(invalid_scope);
        let mut terminal = unknown_result();
        terminal.operation_id = reservation(5, 5).operation_id;
        let receipt = DispatchReceipt {
            acceptance: mgo_core::phase1::action::DispatchAcceptance::Accepted,
            observed_at: TimestampMs(11),
            accepted_at: None,
            evidence: Some(evidence()),
        };
        let before = authority.ledger_access_count();

        assert_eq!(
            authority.reserve(&invalid_handle, &reservation(6, 6), TimestampMs(10)),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "reserve accepted changed {changed_component}"
        );
        assert_eq!(
            authority.record_dispatch_intent(&invalid_handle, &key, &terminal.operation_id),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "dispatch-intent write accepted changed {changed_component}"
        );
        assert_eq!(
            authority.record_backend_receipt(
                &invalid_handle,
                &key,
                &terminal.operation_id,
                receipt,
            ),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "receipt write accepted changed {changed_component}"
        );
        assert_eq!(
            authority.complete(
                &invalid_handle,
                &key,
                &terminal.operation_id.clone(),
                terminal.clone(),
            ),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "completion accepted changed {changed_component}"
        );
        assert_eq!(
            authority.lookup(&invalid_handle, &key, TimestampMs(100)),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "lookup accepted changed {changed_component}"
        );
        assert_eq!(
            authority.reconcile(&invalid_handle, &key, TimestampMs(100)),
            Err(IdempotencyAuthorityError::WrongClaimScope),
            "reconcile accepted changed {changed_component}"
        );

        assert_eq!(
            authority.ledger_access_count(),
            before,
            "ledger accessed for changed {changed_component}"
        );
        assert_eq!(authority.ledger_snapshot(), ledger_before);
    }
    assert_eq!(authority.ledger_access_count(), accesses_before);
}

#[derive(Default)]
struct ConsumedCredentials {
    credential_ids: BTreeSet<String>,
    nonces: BTreeSet<String>,
}

#[derive(Default)]
struct MockBroker {
    consumed: Mutex<ConsumedCredentials>,
}

impl HumanTakeoverVerifier for MockBroker {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        if credential.device_id != expected.device_id
            || credential.session_id != expected.session_id
            || credential.claim_id != expected.claim_id
            || credential.claim_epoch != expected.claim_epoch
            || credential.os_user_id != expected.os_user_id
            || credential.os_session_id != expected.os_session_id
            || credential.subject_actor_id != expected.actor_id
        {
            return Err(HumanCredentialError::WrongScope);
        }
        if expected.now < credential.issued_at {
            return Err(HumanCredentialError::Invalid);
        }
        if credential.expires_at <= expected.now {
            return Err(HumanCredentialError::Expired);
        }
        let mut consumed = self.consumed.lock().unwrap();
        let credential_id = credential.credential_id.as_str().to_string();
        let nonce = credential.nonce.as_str().to_string();
        if consumed.credential_ids.contains(&credential_id) || consumed.nonces.contains(&nonce) {
            return Err(HumanCredentialError::Replayed);
        }
        consumed.credential_ids.insert(credential_id);
        consumed.nonces.insert(nonce);
        Ok(VerifiedHumanIdentity {
            actor_id: credential.subject_actor_id.clone(),
            credential_id: credential.credential_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
        })
    }
}

fn credential(nonce: &str) -> HumanTakeoverCredential {
    HumanTakeoverCredential {
        credential_id: CredentialId::new("credential-a").unwrap(),
        issuer: "mock-human-broker".to_string(),
        subject_actor_id: ActorId::new("human-a").unwrap(),
        nonce: Nonce::new(nonce).unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        os_user_id: OsUserId::new("user-a").unwrap(),
        os_session_id: OsSessionId::new("login-a").unwrap(),
        issued_at: TimestampMs(1),
        expires_at: TimestampMs(60),
        scope: HumanActionScope::new(vec![HumanActionKind::Tap]).unwrap(),
        proof: CredentialProof::BrokerSignature {
            key_id: "mock-key".to_string(),
            signature: SensitiveText::new("mock-secret-signature"),
        },
    }
}

fn expectation() -> CredentialExpectation {
    CredentialExpectation {
        actor_id: ActorId::new("human-a").unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        os_user_id: OsUserId::new("user-a").unwrap(),
        os_session_id: OsSessionId::new("login-a").unwrap(),
        now: TimestampMs(10),
    }
}

fn verified_actor() -> ActorIdentity {
    ActorIdentity {
        actor_id: ActorId::new("human-a").unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("user-a").unwrap()),
        os_session_id: Some(OsSessionId::new("login-a").unwrap()),
        harness: None,
    }
}

fn takeover_request() -> HumanTakeoverRequest {
    HumanTakeoverRequest {
        actor: actor(),
        credential: credential("nonce-takeover-0001"),
        requested_at: TimestampMs(10),
    }
}

fn accepted_takeover(request: &HumanTakeoverRequest) -> HumanTakeoverDecision {
    let grant = HumanActionGrant {
        grant_id: GrantId::new("grant-a").unwrap(),
        credential_id: request.credential.credential_id.clone(),
        actor_id: request.credential.subject_actor_id.clone(),
        device_id: request.credential.device_id.clone(),
        session_id: request.credential.session_id.clone(),
        claim_id: request.credential.claim_id.clone(),
        claim_epoch: request.credential.claim_epoch,
        fence_epoch: FenceEpoch::new(8),
        os_user_id: request.credential.os_user_id.clone(),
        os_session_id: request.credential.os_session_id.clone(),
        issued_at: TimestampMs(11),
        expires_at: TimestampMs(50),
        scope: request.credential.scope.clone(),
        state: HumanGrantState::Active,
        revoked_at: None,
    };
    HumanTakeoverDecision::Accepted {
        transition: TakeoverFenceTransition {
            credential_id: request.credential.credential_id.clone(),
            actor: verified_actor(),
            previous_fence_epoch: FenceEpoch::new(7),
            fence_epoch: FenceEpoch::new(8),
            queued_ai_removed: 1,
            cancellation_requested: true,
            committed_at: TimestampMs(10),
            grant,
        },
    }
}

#[test]
fn human_credential_replay_and_wrong_scope_fail_closed() {
    let broker = MockBroker::default();
    let issued_credential = credential("nonce-0000000001");
    broker
        .verify_and_consume(&issued_credential, &expectation())
        .unwrap();
    assert_eq!(
        broker.verify_and_consume(&issued_credential, &expectation()),
        Err(HumanCredentialError::Replayed)
    );
    let same_id_new_nonce = credential("nonce-0000000002");
    assert_eq!(
        broker.verify_and_consume(&same_id_new_nonce, &expectation()),
        Err(HumanCredentialError::Replayed)
    );

    let mut wrong_scope = expectation();
    wrong_scope.device_id = DeviceId::new("device-b").unwrap();
    let mut unconsumed = credential("nonce-0000000003");
    unconsumed.credential_id = CredentialId::new("credential-b").unwrap();
    assert_eq!(
        broker.verify_and_consume(&unconsumed, &wrong_scope),
        Err(HumanCredentialError::WrongScope)
    );
    assert!(
        broker
            .verify_and_consume(&unconsumed, &expectation())
            .is_ok()
    );

    let mut wrong_nonce = credential("nonce-0000000003");
    wrong_nonce.credential_id = CredentialId::new("credential-c").unwrap();
    assert_eq!(
        broker.verify_and_consume(&wrong_nonce, &expectation()),
        Err(HumanCredentialError::Replayed)
    );

    let mut not_yet_valid = expectation();
    not_yet_valid.now = TimestampMs(0);
    let mut not_yet_valid_credential = credential("nonce-0000000005");
    not_yet_valid_credential.credential_id = CredentialId::new("credential-d").unwrap();
    assert_eq!(
        broker.verify_and_consume(&not_yet_valid_credential, &not_yet_valid),
        Err(HumanCredentialError::Invalid)
    );
    assert!(
        broker
            .verify_and_consume(&not_yet_valid_credential, &expectation())
            .is_ok()
    );
}

#[test]
fn takeover_decision_is_scope_bound_and_human_action_uses_active_grant() {
    let request = takeover_request();
    let decision = accepted_takeover(&request);
    validate_takeover_decision(&decision, &request).unwrap();
    let HumanTakeoverDecision::Accepted { transition } = &decision else {
        panic!("expected accepted takeover");
    };
    validate_takeover_transition(transition).unwrap();

    let mut wrong_scope = decision.clone();
    if let HumanTakeoverDecision::Accepted { transition } = &mut wrong_scope {
        transition.grant.device_id = DeviceId::new("device-b").unwrap();
    }
    assert_eq!(
        validate_takeover_decision(&wrong_scope, &request),
        Err(ContractError::InvalidScope)
    );

    let session = session();
    let mut current_session = session;
    current_session.fence_epoch = FenceEpoch::new(8);
    let human_action = HumanActionRequest {
        grant_id: transition.grant.grant_id.clone(),
        actor: verified_actor(),
        action: ActionPayload::Tap { x: 1, y: 2 },
        expected_fence_epoch: FenceEpoch::new(8),
    };
    validate_human_action(
        &human_action,
        &transition.grant,
        &current_session,
        &claim_scope(),
        TimestampMs(20),
    )
    .unwrap();
    let mut wrong_grant = human_action.clone();
    wrong_grant.grant_id = GrantId::new("grant-other").unwrap();
    assert_eq!(
        validate_human_action(
            &wrong_grant,
            &transition.grant,
            &current_session,
            &claim_scope(),
            TimestampMs(20),
        ),
        Err(HumanActionValidationError::WrongScope)
    );
    let mut inactive_grant = transition.grant.clone();
    inactive_grant.state = HumanGrantState::Revoked;
    assert!(
        validate_human_action(
            &human_action,
            &inactive_grant,
            &current_session,
            &claim_scope(),
            TimestampMs(20),
        )
        .is_err()
    );
}

#[test]
fn emergency_fence_is_fence_only_and_audit_policy_is_fail_closed() {
    let request = EmergencyFenceRequest {
        actor: actor(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        requested_at: TimestampMs(10),
    };
    let decision = EmergencyFenceDecision::Fenced {
        previous_fence_epoch: FenceEpoch::new(7),
        fence_epoch: FenceEpoch::new(8),
        queued_ai_removed: 2,
        cancellation_requested: true,
        journaled: true,
        committed_at: TimestampMs(10),
    };
    validate_emergency_fence_decision(&decision, &request).unwrap();
    assert!(!decision.grants_human_authority());
    let stale = EmergencyFenceDecision::Fenced {
        previous_fence_epoch: FenceEpoch::new(8),
        fence_epoch: FenceEpoch::new(8),
        queued_ai_removed: 2,
        cancellation_requested: true,
        journaled: true,
        committed_at: TimestampMs(10),
    };
    assert_eq!(
        validate_emergency_fence_decision(&stale, &request),
        Err(ContractError::StaleFence)
    );
    let unjournaled = EmergencyFenceDecision::Fenced {
        previous_fence_epoch: FenceEpoch::new(7),
        fence_epoch: FenceEpoch::new(8),
        queued_ai_removed: 2,
        cancellation_requested: true,
        journaled: false,
        committed_at: TimestampMs(10),
    };
    assert_eq!(
        validate_emergency_fence_decision(&unjournaled, &request),
        Err(ContractError::InvalidRequest)
    );
    let predated = EmergencyFenceDecision::Fenced {
        previous_fence_epoch: FenceEpoch::new(7),
        fence_epoch: FenceEpoch::new(8),
        queued_ai_removed: 2,
        cancellation_requested: true,
        journaled: true,
        committed_at: TimestampMs(9),
    };
    assert_eq!(
        validate_emergency_fence_decision(&predated, &request),
        Err(ContractError::InvalidRequest)
    );

    let health = AuditHealth {
        main_sink: AuditSinkState::Unavailable,
        fence_journal: FenceJournalState::Available,
        normal_mutation_admission: false,
        emergency_fence_available: true,
    };
    assert_eq!(
        audit_admission(true, false, health.clone()),
        mgo_core::phase1::audit::AuditAdmission::Denied
    );
    assert_eq!(
        audit_admission(true, true, health.clone()),
        mgo_core::phase1::audit::AuditAdmission::FenceJournalOnly
    );
    let no_journal = AuditHealth {
        fence_journal: FenceJournalState::Full,
        ..health
    };
    assert_eq!(
        audit_admission(true, true, no_journal),
        mgo_core::phase1::audit::AuditAdmission::Denied
    );
}

#[test]
fn privacy_redaction_never_exposes_text_keys_or_default_coordinates() {
    let sentinel = "PRIVATE_SENTINEL_DO_NOT_LOG";
    let text = redact_action(
        &ActionPayload::InputText {
            text: SensitiveText::new(sentinel),
        },
        &RedactionPolicy::default(),
    );
    assert_eq!(text.parameters.get("text"), Some(&RedactedValue::Redacted));
    assert!(!format!("{text:?}").contains(sentinel));

    let tap = redact_action(
        &ActionPayload::Tap { x: 111, y: 222 },
        &RedactionPolicy::default(),
    );
    assert_eq!(tap.parameters.get("x"), Some(&RedactedValue::Omitted));
    assert_eq!(tap.parameters.get("y"), Some(&RedactedValue::Omitted));

    let mut invalid = text;
    invalid
        .parameters
        .insert("account_id".to_string(), RedactedValue::Number(123));
    assert!(mgo_core::phase1::audit::validate_action_audit_summary(&invalid).is_err());
}

#[test]
fn frame_credit_and_ui_tree_invalidation_contracts_are_bounded() {
    let key = FrameSubscriptionKey {
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        stream_id: StreamId::new("stream-a").unwrap(),
        subscription_id: SubscriptionId::new("subscription-a").unwrap(),
    };
    assert!(
        mgo_core::phase1::observation::validate_credit_grant(&FrameCreditGrant {
            key: key.clone(),
            credit_generation: 1,
            credits: 0,
            expires_at: TimestampMs(100),
        })
        .is_err()
    );
    mgo_core::phase1::observation::validate_credit_grant(&FrameCreditGrant {
        key: key.clone(),
        credit_generation: 1,
        credits: 2,
        expires_at: TimestampMs(100),
    })
    .unwrap();
    let frame_ready = FrameStreamEvent::FrameReady {
        token: FrameDeliveryToken {
            key: key.clone(),
            sequence: 9,
            credit_generation: 3,
            byte_len: 16,
            surface_token_id: mgo_core::phase1::identity::SurfaceTokenId::new("surface-a").unwrap(),
            expires_at: TimestampMs(100),
        },
        metadata: Box::new(FrameMetadata {
            sequence: 9,
            capture_clock_id: BootId::new("boot-a").unwrap(),
            captured_at: MonotonicMillis(9),
            width: 2,
            height: 2,
            pixel_format: "rgba".to_string(),
            codec_format: "raw".to_string(),
            orientation: ScreenRotation::Degrees0,
            display_transform: mgo_core::phase1::observation::DisplayTransform {
                generation: mgo_core::phase1::identity::TransformGeneration::new(1),
                rotation: ScreenRotation::Degrees0,
                device_width: 2,
                device_height: 2,
                viewport_width: 2,
                viewport_height: 2,
                offset_x: 0,
                offset_y: 0,
            },
            keyframe: true,
            discontinuity: false,
            byte_len: 16,
            evidence: evidence(),
        }),
    };
    validate_frame_stream_event(&frame_ready).unwrap();
    let ordered_drops = FrameStreamEvent::FramesDropped {
        key: key.clone(),
        drops: vec![
            FrameDrop {
                first_sequence: 1,
                last_sequence: 2,
                count: 2,
                reason: FrameDropReason::CreditExhausted,
                observed_at: TimestampMs(2),
            },
            FrameDrop {
                first_sequence: 4,
                last_sequence: 4,
                count: 1,
                reason: FrameDropReason::SlowConsumer,
                observed_at: TimestampMs(4),
            },
        ],
    };
    validate_frame_stream_event(&ordered_drops).unwrap();
    let overlapping_drops = FrameStreamEvent::FramesDropped {
        key,
        drops: vec![
            FrameDrop {
                first_sequence: 1,
                last_sequence: 2,
                count: 2,
                reason: FrameDropReason::CreditExhausted,
                observed_at: TimestampMs(2),
            },
            FrameDrop {
                first_sequence: 2,
                last_sequence: 3,
                count: 2,
                reason: FrameDropReason::SlowConsumer,
                observed_at: TimestampMs(3),
            },
        ],
    };
    assert!(validate_frame_stream_event(&overlapping_drops).is_err());

    let node_id = NodeId::new("node-a").unwrap();
    let tree_id = TreeId::new("tree-a").unwrap();
    let snapshot = UiTreeSnapshot {
        schema_version: SchemaVersion::UI_TREE_V1,
        tree_id: tree_id.clone(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-a").unwrap(),
        ui_generation: mgo_core::phase1::identity::UiGeneration::new(1),
        revision: UiRevision::new(4),
        captured_at: TimestampMs(10),
        transform_generation: mgo_core::phase1::identity::TransformGeneration::new(1),
        nodes: vec![UiNodeSummary {
            node_id: node_id.clone(),
            parent_id: None,
            bounds: None,
            role: "button".to_string(),
            enabled: true,
            visible: true,
            focused: false,
            text_redacted: true,
        }],
    };
    validate_ui_tree(&snapshot).unwrap();
    let mut missing_parent = snapshot.clone();
    missing_parent.nodes[0].parent_id = Some(NodeId::new("node-missing").unwrap());
    assert!(validate_ui_tree(&missing_parent).is_err());
    let mut self_parent = snapshot.clone();
    self_parent.nodes[0].parent_id = Some(self_parent.nodes[0].node_id.clone());
    assert!(validate_ui_tree(&self_parent).is_err());
    validate_ui_tree_cache_policy(&UiTreeCachePolicy::default()).unwrap();
    assert!(
        validate_ui_tree_cache_policy(&UiTreeCachePolicy {
            persist_node_text: true,
            ..UiTreeCachePolicy::default()
        })
        .is_err()
    );
    let invalidation = TreeInvalidated {
        tree_id: tree_id.clone(),
        device_id: snapshot.device_id.clone(),
        session_id: snapshot.session_id.clone(),
        invalidated_revision: UiRevision::new(4),
        reason: TreeInvalidationReason::Navigation,
        invalidated_at: TimestampMs(21),
        replacement_revision: Some(UiRevision::new(5)),
    };
    validate_tree_invalidation(&invalidation).unwrap();
    let mut non_advancing = invalidation;
    non_advancing.replacement_revision = Some(UiRevision::new(4));
    assert_eq!(
        validate_tree_invalidation(&non_advancing),
        Err(ContractError::StaleReference)
    );
    let reference = UiNodeReference {
        device_id: snapshot.device_id.clone(),
        session_id: snapshot.session_id.clone(),
        tree_id,
        revision: snapshot.revision,
        node_id,
        expires_at: TimestampMs(100),
    };
    validate_ui_reference(&reference, &snapshot, TimestampMs(20)).unwrap();
    assert_eq!(
        validate_ui_reference(&reference, &snapshot, TimestampMs(100)),
        Err(ContractError::StaleReference)
    );
}

#[test]
fn protocol_negotiation_requires_same_major_and_overlapping_window() {
    let client_window =
        CompatibilityWindow::new(ProtocolVersion::new(1, 0), ProtocolVersion::new(1, 2)).unwrap();
    let server_window =
        CompatibilityWindow::new(ProtocolVersion::new(1, 1), ProtocolVersion::new(1, 3)).unwrap();
    assert_eq!(
        CompatibilityWindow::negotiate(
            client_window,
            ProtocolVersion::new(1, 2),
            server_window,
            ProtocolVersion::new(1, 3),
        )
        .unwrap(),
        ProtocolVersion::new(1, 2)
    );
    assert!(
        CompatibilityWindow::negotiate(
            client_window,
            ProtocolVersion::new(1, 0),
            CompatibilityWindow::new(ProtocolVersion::new(2, 0), ProtocolVersion::new(2, 0),)
                .unwrap(),
            ProtocolVersion::new(2, 0),
        )
        .is_err()
    );
}

#[test]
fn cancellation_claims_require_evidence_and_never_claim_rollback() {
    let mut result = CancelResult {
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174009").unwrap(),
        capability: CancellationSemantics::NativeConfirmed,
        outcome: CancelOutcome::BackendConfirmedCompleted,
        evidence: None,
        input_cleanup: Vec::new(),
    };
    assert_eq!(result.validate(), Err(ContractError::InvalidRequest));
    result.evidence = Some(evidence());
    result.validate().unwrap();

    result.capability = CancellationSemantics::PreDispatchOnly;
    assert_eq!(result.validate(), Err(ContractError::InvalidRequest));
    result.capability = CancellationSemantics::Unsupported;
    result.outcome = CancelOutcome::Unsupported;
    result.evidence = None;
    result.validate().unwrap();
}
