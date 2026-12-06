use std::collections::{BTreeMap, BTreeSet};

use mgo_core::phase1::{
    action::Deadline,
    identity::{BootId, MonotonicMillis, OperationId, TimestampMs},
    result::{OperationState, WasDispatched},
};

use crate::{
    model::{
        ApprovalState, HumanApproval, LifecycleEvent, LocalActor, LocalClaim, LocalLease,
        LocalSession, LocalSessionState, LocalTarget, OperationStatus, QueuedOperation,
    },
    native::{NativeBridge, NativeExecution, terminal},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorityError {
    UnknownTarget,
    AlreadyClaimed,
    NoActiveSession,
    StaleClaim,
    StaleSession,
    StaleLease,
    StaleFence,
    DeadlineExceeded,
    QueueNotEmpty,
    AuditUnavailable,
    ApprovalRequired,
    InvalidApproval,
    SelfApprovalForbidden,
    AutomationCannotApprove,
    HostBypassForbidden,
    CancellationRequested,
    AlreadyExists,
    NotFound,
    LifecycleFenced,
    NativeFailure,
}

/// One authority instance owns all target-local sessions, queues, leases,
/// approvals, retained operation results, and the redacted audit trail.
#[derive(Debug)]
pub struct PhoneResidentAuthority {
    clock_ms: u64,
    next_session: u64,
    next_claim: u64,
    next_lease: u64,
    next_approval: u64,
    next_audit: u64,
    targets: BTreeMap<String, LocalTarget>,
    sessions: BTreeMap<String, LocalSession>,
    claims: BTreeMap<String, LocalClaim>,
    leases: BTreeMap<String, LocalLease>,
    queues: BTreeMap<String, Vec<QueuedOperation>>,
    retained: BTreeMap<(String, String), OperationStatus>,
    approvals: BTreeMap<String, HumanApproval>,
    consumed_approvals: BTreeSet<String>,
    audit: Vec<String>,
    audit_healthy: bool,
}

impl PhoneResidentAuthority {
    pub fn new(targets: Vec<LocalTarget>) -> Self {
        Self {
            clock_ms: 0,
            next_session: 1,
            next_claim: 1,
            next_lease: 1,
            next_approval: 1,
            next_audit: 1,
            targets: targets
                .into_iter()
                .map(|target| (target.target_id.clone(), target))
                .collect(),
            sessions: BTreeMap::new(),
            claims: BTreeMap::new(),
            leases: BTreeMap::new(),
            queues: BTreeMap::new(),
            retained: BTreeMap::new(),
            approvals: BTreeMap::new(),
            consumed_approvals: BTreeSet::new(),
            audit: Vec::new(),
            audit_healthy: true,
        }
    }

    pub fn now(&self) -> MonotonicMillis {
        MonotonicMillis(self.clock_ms)
    }

    pub fn advance_ms(&mut self, delta: u64) {
        self.clock_ms = self.clock_ms.saturating_add(delta);
    }

    pub fn discover(&self) -> Vec<LocalTarget> {
        self.targets.values().cloned().collect()
    }

    pub fn audit(&self) -> &[String] {
        &self.audit
    }

    pub fn set_audit_health(&mut self, healthy: bool) {
        self.audit_healthy = healthy;
    }

    fn record(&mut self, event: &str) -> Result<(), AuthorityError> {
        if !self.audit_healthy {
            return Err(AuthorityError::AuditUnavailable);
        }
        self.audit
            .push(format!("{}|{}|{}", self.next_audit, self.clock_ms, event));
        self.next_audit += 1;
        Ok(())
    }

    pub fn open_session(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        expires_at: MonotonicMillis,
    ) -> Result<String, AuthorityError> {
        if !self.targets.contains_key(target_id) {
            return Err(AuthorityError::UnknownTarget);
        }
        if self.sessions.contains_key(target_id) {
            return Err(AuthorityError::AlreadyExists);
        }
        if actor.class == crate::model::ActorClass::LocalHuman {
            return Err(AuthorityError::HostBypassForbidden);
        }
        if expires_at <= self.now() {
            return Err(AuthorityError::DeadlineExceeded);
        }
        self.record("session.open")?;
        let session_id = format!("session-{}", self.next_session);
        self.next_session += 1;
        let claim_id = format!("claim-{}", self.next_claim);
        self.next_claim += 1;
        let target = self.targets[target_id].clone();
        let claim = LocalClaim {
            claim_id,
            target: target.clone(),
            epoch: 1,
            daemon_instance_id: "mock-daemon".into(),
            session_id: session_id.clone(),
        };
        let session = LocalSession {
            session_id: session_id.clone(),
            target: target.clone(),
            claim_epoch: 1,
            session_generation: 1,
            fence_epoch: 1,
            transport_generation: 1,
            state: LocalSessionState::Active,
        };
        let lease = LocalLease {
            lease_id: format!("lease-{}", self.next_lease),
            target,
            session_id: session_id.clone(),
            actor,
            claim_epoch: 1,
            fence_epoch: 1,
            expires_at,
        };
        self.next_lease += 1;
        self.claims.insert(target_id.into(), claim);
        self.sessions.insert(target_id.into(), session);
        self.queues.insert(target_id.into(), Vec::new());
        self.leases.insert(target_id.into(), lease);
        Ok(session_id)
    }

    pub fn session(&self, target_id: &str) -> Option<&LocalSession> {
        self.sessions.get(target_id)
    }

    pub fn claim(&self, target_id: &str) -> Option<&LocalClaim> {
        self.claims.get(target_id)
    }

    pub fn lease(&self, target_id: &str) -> Option<&LocalLease> {
        self.leases.get(target_id)
    }

    pub fn queue(&self, target_id: &str) -> &[QueuedOperation] {
        self.queues.get(target_id).map(Vec::as_slice).unwrap_or(&[])
    }

    fn active_lease(&self, target_id: &str) -> Result<&LocalLease, AuthorityError> {
        let session = self
            .sessions
            .get(target_id)
            .ok_or(AuthorityError::NoActiveSession)?;
        if session.state != LocalSessionState::Active {
            return Err(AuthorityError::LifecycleFenced);
        }
        let lease = self
            .leases
            .get(target_id)
            .ok_or(AuthorityError::StaleLease)?;
        if lease.expires_at <= self.now()
            || lease.session_id != session.session_id
            || lease.claim_epoch != session.claim_epoch
            || lease.fence_epoch != session.fence_epoch
        {
            return Err(AuthorityError::StaleLease);
        }
        Ok(lease)
    }

    pub fn submit(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        operation_id: OperationId,
        deadline_ms: MonotonicMillis,
    ) -> Result<(), AuthorityError> {
        self.submit_with_payload(target_id, actor, operation_id, deadline_ms, String::new())
    }

    /// Submit an operation together with the opaque action payload the native
    /// seam will receive at dispatch time.
    pub fn submit_with_payload(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        operation_id: OperationId,
        deadline_ms: MonotonicMillis,
        payload: String,
    ) -> Result<(), AuthorityError> {
        if self
            .retained
            .contains_key(&(target_id.into(), operation_id.to_string()))
        {
            if let Some(operation) = self
                .queues
                .get(target_id)
                .and_then(|queue| queue.iter().find(|op| op.operation_id == operation_id))
                && operation.actor != actor
            {
                return Err(AuthorityError::HostBypassForbidden);
            }
            return Ok(());
        }
        let lease = self.active_lease(target_id)?.clone();
        if lease.actor != actor {
            return Err(AuthorityError::HostBypassForbidden);
        }
        if deadline_ms <= self.now() {
            return Err(AuthorityError::DeadlineExceeded);
        }
        if self
            .queues
            .get(target_id)
            .ok_or(AuthorityError::NoActiveSession)?
            .iter()
            .any(|operation| operation.operation_id == operation_id && !terminal(&operation.status))
        {
            return Ok(());
        }
        if self
            .queues
            .get(target_id)
            .ok_or(AuthorityError::NoActiveSession)?
            .iter()
            .any(|operation| !terminal(&operation.status))
        {
            return Err(AuthorityError::QueueNotEmpty);
        }
        self.record("operation.queue")?;
        self.queues
            .get_mut(target_id)
            .ok_or(AuthorityError::NoActiveSession)?
            .push(QueuedOperation {
                operation_id,
                session_id: lease.session_id,
                target: lease.target,
                actor,
                lease_id: lease.lease_id,
                deadline: Deadline {
                    clock_id: BootId::new("mock-boot")
                        .expect("the static mock boot identifier is valid"),
                    millis: deadline_ms,
                },
                payload,
                status: OperationStatus::queued(),
                cancellation_requested: false,
                approval_id: None,
                approval_consumed: false,
            });
        Ok(())
    }

    pub fn execute_serialized(
        &mut self,
        native: &dyn NativeBridge,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<OperationStatus, AuthorityError> {
        self.active_lease(target_id)?;
        let index = self
            .queues
            .get(target_id)
            .ok_or(AuthorityError::NoActiveSession)?
            .iter()
            .position(|operation| &operation.operation_id == operation_id)
            .ok_or(AuthorityError::NotFound)?;
        let queued = self.queues[target_id][index].clone();
        if terminal(&queued.status) || queued.status.was_dispatched != WasDispatched::False {
            return Err(AuthorityError::AlreadyExists);
        }
        if queued.cancellation_requested {
            return Err(AuthorityError::CancellationRequested);
        }
        if queued.approval_id.is_some() && !queued.approval_consumed {
            return Err(AuthorityError::ApprovalRequired);
        }
        if queued.deadline.millis <= self.now() {
            let status = OperationStatus::timed_out_before_dispatch();
            self.record("operation.timed_out_before_dispatch")?;
            self.set_operation_status(target_id, index, operation_id, status);
            return Err(AuthorityError::DeadlineExceeded);
        }

        // The intent is durable before crossing the native bridge. Once called,
        // a backend error is an unknown side effect, never an assumed failure.
        self.record("operation.dispatch_intent")?;
        let dispatched = OperationStatus::dispatched();
        self.set_operation_status(target_id, index, operation_id, dispatched);
        match native.execute(operation_id.as_str(), queued.payload.as_str()) {
            Ok(NativeExecution::Pending) => {
                self.record("operation.dispatched")?;
                Ok(dispatched)
            }
            Ok(NativeExecution::Completed) => {
                let status = OperationStatus::completed();
                self.set_operation_status(target_id, index, operation_id, status);
                self.record("operation.complete")?;
                Ok(status)
            }
            Ok(NativeExecution::FailedNoEffect) => {
                let status = OperationStatus::failed_no_effect();
                self.set_operation_status(target_id, index, operation_id, status);
                self.record("operation.failed_no_effect")?;
                Ok(status)
            }
            Ok(NativeExecution::PartialEffect) => {
                let status = OperationStatus::partial_effect();
                self.set_operation_status(target_id, index, operation_id, status);
                self.record("operation.partial_effect")?;
                Ok(status)
            }
            Ok(NativeExecution::OutcomeUnknown) | Err(_) => {
                let status = OperationStatus::outcome_unknown(WasDispatched::True);
                self.set_operation_status(target_id, index, operation_id, status);
                self.record("operation.unknown")?;
                Ok(status)
            }
        }
    }

    fn set_operation_status(
        &mut self,
        target_id: &str,
        index: usize,
        operation_id: &OperationId,
        status: OperationStatus,
    ) {
        if let Some(operation) = self
            .queues
            .get_mut(target_id)
            .and_then(|queue| queue.get_mut(index))
        {
            operation.status = status;
            self.retained
                .insert((target_id.into(), operation_id.to_string()), status);
        }
    }

    pub fn retained(
        &self,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Option<&OperationStatus> {
        self.retained
            .get(&(target_id.into(), operation_id.to_string()))
    }

    pub fn request_cancellation(
        &mut self,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        let operation = self
            .queues
            .get(target_id)
            .and_then(|queue| queue.iter().find(|op| &op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        if terminal(&operation.status) {
            return Err(AuthorityError::AlreadyExists);
        }
        if operation.cancellation_requested {
            return Ok(());
        }
        let status = match operation.status.was_dispatched {
            WasDispatched::Unknown => OperationStatus::outcome_unknown(WasDispatched::Unknown)
                .with_lease_invalidated_if(operation.status.lease_invalidated),
            WasDispatched::False | WasDispatched::True => {
                OperationStatus::cancel_requested(operation.status.was_dispatched)
                    .with_lease_invalidated_if(operation.status.lease_invalidated)
            }
        };
        self.record("operation.cancel_requested")?;
        let operation = self
            .queues
            .get_mut(target_id)
            .and_then(|queue| queue.iter_mut().find(|op| &op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        operation.cancellation_requested = true;
        operation.status = status;
        self.retained
            .insert((target_id.into(), operation_id.to_string()), status);
        Ok(())
    }

    pub fn request_native_cancellation(
        &mut self,
        native: &dyn NativeBridge,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        self.request_cancellation(target_id, operation_id)?;
        native
            .cancel(operation_id.as_str())
            .map_err(|_| AuthorityError::NativeFailure)?;
        self.record("operation.cancel_dispatched")?;
        Ok(())
    }

    pub fn report_cancellation(
        &mut self,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        let operation = self
            .queues
            .get(target_id)
            .and_then(|queue| queue.iter().find(|op| &op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        if !operation.cancellation_requested {
            return Err(AuthorityError::NotFound);
        }
        if terminal(&operation.status) {
            return Err(AuthorityError::AlreadyExists);
        }
        let status = match operation.status.was_dispatched {
            WasDispatched::False => OperationStatus::cancelled_before_dispatch(),
            WasDispatched::True => OperationStatus::cancelled_by_backend(),
            WasDispatched::Unknown => OperationStatus::outcome_unknown(WasDispatched::Unknown),
        }
        .with_lease_invalidated_if(operation.status.lease_invalidated);
        self.record("operation.cancellation_reported")?;
        let operation = self
            .queues
            .get_mut(target_id)
            .and_then(|queue| queue.iter_mut().find(|op| &op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        operation.status = status;
        self.retained
            .insert((target_id.into(), operation_id.to_string()), status);
        Ok(())
    }

    pub fn emergency_fence(
        &mut self,
        target_id: &str,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        if !self.sessions.contains_key(target_id) {
            return Err(AuthorityError::UnknownTarget);
        }
        self.record("fence.emergency.commit")?;
        self.invalidate_locked(target_id, LocalSessionState::Fenced)?;
        self.record("fence.emergency.ai_invalidated")?;
        let cancellation_error = self.fence_operations_locked(target_id, native, None);
        self.record("fence.emergency.complete")?;
        cancellation_error.map_or(Ok(()), Err)
    }

    pub fn begin_human_takeover(
        &mut self,
        target_id: &str,
        local_human: &LocalActor,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        if local_human.class != crate::model::ActorClass::LocalHuman {
            return Err(AuthorityError::AutomationCannotApprove);
        }
        if !self.sessions.contains_key(target_id) {
            return Err(AuthorityError::UnknownTarget);
        }
        self.record("takeover.fence.commit")?;
        self.invalidate_locked(target_id, LocalSessionState::Fenced)?;
        self.record("takeover.ai_invalidated")?;
        let cancellation_error = self.fence_operations_locked(target_id, native, None);
        self.record("takeover.exclusive")?;
        self.record("takeover.human_control")?;
        cancellation_error.map_or(Ok(()), Err)
    }

    fn invalidate_locked(
        &mut self,
        target_id: &str,
        state: LocalSessionState,
    ) -> Result<(), AuthorityError> {
        let session = self
            .sessions
            .get_mut(target_id)
            .ok_or(AuthorityError::UnknownTarget)?;
        session.fence_epoch = session.fence_epoch.saturating_add(1);
        session.state = state;
        self.leases.remove(target_id);
        if let Some(queue) = self.queues.get_mut(target_id) {
            for operation in queue {
                operation.status = operation.status.with_lease_invalidated();
                self.retained.insert(
                    (target_id.into(), operation.operation_id.to_string()),
                    operation.status,
                );
            }
        }
        for approval in self.approvals.values_mut() {
            if approval.target.target_id == target_id && approval.state == ApprovalState::Pending {
                approval.state = ApprovalState::Invalidated;
            }
        }
        Ok(())
    }

    /// Fence all work after invalidating the lease. Queued work is terminally
    /// fenced; dispatched work receives a cancellation request but stays
    /// nonterminal until the backend reports what actually happened.
    fn fence_operations_locked(
        &mut self,
        target_id: &str,
        native: &dyn NativeBridge,
        timed_out_operation: Option<&OperationId>,
    ) -> Option<AuthorityError> {
        let candidates: Vec<(OperationId, WasDispatched, bool)> = self
            .queues
            .get(target_id)
            .into_iter()
            .flatten()
            .filter(|operation| !terminal(&operation.status))
            .map(|operation| {
                (
                    operation.operation_id.clone(),
                    operation.status.was_dispatched,
                    operation.cancellation_requested,
                )
            })
            .collect();
        let mut native_error = None;
        for (operation_id, was_dispatched, already_requested) in candidates {
            match was_dispatched {
                WasDispatched::False => {
                    let status = if timed_out_operation == Some(&operation_id) {
                        OperationStatus::timed_out_before_dispatch().with_lease_invalidated()
                    } else {
                        OperationStatus::fenced_before_dispatch()
                    };
                    if self.record("operation.fenced_before_dispatch").is_ok() {
                        self.set_operation_status_by_id(target_id, &operation_id, status);
                    } else {
                        native_error = Some(AuthorityError::AuditUnavailable);
                    }
                }
                WasDispatched::True => {
                    let old_status = self
                        .queues
                        .get(target_id)
                        .and_then(|queue| {
                            queue
                                .iter()
                                .find(|op| op.operation_id == operation_id)
                                .map(|op| op.status)
                        })
                        .unwrap_or_else(|| OperationStatus::cancel_requested(was_dispatched));
                    let timed_out = timed_out_operation == Some(&operation_id);
                    let status = if timed_out {
                        OperationStatus::outcome_unknown_after_restart(was_dispatched)
                    } else {
                        OperationStatus::cancel_requested(was_dispatched)
                            .with_lease_invalidated_if(old_status.lease_invalidated)
                    };
                    let event = if timed_out {
                        "operation.timed_out_after_dispatch"
                    } else {
                        "operation.cancel_requested"
                    };
                    if self.record(event).is_ok() {
                        self.set_operation_status_by_id(target_id, &operation_id, status);
                    } else {
                        native_error = Some(AuthorityError::AuditUnavailable);
                        continue;
                    }
                    if !already_requested || timed_out {
                        match native.cancel(operation_id.as_str()) {
                            Ok(()) => {
                                if self.record("operation.cancel_dispatched").is_err() {
                                    native_error = Some(AuthorityError::AuditUnavailable);
                                }
                            }
                            Err(_) => native_error = Some(AuthorityError::NativeFailure),
                        }
                    }
                }
                WasDispatched::Unknown => {
                    let status = OperationStatus::outcome_unknown_after_restart(was_dispatched);
                    if self.record("operation.outcome_unknown_after_fence").is_ok() {
                        self.set_operation_status_by_id(target_id, &operation_id, status);
                    } else {
                        native_error = Some(AuthorityError::AuditUnavailable);
                        continue;
                    }
                    if !already_requested {
                        match native.cancel(operation_id.as_str()) {
                            Ok(()) => {
                                if self.record("operation.cancel_dispatched").is_err() {
                                    native_error = Some(AuthorityError::AuditUnavailable);
                                }
                            }
                            Err(_) => native_error = Some(AuthorityError::NativeFailure),
                        }
                    }
                }
            }
        }
        native_error
    }

    fn set_operation_status_by_id(
        &mut self,
        target_id: &str,
        operation_id: &OperationId,
        status: OperationStatus,
    ) {
        if let Some(operation) = self
            .queues
            .get_mut(target_id)
            .and_then(|queue| queue.iter_mut().find(|op| &op.operation_id == operation_id))
        {
            operation.status = status;
            if status.state == OperationState::CancelRequested {
                operation.cancellation_requested = true;
            }
        }
        self.retained
            .insert((target_id.into(), operation_id.to_string()), status);
    }

    pub fn request_approval(
        &mut self,
        target_id: &str,
        requester: LocalActor,
        operation_id: OperationId,
        action_digest: String,
        expires_at: TimestampMs,
    ) -> Result<String, AuthorityError> {
        if requester.class != crate::model::ActorClass::EmbeddedAutomation {
            return Err(AuthorityError::HostBypassForbidden);
        }
        let lease = self.active_lease(target_id)?.clone();
        if lease.actor != requester {
            return Err(AuthorityError::HostBypassForbidden);
        }
        if expires_at <= TimestampMs(self.clock_ms) || action_digest.is_empty() {
            return Err(AuthorityError::InvalidApproval);
        }
        let session = self
            .sessions
            .get(target_id)
            .ok_or(AuthorityError::NoActiveSession)?
            .clone();
        let operation = self
            .queues
            .get(target_id)
            .and_then(|queue| queue.iter().find(|op| op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        if terminal(&operation.status) || operation.approval_id.is_some() {
            return Err(AuthorityError::AlreadyExists);
        }
        let approval_id = format!("approval-{}", self.next_approval);
        self.record("approval.requested")?;
        self.next_approval += 1;
        self.approvals.insert(
            approval_id.clone(),
            HumanApproval {
                approval_id: approval_id.clone(),
                operation_id: operation_id.clone(),
                target: session.target,
                session_id: session.session_id,
                claim_epoch: session.claim_epoch,
                fence_epoch: session.fence_epoch,
                actor: requester,
                action_digest,
                created_at: TimestampMs(self.clock_ms),
                expires_at,
                state: ApprovalState::Pending,
            },
        );
        let operation = self
            .queues
            .get_mut(target_id)
            .and_then(|queue| queue.iter_mut().find(|op| op.operation_id == operation_id))
            .ok_or(AuthorityError::NotFound)?;
        operation.approval_id = Some(approval_id.clone());
        Ok(approval_id)
    }

    /// Host-shell consent requests derive their requester from the current
    /// authority-owned lease; the shell cannot mint an automation principal.
    pub(crate) fn request_approval_for_active_lease(
        &mut self,
        target_id: &str,
        operation_id: OperationId,
        action_digest: String,
        expires_at: TimestampMs,
    ) -> Result<String, AuthorityError> {
        let requester = self.active_lease(target_id)?.actor.clone();
        self.request_approval(
            target_id,
            requester,
            operation_id,
            action_digest,
            expires_at,
        )
    }

    /// Atomic human verification/consumption; approval binds to current state and action digest.
    pub fn approve_and_consume(
        &mut self,
        approval_id: &str,
        approver: &LocalActor,
        operation_id: &OperationId,
        action_digest: &str,
    ) -> Result<(), AuthorityError> {
        if approver.class != crate::model::ActorClass::LocalHuman {
            return Err(AuthorityError::AutomationCannotApprove);
        }
        let approval = self
            .approvals
            .get(approval_id)
            .ok_or(AuthorityError::InvalidApproval)?
            .clone();
        let now = TimestampMs(self.clock_ms);
        if approval.state != ApprovalState::Pending
            || now < approval.created_at
            || now >= approval.expires_at
            || &approval.operation_id != operation_id
            || approval.action_digest != action_digest
        {
            return Err(AuthorityError::InvalidApproval);
        }
        if approval.actor == *approver {
            return Err(AuthorityError::SelfApprovalForbidden);
        }
        let session = self
            .sessions
            .get(&approval.target.target_id)
            .ok_or(AuthorityError::NoActiveSession)?;
        if session.state != LocalSessionState::Active
            || session.session_id != approval.session_id
            || session.claim_epoch != approval.claim_epoch
            || session.fence_epoch != approval.fence_epoch
        {
            return Err(AuthorityError::StaleFence);
        }
        let lease = self.active_lease(&approval.target.target_id)?;
        if lease.actor != approval.actor
            || lease.session_id != approval.session_id
            || lease.claim_epoch != approval.claim_epoch
            || lease.fence_epoch != approval.fence_epoch
        {
            return Err(AuthorityError::StaleLease);
        }
        if self.consumed_approvals.contains(approval_id) {
            return Err(AuthorityError::InvalidApproval);
        }
        let operation = self
            .queues
            .get(&approval.target.target_id)
            .and_then(|queue| queue.iter().find(|op| &op.operation_id == operation_id))
            .ok_or(AuthorityError::InvalidApproval)?;
        if operation.approval_id.as_deref() != Some(approval_id)
            || operation.session_id != approval.session_id
            || operation.cancellation_requested
            || terminal(&operation.status)
        {
            return Err(AuthorityError::InvalidApproval);
        }
        self.record("approval.consumed")?;
        self.consumed_approvals.insert(approval_id.into());
        self.approvals.get_mut(approval_id).unwrap().state = ApprovalState::Consumed;
        if let Some(operation) = self
            .queues
            .get_mut(&approval.target.target_id)
            .and_then(|queue| queue.iter_mut().find(|op| &op.operation_id == operation_id))
        {
            operation.approval_consumed = true;
        }
        Ok(())
    }

    pub fn lifecycle(
        &mut self,
        target_id: &str,
        event: LifecycleEvent,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        if !self.sessions.contains_key(target_id) {
            return Err(AuthorityError::UnknownTarget);
        }
        self.record("lifecycle.fence.commit")?;
        let state = match event {
            LifecycleEvent::Suspended => LocalSessionState::Suspended,
            LifecycleEvent::Backgrounded => LocalSessionState::Backgrounded,
            LifecycleEvent::ProcessDied => LocalSessionState::ProcessDied,
            LifecycleEvent::PermissionRevoked => LocalSessionState::PermissionRevoked,
            LifecycleEvent::TargetLost => LocalSessionState::Lost,
            LifecycleEvent::Foregrounded => LocalSessionState::Suspended,
        };
        self.invalidate_locked(target_id, state)?;
        self.record("lifecycle.ai_invalidated")?;
        let cancellation_error = self.fence_operations_locked(target_id, native, None);
        let release_error = native.release_held_input().err();
        if release_error.is_some() {
            self.record("lifecycle.held_input_release_failed")?;
        } else {
            self.record("lifecycle.held_input_release")?;
        }
        if cancellation_error.is_some() || release_error.is_some() {
            return Err(cancellation_error.unwrap_or(AuthorityError::NativeFailure));
        }
        Ok(())
    }

    pub fn watchdog(&mut self, native: &dyn NativeBridge) -> Result<(), AuthorityError> {
        let targets: Vec<String> = self.sessions.keys().cloned().collect();
        for target_id in targets {
            let expired_operation = self.queues.get(&target_id).and_then(|queue| {
                queue
                    .iter()
                    .find(|operation| {
                        operation.deadline.millis <= self.now() && !terminal(&operation.status)
                    })
                    .map(|operation| operation.operation_id.clone())
            });
            if let Some(expired_operation) = expired_operation {
                self.record("watchdog.fence.commit")?;
                self.invalidate_locked(&target_id, LocalSessionState::Fenced)?;
                self.record("watchdog.ai_invalidated")?;
                let cancellation_error =
                    self.fence_operations_locked(&target_id, native, Some(&expired_operation));
                let release_error = native.release_held_input().err();
                if release_error.is_some() {
                    self.record("watchdog.held_input_release_failed")?;
                } else {
                    self.record("watchdog.held_input_release")?;
                }
                self.record("watchdog.fenced")?;
                if cancellation_error.is_some() || release_error.is_some() {
                    return Err(cancellation_error.unwrap_or(AuthorityError::NativeFailure));
                }
            }
        }
        Ok(())
    }

    /// Process-death recovery never revives authority. It fences every session,
    /// marks dispatched unresolved work unknown, and only terminalizes work that
    /// is proven not to have been dispatched.
    pub(crate) fn recover_after_process_death(
        &mut self,
        native: &dyn NativeBridge,
    ) -> Result<(Vec<OperationStatus>, bool, bool), AuthorityError> {
        self.record("recovery.fence.commit")?;
        let targets: Vec<String> = self.sessions.keys().cloned().collect();
        let mut pending = Vec::new();
        let mut cancel_failed = false;
        for target_id in targets {
            self.invalidate_locked(&target_id, LocalSessionState::ProcessDied)?;
            self.record("recovery.ai_invalidated")?;
            let unresolved: Vec<(OperationId, WasDispatched)> = self
                .queues
                .get(&target_id)
                .into_iter()
                .flatten()
                .filter(|operation| !terminal(&operation.status))
                .map(|operation| {
                    (
                        operation.operation_id.clone(),
                        operation.status.was_dispatched,
                    )
                })
                .collect();
            for (operation_id, was_dispatched) in unresolved {
                let status = match was_dispatched {
                    WasDispatched::False => OperationStatus::fenced_before_dispatch(),
                    WasDispatched::True | WasDispatched::Unknown => {
                        if native.cancel(operation_id.as_str()).is_err() {
                            cancel_failed = true;
                        }
                        OperationStatus::outcome_unknown_after_restart(was_dispatched)
                    }
                };
                self.record("recovery.operation_reconciled")?;
                self.set_operation_status_by_id(&target_id, &operation_id, status);
                pending.push(status);
            }
        }
        let held_input_released = native.release_held_input().is_ok();
        self.record("recovery.held_input_release")?;
        if cancel_failed {
            self.record("recovery.cancel_failed")?;
        }
        Ok((pending, held_input_released, cancel_failed))
    }
}

trait LeaseInvalidated {
    fn with_lease_invalidated_if(self, invalidated: bool) -> Self;
}

impl LeaseInvalidated for OperationStatus {
    fn with_lease_invalidated_if(mut self, invalidated: bool) -> Self {
        self.lease_invalidated = invalidated;
        self
    }
}
