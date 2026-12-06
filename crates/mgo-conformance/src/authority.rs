use crate::audit::{
    AppendOnlyAuditSink, AuditAdmission, AuditAttribution, AuditEvent, AuditHealth,
};
use crate::final_contract::MockAuthorityScope;
use crate::model::{
    Direction, EffectConfirmation, ErrorCode, Fixture, HeldInputCleanup, OperationOutcome,
    OperationRequest, OperationResult, OperationState, WasDispatched,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const DEFAULT_CLAIM_EXPIRY_MS: u64 = 15_000;
pub const DEFAULT_CLAIM_SAFETY_MARGIN_MS: u64 = 2_000;
pub const MAX_LEASE_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimState {
    Reserved,
    Granted,
    Revoked,
    Expired,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Starting,
    Ready,
    Degraded,
    Fenced,
    Recovering,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Active,
    Released,
    Expired,
    Fenced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceState {
    Valid,
    Stale,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    Paired,
    ReplayRejected,
    Revoked,
    Expired,
    RoleDowngraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerHealth {
    Available,
    Unavailable,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityState {
    Available,
    Degraded,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimLease {
    pub claim_id: String,
    pub claim_epoch: u64,
    pub state: ClaimState,
    pub issued_at: u64,
    pub expires_at: u64,
    pub safety_margin_ms: u64,
    pub backend_exclusive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub session_id: String,
    pub session_generation: u64,
    pub fence_epoch: u64,
    pub state: SessionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub lease_id: String,
    pub actor_id: String,
    pub fence_epoch: u64,
    pub issued_at: u64,
    pub expires_at: u64,
    pub state: LeaseState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    pub surface_id: String,
    pub generation: u64,
    pub state: SurfaceState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    pub pairing_id: String,
    pub epoch: u64,
    pub state: PairingState,
    pub role: String,
    pub pinned_key_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchIntent {
    NotRecorded,
    Recorded,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyRecordState {
    InProgress,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdempotencyRecord {
    pub authority_scope: String,
    pub target_id: String,
    pub actor_id: String,
    pub idempotency_key: String,
    pub canonical_hash: String,
    pub operation_id: String,
    pub state: IdempotencyRecordState,
    pub dispatch_intent: DispatchIntent,
    pub result: Option<OperationResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueuedOperation {
    pub ledger_key: String,
    pub request: OperationRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum SubmitOutcome {
    Accepted { result: OperationResult },
    RetainedInProgress { record: IdempotencyRecord },
    RetainedTerminal { result: OperationResult },
    Error { error: ErrorCode },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockAuthority {
    pub fixture: Fixture,
    pub claim: ClaimLease,
    pub session: Session,
    pub lease: Lease,
    pub surface: Surface,
    pub pairing: Option<Pairing>,
    pub queue: VecDeque<QueuedOperation>,
    pub ledger: BTreeMap<String, IdempotencyRecord>,
    pub ledger_health: LedgerHealth,
    pub audit_health: AuditHealth,
    pub audit: AppendOnlyAuditSink,
    pub fence_journal: Vec<crate::audit::AuditRecord>,
    pub capability: CapabilityState,
    pub historical_evidence_retained: bool,
    pub held_input_cleanup: HeldInputCleanup,
    pub dispatch_count: u64,
    pub next_fence_epoch: u64,
    pub next_session_generation: u64,
}

impl MockAuthority {
    pub fn new(fixture: Fixture) -> Result<Self, ErrorCode> {
        fixture.validate()?;
        let pairing = fixture.pairing_id.as_ref().map(|pairing_id| Pairing {
            pairing_id: pairing_id.clone(),
            epoch: 1,
            state: PairingState::Paired,
            role: match fixture.direction {
                Direction::ConnectedComputer => "phone_to_computer".to_string(),
                Direction::ConnectedPhone => "computer_to_phone".to_string(),
                _ => "local".to_string(),
            },
            pinned_key_id: format!("mock:pinned-key:{}", fixture.fixture_id),
        });
        let mut audit = AppendOnlyAuditSink::new();
        audit.corrupt = false;
        Ok(Self {
            fixture,
            claim: ClaimLease {
                claim_id: format!("claim:{}", "initial"),
                claim_epoch: 1,
                state: ClaimState::Granted,
                issued_at: 0,
                expires_at: DEFAULT_CLAIM_EXPIRY_MS,
                safety_margin_ms: DEFAULT_CLAIM_SAFETY_MARGIN_MS,
                backend_exclusive: true,
            },
            session: Session {
                session_id: String::new(),
                session_generation: 1,
                fence_epoch: 1,
                state: SessionState::Ready,
            },
            lease: Lease {
                lease_id: "lease:initial".to_string(),
                actor_id: String::new(),
                fence_epoch: 1,
                issued_at: 0,
                expires_at: 5_000,
                state: LeaseState::Active,
            },
            surface: Surface {
                surface_id: String::new(),
                generation: 1,
                state: SurfaceState::Valid,
            },
            pairing,
            queue: VecDeque::new(),
            ledger: BTreeMap::new(),
            ledger_health: LedgerHealth::Available,
            audit_health: AuditHealth::default(),
            audit,
            fence_journal: Vec::new(),
            capability: CapabilityState::Available,
            historical_evidence_retained: true,
            held_input_cleanup: HeldInputCleanup::Confirmed,
            dispatch_count: 0,
            next_fence_epoch: 2,
            next_session_generation: 2,
        })
        .map(|mut authority| {
            authority.session.session_id = authority.fixture.session_id.clone();
            authority.lease.actor_id = authority.fixture.actor_id.clone();
            authority.surface.surface_id = authority.fixture.surface_id.clone();
            authority
        })
    }

    pub fn ledger_key(&self, request: &OperationRequest) -> String {
        format!(
            "{}|{}|{}|{}",
            self.fixture.authority_scope,
            self.fixture.target_id,
            request.actor_id,
            request.idempotency_key
        )
    }

    fn require_ledger_available(&self) -> Result<(), ErrorCode> {
        match self.ledger_health {
            LedgerHealth::Available => Ok(()),
            LedgerHealth::Corrupt => Err(ErrorCode::LedgerCorrupt),
            LedgerHealth::Unavailable => Err(ErrorCode::LedgerUnavailable),
        }
    }

    pub fn validate_claim(&self, now: u64) -> Result<(), ErrorCode> {
        if self.claim.state != ClaimState::Granted {
            return Err(ErrorCode::StaleClaim);
        }
        if self.claim.expires_at <= self.claim.issued_at
            || now < self.claim.issued_at
            || self.claim.safety_margin_ms == 0
        {
            return Err(ErrorCode::StaleClaim);
        }
        let safe_until = self
            .claim
            .expires_at
            .checked_sub(self.claim.safety_margin_ms)
            .ok_or(ErrorCode::StaleClaim)?;
        if now >= self.claim.expires_at {
            return Err(ErrorCode::StaleClaim);
        }
        if now >= safe_until {
            return Err(ErrorCode::OwnershipUncertain);
        }
        if !self.claim.backend_exclusive {
            return Err(ErrorCode::OwnershipUncertain);
        }
        Ok(())
    }

    pub fn validate_session(&self) -> Result<(), ErrorCode> {
        if self.session.session_id != self.fixture.session_id
            || !matches!(
                self.session.state,
                SessionState::Ready | SessionState::Degraded
            )
        {
            return Err(ErrorCode::StaleSession);
        }
        Ok(())
    }

    pub fn validate_lease(&self, actor_id: &str, now: u64) -> Result<(), ErrorCode> {
        if self.lease.actor_id != actor_id {
            return Err(ErrorCode::ActorMismatch);
        }
        if self.lease.fence_epoch != self.session.fence_epoch {
            return Err(ErrorCode::StaleFence);
        }
        if self.lease.state != LeaseState::Active {
            return Err(ErrorCode::InvalidLease);
        }
        if self.lease.expires_at <= self.lease.issued_at
            || self.lease.expires_at - self.lease.issued_at > MAX_LEASE_TTL_MS
            || now < self.lease.issued_at
        {
            return Err(ErrorCode::InvalidLease);
        }
        if now >= self.lease.expires_at {
            return Err(ErrorCode::LeaseExpired);
        }
        Ok(())
    }

    pub fn validate_surface(&self, expected_generation: u64) -> Result<(), ErrorCode> {
        if self.surface.state != SurfaceState::Valid
            || self.surface.generation != expected_generation
            || self.surface.surface_id != self.fixture.surface_id
        {
            return Err(ErrorCode::StaleReference);
        }
        Ok(())
    }

    pub fn validate_pairing(&self) -> Result<(), ErrorCode> {
        if let Some(expected_id) = &self.fixture.pairing_id {
            let pairing = self.pairing.as_ref().ok_or(ErrorCode::PermissionDenied)?;
            let expected_role = match self.fixture.direction {
                Direction::ConnectedComputer => "phone_to_computer",
                Direction::ConnectedPhone => "computer_to_phone",
                _ => "local",
            };
            if pairing.state != PairingState::Paired
                || pairing.pairing_id != *expected_id
                || pairing.role != expected_role
                || pairing.pinned_key_id.is_empty()
            {
                return Err(ErrorCode::PermissionDenied);
            }
        }
        Ok(())
    }

    pub fn validate_admission(
        &self,
        request: &OperationRequest,
        now: u64,
    ) -> Result<(), ErrorCode> {
        if request.fixture_id != self.fixture.fixture_id {
            return Err(ErrorCode::PermissionDenied);
        }
        self.validate_claim(now)?;
        self.validate_session()?;
        self.validate_lease(&request.actor_id, now)?;
        if request.expected_fence_epoch != self.session.fence_epoch {
            return Err(ErrorCode::StaleFence);
        }
        self.validate_surface(request.expected_surface_generation)?;
        self.validate_pairing()?;
        if request.actor_id != self.fixture.actor_id {
            return Err(ErrorCode::ActorMismatch);
        }
        let deadline = request
            .submitted_at
            .checked_add(request.deadline_ms)
            .ok_or(ErrorCode::DeadlineExceeded)?;
        if request.deadline_ms == 0 || now >= deadline {
            return Err(ErrorCode::DeadlineExceeded);
        }
        if self.capability == CapabilityState::Unsupported {
            return Err(ErrorCode::UnsupportedCapability);
        }
        if self.capability == CapabilityState::Degraded
            && self.held_input_cleanup != HeldInputCleanup::Confirmed
        {
            return Err(ErrorCode::CapabilityUnavailable);
        }
        Ok(())
    }

    pub fn submit(&mut self, request: OperationRequest, now: u64) -> SubmitOutcome {
        if request.fixture_id != self.fixture.fixture_id {
            return SubmitOutcome::Error {
                error: ErrorCode::PermissionDenied,
            };
        }
        if let Err(error) = self.require_ledger_available() {
            return SubmitOutcome::Error { error };
        }
        let key = self.ledger_key(&request);
        // Retained-result lookup is read-only and intentionally precedes fresh
        // claim/session/fence validation. A restart, handoff, or reconnect must
        // return the original result rather than rejecting or redispatching it.
        if let Some(record) = self.ledger.get(&key) {
            if record.canonical_hash != request.canonical_hash {
                return SubmitOutcome::Error {
                    error: ErrorCode::IdempotencyConflict,
                };
            }
            return match (&record.state, &record.result) {
                (IdempotencyRecordState::InProgress, _) => SubmitOutcome::RetainedInProgress {
                    record: record.clone(),
                },
                (IdempotencyRecordState::Terminal, Some(result)) => {
                    SubmitOutcome::RetainedTerminal {
                        result: result.clone(),
                    }
                }
                (IdempotencyRecordState::Terminal, None) => SubmitOutcome::Error {
                    error: ErrorCode::LedgerCorrupt,
                },
            };
        }
        if let Err(error) = self.validate_admission(&request, now) {
            return SubmitOutcome::Error { error };
        }
        if self.audit.corrupt
            || self.audit_health.main_sink != crate::audit::AuditSinkState::Available
            || !self.audit_health.normal_mutation_admission
        {
            return SubmitOutcome::Error {
                error: ErrorCode::AuditUnavailable,
            };
        }
        let result = OperationResult {
            operation_id: request.operation_id.clone(),
            state: OperationState::Accepted,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::False,
            lease_invalidated: false,
            error: None,
            accepted_at: request.submitted_at,
            dispatched_at: None,
            finished_at: None,
            reconciled_at: None,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: crate::model::DeliveryDisposition::NotDelivered,
            held_input_cleanup: self.held_input_cleanup,
        };
        let record = IdempotencyRecord {
            authority_scope: self.fixture.authority_scope.clone(),
            target_id: self.fixture.target_id.clone(),
            actor_id: request.actor_id.clone(),
            idempotency_key: request.idempotency_key.clone(),
            canonical_hash: request.canonical_hash.clone(),
            operation_id: request.operation_id.clone(),
            state: IdempotencyRecordState::InProgress,
            dispatch_intent: DispatchIntent::NotRecorded,
            result: Some(result.clone()),
        };
        if let Err(error) = self.append_audit(
            now,
            AuditEvent::OperationAdmitted {
                operation_id: request.operation_id.clone(),
                action_kind: request.action_kind.clone(),
                sensitive: request.sensitive,
            },
        ) {
            return SubmitOutcome::Error { error };
        }
        self.ledger.insert(key.clone(), record);
        self.queue.push_back(QueuedOperation {
            ledger_key: key,
            request,
        });
        SubmitOutcome::Accepted { result }
    }

    pub fn dispatch_next(&mut self, now: u64) -> Result<Option<OperationResult>, ErrorCode> {
        self.require_ledger_available()?;
        let Some(queued) = self.queue.front().cloned() else {
            return Ok(None);
        };
        self.validate_admission(&queued.request, now)?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let record = self
            .ledger
            .get(&queued.ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::NotRecorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::False)
        {
            return Err(ErrorCode::LedgerCorrupt);
        }
        self.append_audit(
            now,
            AuditEvent::OperationDispatched {
                operation_id: queued.request.operation_id.clone(),
            },
        )?;
        let queued = self.queue.pop_front().ok_or(ErrorCode::InvalidRequest)?;
        let result = OperationResult {
            operation_id: queued.request.operation_id.clone(),
            state: OperationState::Dispatched,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: None,
            accepted_at: queued.request.submitted_at,
            dispatched_at: Some(now),
            finished_at: None,
            reconciled_at: None,
            effect_confirmation: EffectConfirmation::Pending,
            delivery_disposition: crate::model::DeliveryDisposition::DeliveredUnverified,
            held_input_cleanup: self.held_input_cleanup,
        };
        let record = self
            .ledger
            .get_mut(&queued.ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.dispatch_intent = DispatchIntent::Recorded;
        record.result = Some(result.clone());
        self.dispatch_count += 1;
        Ok(Some(result))
    }

    pub fn complete(&mut self, ledger_key: &str, now: u64) -> Result<OperationResult, ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let record = self
            .ledger
            .get(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::Recorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::True)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
        result.state = OperationState::Completed;
        result.outcome = OperationOutcome::Completed;
        result.was_dispatched = WasDispatched::True;
        result.finished_at = Some(now);
        result.effect_confirmation = EffectConfirmation::Confirmed;
        result.delivery_disposition = crate::model::DeliveryDisposition::DeliveredVerified;
        self.append_audit(
            now,
            AuditEvent::OperationResult {
                operation_id: result.operation_id.clone(),
                state: result.state,
                outcome: result.outcome,
                error: result.error,
            },
        )?;
        let record = self
            .ledger
            .get_mut(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.state = IdempotencyRecordState::Terminal;
        record.result = Some(result.clone());
        Ok(result)
    }

    pub fn cancel_before_dispatch(
        &mut self,
        ledger_key: &str,
        now: u64,
    ) -> Result<OperationResult, ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let position = self
            .queue
            .iter()
            .position(|queued| queued.ledger_key == ledger_key)
            .ok_or(ErrorCode::InvalidRequest)?;
        let record = self
            .ledger
            .get(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::NotRecorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::False)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
        result.state = OperationState::CancelledBeforeDispatch;
        result.outcome = OperationOutcome::NotDispatched;
        result.was_dispatched = WasDispatched::False;
        result.finished_at = Some(now);
        result.delivery_disposition = crate::model::DeliveryDisposition::NotDelivered;
        result.effect_confirmation = EffectConfirmation::NotObserved;
        result.held_input_cleanup = self.held_input_cleanup;
        self.append_audit(
            now,
            AuditEvent::OperationResult {
                operation_id: result.operation_id.clone(),
                state: result.state,
                outcome: result.outcome,
                error: result.error,
            },
        )?;
        self.queue.remove(position);
        let record = self
            .ledger
            .get_mut(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.state = IdempotencyRecordState::Terminal;
        record.result = Some(result.clone());
        Ok(result)
    }

    pub fn cancel_after_dispatch(
        &mut self,
        ledger_key: &str,
        now: u64,
    ) -> Result<OperationResult, ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let record = self
            .ledger
            .get(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::Recorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::True)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
        result.state = OperationState::CancelRequested;
        result.outcome = OperationOutcome::Pending;
        result.finished_at = None;
        result.delivery_disposition = crate::model::DeliveryDisposition::DeliveredUnverified;
        result.held_input_cleanup = self.held_input_cleanup;
        self.append_audit(
            now,
            AuditEvent::OperationResult {
                operation_id: result.operation_id.clone(),
                state: result.state,
                outcome: result.outcome,
                error: result.error,
            },
        )?;
        let record = self
            .ledger
            .get_mut(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.result = Some(result.clone());
        Ok(result)
    }

    pub fn timeout_before_dispatch(
        &mut self,
        ledger_key: &str,
        now: u64,
    ) -> Result<OperationResult, ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let position = self
            .queue
            .iter()
            .position(|queued| queued.ledger_key == ledger_key)
            .ok_or(ErrorCode::InvalidRequest)?;
        let record = self
            .ledger
            .get(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::NotRecorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::False)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
        result.state = OperationState::TimedOutBeforeDispatch;
        result.outcome = OperationOutcome::NotDispatched;
        result.was_dispatched = WasDispatched::False;
        result.finished_at = Some(now);
        result.delivery_disposition = crate::model::DeliveryDisposition::NotDelivered;
        result.effect_confirmation = EffectConfirmation::NotObserved;
        self.append_audit(
            now,
            AuditEvent::OperationResult {
                operation_id: result.operation_id.clone(),
                state: result.state,
                outcome: result.outcome,
                error: result.error,
            },
        )?;
        self.queue.remove(position);
        let record = self
            .ledger
            .get_mut(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.state = IdempotencyRecordState::Terminal;
        record.result = Some(result.clone());
        Ok(result)
    }

    pub fn timeout_after_dispatch(
        &mut self,
        ledger_key: &str,
        now: u64,
    ) -> Result<OperationResult, ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        let record = self
            .ledger
            .get(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        if record.state != IdempotencyRecordState::InProgress
            || record.dispatch_intent != DispatchIntent::Recorded
            || record.result.as_ref().map(|result| result.was_dispatched)
                != Some(WasDispatched::True)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
        result.state = OperationState::OutcomeUnknown;
        result.outcome = OperationOutcome::Unknown;
        result.was_dispatched = WasDispatched::Unknown;
        result.lease_invalidated = true;
        result.error = Some(ErrorCode::OutcomeUnknown);
        result.finished_at = None;
        result.reconciled_at = Some(now);
        result.effect_confirmation = EffectConfirmation::Unknown;
        result.delivery_disposition = crate::model::DeliveryDisposition::Unknown;
        self.append_audit(
            now,
            AuditEvent::OperationResult {
                operation_id: result.operation_id.clone(),
                state: result.state,
                outcome: result.outcome,
                error: result.error,
            },
        )?;
        let record = self
            .ledger
            .get_mut(ledger_key)
            .ok_or(ErrorCode::LedgerCorrupt)?;
        record.state = IdempotencyRecordState::Terminal;
        record.dispatch_intent = DispatchIntent::Unknown;
        record.result = Some(result.clone());
        Ok(result)
    }

    pub fn restart(&mut self, now: u64) -> Result<(), ErrorCode> {
        self.require_ledger_available()?;
        let journaled_fences: BTreeSet<String> = self
            .audit
            .records
            .iter()
            .chain(self.fence_journal.iter())
            .filter_map(|record| match &record.event {
                AuditEvent::OperationResult {
                    operation_id,
                    state: OperationState::Fenced,
                    outcome: OperationOutcome::NotDispatched,
                    ..
                } => Some(operation_id.clone()),
                _ => None,
            })
            .collect();
        let mut recovered = Vec::new();
        for (key, record) in &self.ledger {
            if record.state != IdempotencyRecordState::InProgress {
                continue;
            }
            let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
            match record.dispatch_intent {
                DispatchIntent::NotRecorded => {
                    if result.was_dispatched != WasDispatched::False {
                        return Err(ErrorCode::LedgerCorrupt);
                    }
                    if journaled_fences.contains(&result.operation_id) {
                        result.state = OperationState::Fenced;
                        result.outcome = OperationOutcome::NotDispatched;
                        result.error = Some(ErrorCode::StaleFence);
                    } else {
                        result.state = OperationState::Failed;
                        result.outcome = OperationOutcome::FailedNoEffect;
                        result.error = Some(ErrorCode::BackendDisconnected);
                    }
                    result.was_dispatched = WasDispatched::False;
                    result.lease_invalidated = true;
                    result.finished_at = Some(now);
                    result.reconciled_at = None;
                    result.effect_confirmation = EffectConfirmation::NotObserved;
                    result.delivery_disposition = crate::model::DeliveryDisposition::NotDelivered;
                    recovered.push((key.clone(), result, DispatchIntent::NotRecorded));
                }
                DispatchIntent::Recorded => {
                    if result.was_dispatched != WasDispatched::True {
                        return Err(ErrorCode::LedgerCorrupt);
                    }
                    result.state = OperationState::OutcomeUnknown;
                    result.outcome = OperationOutcome::Unknown;
                    result.was_dispatched = WasDispatched::Unknown;
                    result.lease_invalidated = true;
                    result.error = Some(ErrorCode::OutcomeUnknown);
                    result.finished_at = None;
                    result.reconciled_at = Some(now);
                    result.effect_confirmation = EffectConfirmation::Unknown;
                    result.delivery_disposition = crate::model::DeliveryDisposition::Unknown;
                    recovered.push((key.clone(), result, DispatchIntent::Unknown));
                }
                DispatchIntent::Unknown => {
                    result.state = OperationState::OutcomeUnknown;
                    result.outcome = OperationOutcome::Unknown;
                    result.was_dispatched = WasDispatched::Unknown;
                    result.lease_invalidated = true;
                    result.error = Some(ErrorCode::OutcomeUnknown);
                    result.finished_at = None;
                    result.reconciled_at = Some(now);
                    result.effect_confirmation = EffectConfirmation::Unknown;
                    result.delivery_disposition = crate::model::DeliveryDisposition::Unknown;
                    recovered.push((key.clone(), result, DispatchIntent::Unknown));
                }
            }
        }
        self.append_audit(
            now,
            AuditEvent::BackendRestart {
                backend_instance_id: self.fixture.target_id.clone(),
            },
        )?;
        for (_, result, _) in &recovered {
            self.append_audit(
                now,
                AuditEvent::OperationResult {
                    operation_id: result.operation_id.clone(),
                    state: result.state,
                    outcome: result.outcome,
                    error: result.error,
                },
            )?;
        }
        self.claim.state = ClaimState::Uncertain;
        self.session.state = SessionState::Recovering;
        self.lease.state = LeaseState::Fenced;
        self.surface.state = SurfaceState::Stale;
        self.queue.clear();
        for (key, result, dispatch_intent) in recovered {
            let record = self.ledger.get_mut(&key).ok_or(ErrorCode::LedgerCorrupt)?;
            record.state = IdempotencyRecordState::Terminal;
            record.dispatch_intent = dispatch_intent;
            record.result = Some(result);
        }
        Ok(())
    }

    pub fn recover(&mut self, now: u64) -> Result<(), ErrorCode> {
        self.require_ledger_available()?;
        if !self.queue.is_empty() {
            return Err(ErrorCode::OwnershipUncertain);
        }
        let claim_epoch = self
            .claim
            .claim_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let claim_expires_at = now
            .checked_add(DEFAULT_CLAIM_EXPIRY_MS)
            .ok_or(ErrorCode::InvalidRequest)?;
        let next_fence_epoch = self
            .session
            .fence_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let following_fence_epoch = next_fence_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let session_generation = self
            .next_session_generation
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let lease_expires_at = now.checked_add(5_000).ok_or(ErrorCode::InvalidRequest)?;
        let surface_generation = self
            .surface
            .generation
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        self.append_audit(
            now,
            AuditEvent::RecoveryDecision {
                decision: crate::audit::RecoveryDecision::Ready,
            },
        )?;
        self.claim.state = ClaimState::Granted;
        self.claim.claim_epoch = claim_epoch;
        self.claim.issued_at = now;
        self.claim.expires_at = claim_expires_at;
        self.claim.backend_exclusive = true;
        self.next_fence_epoch = self.next_fence_epoch.max(following_fence_epoch);
        self.session.fence_epoch = next_fence_epoch;
        self.session.session_generation = session_generation;
        self.next_session_generation = session_generation;
        self.session.state = SessionState::Ready;
        self.lease = Lease {
            lease_id: format!("lease:recovered:{session_generation}"),
            actor_id: self.fixture.actor_id.clone(),
            fence_epoch: next_fence_epoch,
            issued_at: now,
            expires_at: lease_expires_at,
            state: LeaseState::Active,
        };
        self.surface.state = SurfaceState::Valid;
        self.surface.generation = surface_generation;
        Ok(())
    }

    pub fn handoff(&mut self, now: u64) -> Result<(), ErrorCode> {
        self.require_ledger_available()?;
        let session_generation = self
            .next_session_generation
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let lease_expires_at = now.checked_add(5_000).ok_or(ErrorCode::InvalidRequest)?;
        let surface_generation = self
            .surface
            .generation
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        self.advance_fence(now)?;
        self.session.session_generation = session_generation;
        self.next_session_generation = session_generation;
        self.session.state = SessionState::Ready;
        self.lease = Lease {
            lease_id: format!("lease:handoff:{session_generation}"),
            actor_id: self.fixture.actor_id.clone(),
            fence_epoch: self.session.fence_epoch,
            issued_at: now,
            expires_at: lease_expires_at,
            state: LeaseState::Active,
        };
        self.surface.generation = surface_generation;
        self.surface.state = SurfaceState::Valid;
        Ok(())
    }

    pub fn reconnect(&mut self, now: u64) -> Result<(), ErrorCode> {
        self.restart(now)?;
        self.recover(now)
    }

    pub fn advance_fence(&mut self, now: u64) -> Result<(), ErrorCode> {
        self.require_ledger_available()?;
        if self.audit_admission(true, false) != AuditAdmission::Allowed {
            return Err(ErrorCode::AuditUnavailable);
        }
        self.advance_fence_internal(now, true)
    }

    fn queued_fence_results(&self, now: u64) -> Result<Vec<(String, OperationResult)>, ErrorCode> {
        let mut results = Vec::with_capacity(self.queue.len());
        for queued in &self.queue {
            let record = self
                .ledger
                .get(&queued.ledger_key)
                .ok_or(ErrorCode::LedgerCorrupt)?;
            if record.state != IdempotencyRecordState::InProgress
                || record.dispatch_intent != DispatchIntent::NotRecorded
                || record.result.as_ref().map(|result| result.was_dispatched)
                    != Some(WasDispatched::False)
            {
                return Err(ErrorCode::LedgerCorrupt);
            }
            let mut result = record.result.clone().ok_or(ErrorCode::LedgerCorrupt)?;
            result.state = OperationState::Fenced;
            result.outcome = OperationOutcome::NotDispatched;
            result.was_dispatched = WasDispatched::False;
            result.lease_invalidated = true;
            result.error = Some(ErrorCode::StaleFence);
            result.finished_at = Some(now);
            result.reconciled_at = None;
            result.effect_confirmation = EffectConfirmation::NotObserved;
            result.delivery_disposition = crate::model::DeliveryDisposition::NotDelivered;
            result.held_input_cleanup = self.held_input_cleanup;
            results.push((queued.ledger_key.clone(), result));
        }
        Ok(results)
    }

    fn queued_fence_results_from_requests(
        &self,
        now: u64,
    ) -> Result<Vec<(String, OperationResult)>, ErrorCode> {
        let mut results = Vec::with_capacity(self.queue.len());
        for queued in &self.queue {
            if now < queued.request.submitted_at {
                return Err(ErrorCode::InvalidRequest);
            }
            results.push((
                queued.ledger_key.clone(),
                OperationResult {
                    operation_id: queued.request.operation_id.clone(),
                    state: OperationState::Fenced,
                    outcome: OperationOutcome::NotDispatched,
                    was_dispatched: WasDispatched::False,
                    lease_invalidated: true,
                    error: Some(ErrorCode::StaleFence),
                    accepted_at: queued.request.submitted_at,
                    dispatched_at: None,
                    finished_at: Some(now),
                    reconciled_at: None,
                    effect_confirmation: EffectConfirmation::NotObserved,
                    delivery_disposition: crate::model::DeliveryDisposition::NotDelivered,
                    held_input_cleanup: self.held_input_cleanup,
                },
            ));
        }
        Ok(results)
    }

    fn append_fence_journal_record(
        &mut self,
        now: u64,
        event: AuditEvent,
    ) -> Result<(), ErrorCode> {
        let sequence = u64::try_from(self.fence_journal.len())
            .map_err(|_| ErrorCode::FenceJournalUnavailable)?
            .checked_add(1)
            .ok_or(ErrorCode::FenceJournalUnavailable)?;
        let record = self.make_audit_record(
            now,
            event,
            sequence,
            &format!("fence-journal:{}", self.fixture.fixture_id),
        );
        record.validate()?;
        self.fence_journal.push(record);
        Ok(())
    }

    fn advance_fence_internal(
        &mut self,
        now: u64,
        append_to_main_sink: bool,
    ) -> Result<(), ErrorCode> {
        let next = self
            .session
            .fence_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let following = next.checked_add(1).ok_or(ErrorCode::InvalidRequest)?;
        let event = AuditEvent::FenceAdvanced {
            previous_fence_epoch: next - 1,
            fence_epoch: next,
            journaled: true,
        };
        let ledger_available = self.ledger_health == LedgerHealth::Available;
        let queued_results = if ledger_available {
            self.queued_fence_results(now)?
        } else {
            self.queued_fence_results_from_requests(now)?
        };
        if append_to_main_sink {
            for (_, result) in &queued_results {
                self.append_audit(
                    now,
                    AuditEvent::OperationResult {
                        operation_id: result.operation_id.clone(),
                        state: result.state,
                        outcome: result.outcome,
                        error: result.error,
                    },
                )?;
            }
            self.append_audit(now, event)?;
        } else {
            for (_, result) in &queued_results {
                self.append_fence_journal_record(
                    now,
                    AuditEvent::OperationResult {
                        operation_id: result.operation_id.clone(),
                        state: result.state,
                        outcome: result.outcome,
                        error: result.error,
                    },
                )?;
            }
            self.append_fence_journal_record(now, event)?;
        }
        if ledger_available {
            for (key, result) in queued_results {
                let record = self.ledger.get_mut(&key).ok_or(ErrorCode::LedgerCorrupt)?;
                record.state = IdempotencyRecordState::Terminal;
                record.result = Some(result);
            }
        }
        self.session.fence_epoch = next;
        self.next_fence_epoch = self.next_fence_epoch.max(following);
        self.lease.state = LeaseState::Fenced;
        self.queue.clear();
        Ok(())
    }

    pub fn emergency_fence(
        &mut self,
        now: u64,
    ) -> Result<crate::policy::EmergencyFenceDecision, ErrorCode> {
        let admission = self.audit_admission(true, true);
        let append_to_main_sink = match admission {
            AuditAdmission::Denied => {
                return Ok(crate::policy::EmergencyFenceDecision::Degraded {
                    error: ErrorCode::FenceJournalUnavailable,
                    fence_advanced: false,
                });
            }
            AuditAdmission::Allowed => true,
            AuditAdmission::FenceJournalOnly => false,
        };
        let previous = self.session.fence_epoch;
        self.advance_fence_internal(now, append_to_main_sink)?;
        Ok(crate::policy::EmergencyFenceDecision::Fenced {
            previous_fence_epoch: previous,
            fence_epoch: self.session.fence_epoch,
            journaled: true,
        })
    }

    pub fn audit_admission(
        &self,
        mutating: bool,
        emergency_fence_or_takeover: bool,
    ) -> AuditAdmission {
        crate::audit::audit_admission(mutating, emergency_fence_or_takeover, self.audit_health)
    }

    pub fn append_audit(&mut self, now: u64, event: AuditEvent) -> Result<(), ErrorCode> {
        if self.audit.corrupt
            || self.audit_health.main_sink != crate::audit::AuditSinkState::Available
        {
            return Err(ErrorCode::AuditUnavailable);
        }
        let sequence = u64::try_from(self.audit.records.len())
            .map_err(|_| ErrorCode::AuditUnavailable)?
            .checked_add(1)
            .ok_or(ErrorCode::AuditUnavailable)?;
        let record = self.make_audit_record(
            now,
            event,
            sequence,
            &format!("audit:{}", self.fixture.fixture_id),
        );
        self.audit.append(record)
    }

    fn make_audit_record(
        &self,
        now: u64,
        event: AuditEvent,
        sequence: u64,
        event_id_prefix: &str,
    ) -> crate::audit::AuditRecord {
        let attribution = match self.fixture.direction {
            Direction::ConnectedComputer => AuditAttribution::remote(
                &self.fixture.actor_id,
                &format!("app:{}", self.fixture.fixture_id),
                self.fixture
                    .desktop_authority
                    .as_deref()
                    .unwrap_or("mock:computer"),
                &format!("remote-principal:{}", self.fixture.fixture_id),
            )
            .with_human(&format!("human:{}", self.fixture.fixture_id)),
            _ => AuditAttribution::local(&self.fixture.actor_id),
        };
        crate::audit::AuditRecord {
            schema: "mgo.audit.v1".to_string(),
            event_id: format!("{event_id_prefix}:{sequence}"),
            sequence,
            occurred_at: now,
            fixture_id: self.fixture.fixture_id.clone(),
            mode: self.fixture.mode,
            direction: self.fixture.direction,
            attribution,
            event,
        }
    }

    pub fn demote_capability(&mut self) {
        self.capability = CapabilityState::Degraded;
        self.historical_evidence_retained = true;
    }

    pub fn mark_held_input_cleanup(&mut self, cleanup: HeldInputCleanup) {
        self.held_input_cleanup = cleanup;
        if cleanup != HeldInputCleanup::Confirmed {
            self.capability = CapabilityState::Degraded;
        }
    }

    pub fn set_pairing_state(&mut self, state: PairingState) {
        if let Some(pairing) = self.pairing.as_mut() {
            pairing.state = state;
        }
    }

    pub fn set_surface_state(&mut self, state: SurfaceState) {
        self.surface.state = state;
    }

    pub fn current_result(&self, ledger_key: &str) -> Option<&OperationResult> {
        self.ledger
            .get(ledger_key)
            .and_then(|record| record.result.as_ref())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteLeaseState {
    Active,
    Expired,
    Fenced,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteLeaseAction {
    Act,
    Observe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLeaseCapabilities {
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub target_session_generation: u64,
    pub capability_ids: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLeasePolicy {
    pub authority_scope: MockAuthorityScope,
    pub allowed_actions: BTreeSet<RemoteLeaseAction>,
}

/// Typed direction-D lease. The lease is subordinate to the target-scoped
/// authority and binds pairing, remote principal, session, claim, fence,
/// capability, and policy identities rather than inventing a phone device ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLease {
    pub lease_id: String,
    pub computer_daemon_id: String,
    pub pairing_id: String,
    pub origin_peer_id: String,
    pub remote_principal_id: String,
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub target_session_generation: u64,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub allowed_actions: BTreeSet<RemoteLeaseAction>,
    pub issued_at: u64,
    pub expires_at: u64,
    pub capabilities: RemoteLeaseCapabilities,
    pub policy: RemoteLeasePolicy,
    pub state: RemoteLeaseState,
    pub endpoint_owner: String,
    pub session_owner: String,
}

impl RemoteLease {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        self.authority_scope.validate()?;
        if self.lease_id.is_empty()
            || self.computer_daemon_id.is_empty()
            || self.pairing_id.is_empty()
            || self.origin_peer_id.is_empty()
            || self.remote_principal_id.is_empty()
            || self.target_session_id.is_empty()
            || self.claim_id.is_empty()
            || self.target_session_generation == 0
            || self.claim_epoch == 0
            || self.fence_epoch == 0
            || self.authority_scope.control_direction != Direction::ConnectedComputer
            || self.authority_scope.target_kind != crate::model::TargetKind::DesktopApp
            || self.authority_scope.pairing_id.as_deref() != Some(self.pairing_id.as_str())
            || self.authority_scope.origin_peer_id.as_deref() != Some(self.origin_peer_id.as_str())
            || self.authority_scope.remote_principal_id.as_deref()
                != Some(self.remote_principal_id.as_str())
            || self.authority_scope.remote_session_generation
                != Some(self.target_session_generation)
            || self.capabilities.authority_scope != self.authority_scope
            || self.capabilities.target_session_id != self.target_session_id
            || self.capabilities.target_session_generation != self.target_session_generation
            || self.policy.authority_scope != self.authority_scope
            || !self.allowed_actions.is_subset(&self.policy.allowed_actions)
            || self.issued_at >= self.expires_at
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    pub fn is_valid_at(&self, now: u64, expected_fence_epoch: u64) -> Result<(), ErrorCode> {
        self.validate()?;
        if self.state != RemoteLeaseState::Active || self.fence_epoch != expected_fence_epoch {
            return Err(ErrorCode::InvalidLease);
        }
        if now < self.issued_at {
            return Err(ErrorCode::InvalidLease);
        }
        if now >= self.expires_at {
            return Err(ErrorCode::LeaseExpired);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteTargetActionEnvelope {
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub target_session_generation: u64,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub remote_lease_id: Option<String>,
    pub action: RemoteLeaseAction,
}

impl RemoteTargetActionEnvelope {
    pub fn validate_with_lease(&self, lease: &RemoteLease, now: u64) -> Result<(), ErrorCode> {
        if self.authority_scope.control_direction != Direction::ConnectedComputer
            || self.remote_lease_id.as_deref() != Some(lease.lease_id.as_str())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        lease.is_valid_at(now, self.fence_epoch)?;
        if self.authority_scope != lease.authority_scope
            || self.target_session_id != lease.target_session_id
            || self.target_session_generation != lease.target_session_generation
            || self.claim_id != lease.claim_id
            || self.claim_epoch != lease.claim_epoch
            || !lease.allowed_actions.contains(&self.action)
        {
            return Err(ErrorCode::PermissionDenied);
        }
        Ok(())
    }
}

/// Fake WP4b-owned peer endpoint. The computer daemon remains the sole desktop
/// authority; the phone can request routing but can never dispatch directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDesktopBridge {
    pub fixture: Fixture,
    pub lease: RemoteLease,
}

impl RemoteDesktopBridge {
    pub fn new(fixture: Fixture) -> Result<Self, ErrorCode> {
        fixture.validate()?;
        if fixture.direction != Direction::ConnectedComputer {
            return Err(ErrorCode::InvalidRequest);
        }
        let computer_daemon_id = fixture
            .desktop_authority
            .clone()
            .ok_or(ErrorCode::InvalidRequest)?;
        let pairing_id = fixture
            .pairing_id
            .clone()
            .ok_or(ErrorCode::InvalidRequest)?;
        let origin_peer_id = format!("peer:{}", fixture.fixture_id);
        let remote_principal_id = format!("remote-principal:{}", fixture.fixture_id);
        let authority_scope = MockAuthorityScope {
            target_lineage_id: fixture.target_lineage_id.clone(),
            target_id: fixture.target_id.clone(),
            target_kind: fixture.target_kind,
            deployment_mode: fixture.mode,
            control_direction: fixture.direction,
            device_id: fixture.device_id.clone(),
            app_id: fixture.app_id.clone(),
            surface_id: fixture.target_surface_id.clone(),
            origin_peer_id: Some(origin_peer_id.clone()),
            pairing_id: Some(pairing_id.clone()),
            remote_principal_id: Some(remote_principal_id.clone()),
            remote_session_generation: Some(1),
        };
        authority_scope.validate()?;
        let capabilities = RemoteLeaseCapabilities {
            authority_scope: authority_scope.clone(),
            target_session_id: fixture.session_id.clone(),
            target_session_generation: 1,
            capability_ids: ["mock:desktop-act".into()].into_iter().collect(),
        };
        let policy = RemoteLeasePolicy {
            authority_scope: authority_scope.clone(),
            allowed_actions: [RemoteLeaseAction::Act, RemoteLeaseAction::Observe]
                .into_iter()
                .collect(),
        };
        let lease = RemoteLease {
            lease_id: "remote-lease:initial".to_string(),
            computer_daemon_id,
            pairing_id,
            origin_peer_id,
            remote_principal_id,
            authority_scope,
            target_session_id: fixture.session_id.clone(),
            target_session_generation: 1,
            claim_id: "claim:remote:initial".to_string(),
            claim_epoch: 1,
            fence_epoch: 1,
            allowed_actions: [RemoteLeaseAction::Act].into_iter().collect(),
            issued_at: 0,
            expires_at: 5_000,
            capabilities,
            policy,
            state: RemoteLeaseState::Active,
            endpoint_owner: "wp4b".to_string(),
            session_owner: "wp4b".to_string(),
        };
        lease.validate()?;
        Ok(Self { fixture, lease })
    }

    pub fn route(&self, caller: &str, now: u64) -> Result<(), ErrorCode> {
        self.route_at_fence(caller, now, self.lease.fence_epoch)
    }

    pub fn route_at_fence(
        &self,
        caller: &str,
        now: u64,
        expected_fence_epoch: u64,
    ) -> Result<(), ErrorCode> {
        if caller != self.lease.computer_daemon_id {
            return Err(ErrorCode::PermissionDenied);
        }
        if self.lease.endpoint_owner != "wp4b" || self.lease.session_owner != "wp4b" {
            return Err(ErrorCode::PermissionDenied);
        }
        self.lease.is_valid_at(now, expected_fence_epoch)
    }

    pub fn fence(&mut self) -> Result<(), ErrorCode> {
        self.lease.fence_epoch = self
            .lease
            .fence_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        self.lease.state = RemoteLeaseState::Fenced;
        Ok(())
    }

    pub fn reconnect(&mut self, now: u64) -> Result<(), ErrorCode> {
        if self.lease.endpoint_owner != "wp4b" || self.lease.session_owner != "wp4b" {
            return Err(ErrorCode::PermissionDenied);
        }
        let next_fence = self
            .lease
            .fence_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let expires_at = now.checked_add(5_000).ok_or(ErrorCode::InvalidRequest)?;
        let next_session_generation = self
            .lease
            .target_session_generation
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let next_claim_epoch = self
            .lease
            .claim_epoch
            .checked_add(1)
            .ok_or(ErrorCode::InvalidRequest)?;
        let mut authority_scope = self.lease.authority_scope.clone();
        authority_scope.remote_session_generation = Some(next_session_generation);
        let mut capabilities = self.lease.capabilities.clone();
        capabilities.authority_scope = authority_scope.clone();
        capabilities.target_session_generation = next_session_generation;
        let mut policy = self.lease.policy.clone();
        policy.authority_scope = authority_scope.clone();
        self.lease = RemoteLease {
            lease_id: format!("remote-lease:reconnect:{next_fence}"),
            computer_daemon_id: self.lease.computer_daemon_id.clone(),
            pairing_id: self.lease.pairing_id.clone(),
            origin_peer_id: self.lease.origin_peer_id.clone(),
            remote_principal_id: self.lease.remote_principal_id.clone(),
            authority_scope,
            target_session_id: self.lease.target_session_id.clone(),
            target_session_generation: next_session_generation,
            claim_id: format!("claim:remote:reconnect:{next_fence}"),
            claim_epoch: next_claim_epoch,
            fence_epoch: next_fence,
            allowed_actions: self.lease.allowed_actions.clone(),
            issued_at: now,
            expires_at,
            capabilities,
            policy,
            state: RemoteLeaseState::Active,
            endpoint_owner: "wp4b".to_string(),
            session_owner: "wp4b".to_string(),
        };
        self.lease.validate()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::FixtureSet;

    fn request(fixture: &Fixture, key: &str) -> OperationRequest {
        OperationRequest {
            operation_id: format!("op:{key}"),
            fixture_id: fixture.fixture_id.clone(),
            actor_id: fixture.actor_id.clone(),
            idempotency_key: key.to_string(),
            canonical_hash: format!("hash:{key}"),
            action_kind: "tap".to_string(),
            sensitive: false,
            submitted_at: 0,
            deadline_ms: 1_000,
            expected_fence_epoch: 1,
            expected_surface_generation: 1,
        }
    }

    #[test]
    fn duplicate_key_never_dispatches_twice() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "one");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        authority.dispatch_next(1).unwrap().unwrap();
        let before = authority.dispatch_count;
        assert!(matches!(
            authority.submit(request, 2),
            SubmitOutcome::RetainedInProgress { .. }
        ));
        assert_eq!(authority.dispatch_count, before);
    }

    #[test]
    fn remote_phone_cannot_dispatch_directly() {
        let set = FixtureSet::standard();
        let fixture = set.get("computer-daemon-paired-alpha").unwrap();
        let bridge = RemoteDesktopBridge::new(fixture.clone()).unwrap();
        assert_eq!(
            bridge.route(&fixture.actor_id, 0),
            Err(ErrorCode::PermissionDenied)
        );
        assert!(bridge.route(&bridge.lease.computer_daemon_id, 0).is_ok());
    }

    #[test]
    fn completion_cannot_fabricate_a_dispatch() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "not-dispatched");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        let key = authority.ledger_key(&request);
        assert_eq!(authority.complete(&key, 1), Err(ErrorCode::InvalidRequest));
        assert_eq!(authority.dispatch_count, 0);
    }

    #[test]
    fn emergency_fence_uses_reserved_journal_when_main_sink_is_down() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        authority.audit_health.main_sink = crate::audit::AuditSinkState::Unavailable;
        let decision = authority.emergency_fence(1).unwrap();
        assert!(matches!(
            decision,
            crate::policy::EmergencyFenceDecision::Fenced {
                journaled: true,
                ..
            }
        ));
        assert_eq!(authority.fence_journal.len(), 1);
        assert!(authority.audit.records.is_empty());
    }

    #[test]
    fn recovery_never_revives_a_revoked_pairing() {
        let set = FixtureSet::standard();
        let fixture = set.get("phone-connected-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        authority.set_pairing_state(PairingState::Revoked);
        authority.restart(1).unwrap();
        authority.recover(2).unwrap();
        assert_eq!(
            authority.validate_pairing(),
            Err(ErrorCode::PermissionDenied)
        );
    }

    #[test]
    fn recovery_fails_closed_when_ledger_is_unavailable() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        authority.ledger_health = LedgerHealth::Unavailable;
        assert_eq!(authority.recover(1), Err(ErrorCode::LedgerUnavailable));
    }

    #[test]
    fn ledger_outage_blocks_dispatch_and_completion() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "ledger-mutation");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        let key = authority.ledger_key(&request);
        authority.ledger_health = LedgerHealth::Unavailable;
        assert_eq!(
            authority.dispatch_next(1),
            Err(ErrorCode::LedgerUnavailable)
        );
        assert_eq!(
            authority.complete(&key, 1),
            Err(ErrorCode::LedgerUnavailable)
        );
        assert_eq!(authority.dispatch_count, 0);
        assert_eq!(authority.queue.len(), 1);
    }

    #[test]
    fn fencing_queued_work_retains_not_dispatched_result() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "fenced-while-queued");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        let key = authority.ledger_key(&request);
        authority.advance_fence(1).unwrap();
        assert!(authority.queue.is_empty());
        let result = authority.current_result(&key).unwrap();
        assert_eq!(result.state, OperationState::Fenced);
        assert_eq!(result.outcome, OperationOutcome::NotDispatched);
        assert_eq!(result.was_dispatched, WasDispatched::False);
        assert!(matches!(
            authority.submit(request, 2),
            SubmitOutcome::RetainedTerminal { .. }
        ));
    }

    #[test]
    fn direct_recovery_rejects_unreconciled_queue() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "recover-with-queue");
        assert!(matches!(
            authority.submit(request, 0),
            SubmitOutcome::Accepted { .. }
        ));
        assert_eq!(authority.recover(1), Err(ErrorCode::OwnershipUncertain));
        assert_eq!(authority.queue.len(), 1);
        assert_eq!(authority.dispatch_count, 0);
    }

    #[test]
    fn restart_is_audited_and_fails_closed_without_audit() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        authority.restart(1).unwrap();
        assert!(authority
            .audit
            .records
            .iter()
            .any(|record| matches!(&record.event, AuditEvent::BackendRestart { .. })));
        authority.audit_health.main_sink = crate::audit::AuditSinkState::Unavailable;
        assert_eq!(authority.restart(2), Err(ErrorCode::AuditUnavailable));
    }

    #[test]
    fn emergency_fence_survives_ledger_outage_and_reconciles_from_journal() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "emergency-ledger-outage");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        let key = authority.ledger_key(&request);
        authority.ledger_health = LedgerHealth::Unavailable;
        authority.audit_health.main_sink = crate::audit::AuditSinkState::Unavailable;
        assert!(matches!(
            authority.emergency_fence(1).unwrap(),
            crate::policy::EmergencyFenceDecision::Fenced {
                journaled: true,
                ..
            }
        ));
        assert!(authority.queue.is_empty());
        assert_eq!(authority.dispatch_count, 0);
        assert_eq!(authority.fence_journal.len(), 2);
        authority.ledger_health = LedgerHealth::Available;
        authority.audit_health.main_sink = crate::audit::AuditSinkState::Available;
        authority.restart(2).unwrap();
        authority.recover(3).unwrap();
        let result = authority.current_result(&key).unwrap();
        assert_eq!(result.state, OperationState::Fenced);
        assert_eq!(result.outcome, OperationOutcome::NotDispatched);
        assert_eq!(result.was_dispatched, WasDispatched::False);
        assert!(matches!(
            authority.submit(request, 4),
            SubmitOutcome::RetainedTerminal { .. }
        ));
    }

    #[test]
    fn restart_terminalizes_work_that_never_dispatched() {
        let set = FixtureSet::standard();
        let fixture = set.get("desktop-local-alpha").unwrap();
        let mut authority = MockAuthority::new(fixture.clone()).unwrap();
        let request = request(fixture, "restart-before-dispatch");
        assert!(matches!(
            authority.submit(request.clone(), 0),
            SubmitOutcome::Accepted { .. }
        ));
        let key = authority.ledger_key(&request);
        authority.restart(1).unwrap();
        let result = authority.current_result(&key).unwrap();
        assert_eq!(result.state, OperationState::Failed);
        assert_eq!(result.outcome, OperationOutcome::FailedNoEffect);
        assert_eq!(result.was_dispatched, WasDispatched::False);
        authority.recover(2).unwrap();
        assert!(matches!(
            authority.submit(request, 3),
            SubmitOutcome::RetainedTerminal { .. }
        ));
        assert_eq!(authority.dispatch_count, 0);
    }
}
