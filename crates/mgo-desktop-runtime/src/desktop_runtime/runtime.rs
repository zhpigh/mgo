//! Target-general desktop authority runtime with durable-intent-before-I/O.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use mgo_core::{
    peer_ports::{AuthorizeRemoteReply, AuthorizeRemoteRequest, ReconcileRemoteRequest},
    phase1::{
        action::{RedactionPolicy, redact_action},
        audit::{
            AuditActor, AuditEvent, AuditRecord, ClaimAuditTransition, FenceAuditTransition,
            FenceTrigger, LeaseAuditOutcome, OperationResultSummary, RecoveryDecision,
        },
        claim::ClaimState,
        domain::ControlDirection,
        error::{ContractError, ErrorCode},
        human::{ActorClass, ActorIdentity},
        idempotency::{DispatchIntent, IdempotencyKeyScope, IdempotencyRecordState},
        identity::{AuditEventId, EventSequence, MonotonicMillis, TargetLineageId, TimestampMs},
        session::LeaseState,
        target::{TargetActionEnvelope, TargetObservation, TargetSession},
        version::SchemaVersion,
    },
};

use super::model::{
    DesktopActivateCommand, DesktopAdapterDispatch, DesktopAuditSink, DesktopAuthorityCommand,
    DesktopAuthorityOutcome, DesktopAuthoritySnapshot, DesktopAuthorityStatus,
    DesktopAuthorityStore, DesktopBackendBinding, DesktopCommitCommand, DesktopFenceCommand,
    DesktopHeartbeatCommand, DesktopHumanTakeoverCommand, DesktopInputAdapter, DesktopInputOutcome,
    DesktopLeaseCommandRequest, DesktopRecordDispatchIntentCommand, DesktopReleaseCommand,
    DesktopRequestContext, DesktopReserveCommand, DesktopRuntimeError, DesktopStoreError,
    validate_desktop_scope, validate_receipt_against_target_result,
};

pub trait DesktopClock: Send + Sync {
    fn wall_at(&self) -> TimestampMs;
    fn monotonic_at(&self) -> MonotonicMillis;
}

#[derive(Debug)]
pub struct ManualDesktopClock {
    wall: Mutex<TimestampMs>,
    monotonic: Mutex<MonotonicMillis>,
}

impl ManualDesktopClock {
    pub fn new(wall_at: TimestampMs, monotonic_at: MonotonicMillis) -> Self {
        Self {
            wall: Mutex::new(wall_at),
            monotonic: Mutex::new(monotonic_at),
        }
    }

    pub fn set_wall_at(&self, value: TimestampMs) -> Result<(), ContractError> {
        let mut wall = self
            .wall
            .lock()
            .map_err(|_| ContractError::InvalidRequest)?;
        if value < *wall {
            return Err(ContractError::InvalidRequest);
        }
        *wall = value;
        Ok(())
    }

    pub fn set_monotonic_at(&self, value: MonotonicMillis) -> Result<(), ContractError> {
        let mut monotonic = self
            .monotonic
            .lock()
            .map_err(|_| ContractError::InvalidRequest)?;
        if value < *monotonic {
            return Err(ContractError::InvalidRequest);
        }
        *monotonic = value;
        Ok(())
    }

    pub fn advance(&self, milliseconds: u64) -> Result<(), ContractError> {
        let (wall, monotonic) = {
            let wall = self
                .wall
                .lock()
                .map_err(|_| ContractError::InvalidRequest)?
                .0
                .checked_add(milliseconds)
                .ok_or(ContractError::MonotonicOverflow)?;
            let monotonic = self
                .monotonic
                .lock()
                .map_err(|_| ContractError::InvalidRequest)?
                .0
                .checked_add(milliseconds)
                .ok_or(ContractError::MonotonicOverflow)?;
            (wall, monotonic)
        };
        self.set_wall_at(TimestampMs(wall))?;
        self.set_monotonic_at(MonotonicMillis(monotonic))?;
        Ok(())
    }
}

impl DesktopClock for ManualDesktopClock {
    fn wall_at(&self) -> TimestampMs {
        *self
            .wall
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn monotonic_at(&self) -> MonotonicMillis {
        *self
            .monotonic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Debug)]
struct RuntimeState {
    status: DesktopAuthorityStatus,
    backend_uncertain: bool,
    /// The target lineages whose live claim this runtime granted itself.
    ///
    /// This record is deliberately runtime-local and non-durable. A restarted
    /// runtime has no record, so it refuses every lineage that still carries a
    /// live claim until recovery fences the prior owner. That is the fail-closed
    /// restore property: after a restart the prior owner is unknown.
    granted_lineages: BTreeSet<TargetLineageId>,
    /// The target lineages this runtime has held at some point.
    ///
    /// The difference matters for the reported error. A runtime that never held
    /// a lineage is a stranger to it and is refused with the coarse
    /// `OwnershipUncertain`, because the live claim belongs to someone else. A
    /// runtime that held the lineage and then lost it knows the lineage, so the
    /// store's precise session, claim and fence codes are reported instead of
    /// being pre-empted by a coarse ownership refusal.
    held_lineages: BTreeSet<TargetLineageId>,
}

pub struct DesktopAuthorityRuntime {
    store: Arc<dyn DesktopAuthorityStore>,
    audit: Arc<dyn DesktopAuditSink>,
    clock: Arc<dyn DesktopClock>,
    adapter: Mutex<Option<Arc<dyn DesktopInputAdapter>>>,
    state: Mutex<RuntimeState>,
}

fn load_validated_snapshot(
    store: &dyn DesktopAuthorityStore,
) -> Result<Option<DesktopAuthoritySnapshot>, DesktopRuntimeError> {
    let snapshot = store.load()?;
    if let Some(snapshot) = snapshot.as_ref() {
        snapshot.validate().map_err(|error| {
            DesktopStoreError::Corrupt(format!("desktop authority snapshot rejected: {error:?}"))
        })?;
    }
    Ok(snapshot)
}

impl DesktopAuthorityRuntime {
    pub fn new(
        store: Arc<dyn DesktopAuthorityStore>,
        audit: Arc<dyn DesktopAuditSink>,
        clock: Arc<dyn DesktopClock>,
    ) -> Result<Self, DesktopRuntimeError> {
        let snapshot = load_validated_snapshot(store.as_ref())?;
        let status = snapshot
            .as_ref()
            .map_or(DesktopAuthorityStatus::Available, initial_status);
        let backend_uncertain = status == DesktopAuthorityStatus::BackendUncertain;
        Ok(Self {
            store,
            audit,
            clock,
            adapter: Mutex::new(None),
            state: Mutex::new(RuntimeState {
                status,
                backend_uncertain,
                granted_lineages: BTreeSet::new(),
                held_lineages: BTreeSet::new(),
            }),
        })
    }

    pub fn with_adapter(self, adapter: Arc<dyn DesktopInputAdapter>) -> Self {
        *self
            .adapter
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(adapter);
        self
    }

    pub fn snapshot(&self) -> Result<Option<DesktopAuthoritySnapshot>, DesktopRuntimeError> {
        load_validated_snapshot(self.store.as_ref())
    }

    pub fn status(&self) -> DesktopAuthorityStatus {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.status == DesktopAuthorityStatus::ControlDisabled {
            state.status
        } else if state.backend_uncertain {
            DesktopAuthorityStatus::BackendUncertain
        } else {
            state.status
        }
    }

    fn set_status(&self, status: DesktopAuthorityStatus) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.status != DesktopAuthorityStatus::ControlDisabled {
            state.status = status;
        }
    }

    fn set_backend_uncertain(&self, uncertain: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.backend_uncertain = uncertain;
    }

    pub(crate) fn mark_backend_uncertain(&self) {
        self.set_backend_uncertain(true);
    }

    /// The global half of the admission decision.
    ///
    /// `ControlDisabled`, `BackendUncertain` and `HandoffPending` refuse every
    /// non-safety command for the whole runtime. Ownership uncertainty is the
    /// one status that is *not* global: it is decided per target lineage in
    /// [`Self::ensure_lineage_admission`], because a runtime over a shared
    /// store must not refuse work that belongs to a lineage another runtime
    /// owns.
    fn ensure_global_admission(&self) -> Result<(), DesktopRuntimeError> {
        match self.status() {
            DesktopAuthorityStatus::Available => Ok(()),
            DesktopAuthorityStatus::ControlDisabled => Err(ErrorCode::AuditUnavailable.into()),
            DesktopAuthorityStatus::BackendUncertain => Err(ErrorCode::OutcomeUnknown.into()),
            DesktopAuthorityStatus::HandoffPending => Err(ErrorCode::TransferIncomplete.into()),
            // Ownership uncertainty is not global. It is decided per target
            // lineage, because a runtime over a shared store must not refuse
            // work that belongs to a lineage another runtime owns.
            DesktopAuthorityStatus::OwnershipUncertain => Ok(()),
        }
    }

    /// The per-lineage half of the admission decision.
    ///
    /// A command that addresses lineage `L` is admitted when the store holds
    /// no claim for `L`, when the claim for `L` is `Revoked` or `Expired` (the
    /// lineage is free for takeover), or when the live claim for `L` was
    /// granted by this runtime. A live claim for `L` that this runtime did not
    /// grant, and an `Uncertain` claim for `L`, are refused with
    /// `OwnershipUncertain`.
    ///
    /// The refusal never pre-empts a more precise error the store would have
    /// reported. The store validates the session identity, the claim and the
    /// fence epoch against the exact command, and those codes are the ones the
    /// caller needs. The lineage check only answers the one question the store
    /// cannot: whether the live claim for this lineage belongs to this runtime.
    /// A runtime that held the lineage and then lost it is not a stranger to it,
    /// so the store's precise codes are reported for it.
    ///
    /// The grant record is runtime-local and non-durable, so a restarted
    /// runtime refuses every lineage that still carries a live claim until
    /// recovery fences the prior owner.
    fn ensure_lineage_admission(
        &self,
        lineage: &TargetLineageId,
    ) -> Result<(), DesktopRuntimeError> {
        let (granted, held) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                state.granted_lineages.contains(lineage),
                state.held_lineages.contains(lineage),
            )
        };
        let snapshot =
            load_validated_snapshot(self.store.as_ref())?.ok_or(ErrorCode::LedgerCorrupt)?;
        let Some(claim) = snapshot.claims.get(lineage) else {
            return Ok(());
        };
        match claim.state {
            ClaimState::Revoked | ClaimState::Expired => Ok(()),
            ClaimState::Reserved | ClaimState::Granted => {
                if granted {
                    Ok(())
                } else if held {
                    // This runtime held the lineage and lost it. The store
                    // reports the precise session, claim or fence error for
                    // the exact command.
                    Ok(())
                } else {
                    Err(ErrorCode::OwnershipUncertain.into())
                }
            }
            ClaimState::Uncertain => Err(ErrorCode::OwnershipUncertain.into()),
        }
    }

    fn apply(
        &self,
        command: DesktopAuthorityCommand,
    ) -> Result<(DesktopAuthoritySnapshot, DesktopAuthorityOutcome), DesktopRuntimeError> {
        let safety_transition = match &command {
            DesktopAuthorityCommand::Fence(_)
            | DesktopAuthorityCommand::HumanTakeover(_)
            | DesktopAuthorityCommand::Release(_)
            | DesktopAuthorityCommand::Recover(_) => true,
            // Confirmation is recovery evidence for an already-durable
            // preparation and must remain available while admission is closed.
            // A new preparation is ordinary authority work and must pass the
            // same fail-closed admission check as every other mutation.
            DesktopAuthorityCommand::RecordPeerActivation(record) => {
                record.receipt.state == super::model::DesktopActivationState::Confirmed
            }
            _ => false,
        };
        if !safety_transition {
            self.ensure_global_admission()?;
            // Ownership uncertainty is decided per target lineage. A runtime
            // over a shared store must not refuse work that belongs to a
            // lineage another runtime owns.
            if let Some(lineage) = command.target_lineage() {
                self.ensure_lineage_admission(lineage)?;
            }
        }
        let metadata = AuditMetadata::from_command(&command);
        let (snapshot, outcome) = self.apply_with_refresh(command)?;
        if !matches!(
            outcome,
            DesktopAuthorityOutcome::DuplicateInProgress { .. }
                | DesktopAuthorityOutcome::DuplicateTerminal { .. }
                | DesktopAuthorityOutcome::DispatchIntentAlreadyRecorded { .. }
                | DesktopAuthorityOutcome::PeerActivationPrepared { .. }
                | DesktopAuthorityOutcome::PeerActivationAlreadyRecorded { .. }
        ) && let Err(error) = self.append_audit(&snapshot, &outcome, &metadata)
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ErrorCode::LedgerUnavailable)?;
            state.status = DesktopAuthorityStatus::ControlDisabled;
            if !safety_transition {
                return Err(error.into());
            }
        }
        Ok((snapshot, outcome))
    }

    /// Apply one command against the store, refreshing the expected revision
    /// immediately before every attempt.
    ///
    /// The compare-and-apply boundary is kept, not removed. The revision token
    /// is refreshed from the store right before the attempt, so a writer that
    /// commits between the refresh and the apply is still detected. Only a
    /// genuinely concurrent writer therefore surfaces a conflict, and it is
    /// retried a bounded number of times before it is reported.
    ///
    /// Without the refresh, two runtimes over one store would report a ledger
    /// failure for an ordinary, correctly sequenced use of the shared store:
    /// the second runtime's cached revision is stale by construction.
    fn apply_with_refresh(
        &self,
        command: DesktopAuthorityCommand,
    ) -> Result<(DesktopAuthoritySnapshot, DesktopAuthorityOutcome), DesktopRuntimeError> {
        const MAX_APPLY_ATTEMPTS: usize = 3;
        for attempt in 0..MAX_APPLY_ATTEMPTS {
            // Read the store's current revision immediately before the
            // attempt so the compare-and-apply boundary compares against the
            // revision that is current now, not against one cached earlier.
            let expected_revision = match load_validated_snapshot(self.store.as_ref())? {
                Some(snapshot) => snapshot.revision,
                None => 0,
            };
            let result = self.store.apply(expected_revision, command.clone());
            match result {
                Ok((snapshot, outcome)) => {
                    // A store that returns a snapshot that violates the frozen
                    // target-general contract is treated as corrupt. The
                    // runtime must not advance its revision on unvalidated
                    // state.
                    snapshot.validate().map_err(|error| {
                        DesktopStoreError::Corrupt(format!(
                            "desktop authority snapshot rejected after apply: {error:?}"
                        ))
                    })?;
                    return Ok((snapshot, outcome));
                }
                // A concurrent writer committed between the refresh and the
                // attempt. Retry with a freshly read revision. The bounded
                // attempts are exhausted on the last pass, where the conflict
                // surfaces as the ledger failure it has always been.
                Err(DesktopStoreError::RevisionConflict { .. })
                    if attempt + 1 < MAX_APPLY_ATTEMPTS => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(ErrorCode::LedgerUnavailable.into())
    }

    fn append_audit(
        &self,
        snapshot: &DesktopAuthoritySnapshot,
        outcome: &DesktopAuthorityOutcome,
        metadata: &AuditMetadata,
    ) -> Result<(), ErrorCode> {
        let mut metadata = metadata.clone();
        if metadata.scope.is_none() {
            let record = match outcome {
                DesktopAuthorityOutcome::DispatchIntentRecorded { record } => Some(record),
                _ => None,
            };
            if let Some(record) = record {
                metadata.scope = Some(record.original_scope.authority.clone());
                metadata.session_id = Some(record.original_scope.session_id.clone());
                metadata.claim_id = Some(record.original_scope.claim_id.clone());
                metadata.claim_epoch = Some(record.original_scope.claim_epoch);
                metadata.fence_epoch = Some(record.original_scope.fence_epoch);
            }
        }
        let event = audit_event(outcome, &metadata)?;
        let record = AuditRecord {
            schema_version: SchemaVersion::AUDIT_V1,
            event_id: AuditEventId::new(format!("desktop-audit-{}", snapshot.audit_high_water))
                .map_err(|_| ErrorCode::AuditUnavailable)?,
            sequence: EventSequence::new(snapshot.audit_high_water),
            occurred_at: snapshot.last_wall_at,
            actor: metadata.actor.clone().unwrap_or_else(system_actor),
            device_id: None,
            session_id: metadata.session_id.clone(),
            claim_id: metadata.claim_id.clone(),
            claim_epoch: metadata.claim_epoch,
            fence_epoch: metadata.fence_epoch,
            operation_id: metadata.operation_id.clone(),
            target_id: metadata.scope.as_ref().map(|scope| scope.target_id.clone()),
            target_lineage_id: metadata
                .scope
                .as_ref()
                .map(|scope| scope.target_lineage_id.clone()),
            authority_scope: metadata.scope.clone(),
            pairing_id: metadata
                .scope
                .as_ref()
                .and_then(|scope| scope.pairing_id.clone()),
            origin_peer_id: metadata
                .scope
                .as_ref()
                .and_then(|scope| scope.origin_peer_id.clone()),
            remote_principal_id: metadata
                .scope
                .as_ref()
                .and_then(|scope| scope.remote_principal_id.clone()),
            phone_app_id: None,
            paired_computer_peer_id: None,
            phone_app_runtime_evidence: None,
            human_confirmation: None,
            request_id: Some(metadata.context.request_id.clone()),
            correlation_id: Some(metadata.context.correlation_id.clone()),
            event,
        };
        record.validate().map_err(|_| ErrorCode::AuditUnavailable)?;
        self.audit.append(record)
    }

    pub fn connect(
        &self,
        request: super::model::DesktopConnectRequest,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        let lineage = request.binding.authority_scope.target_lineage_id.clone();
        let outcome = self.apply(DesktopAuthorityCommand::Connect(request))?.1;
        // This runtime now owns the lineage's live claim. The record is
        // runtime-local and non-durable, so a restarted runtime does not
        // inherit it and refuses the lineage until recovery fences the prior
        // owner.
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.granted_lineages.insert(lineage.clone());
            state.held_lineages.insert(lineage);
        }
        Ok(outcome)
    }

    pub fn activate(
        &self,
        command: DesktopActivateCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        Ok(self.apply(DesktopAuthorityCommand::Activate(command))?.1)
    }

    pub fn lease(
        &self,
        request: DesktopLeaseCommandRequest,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        Ok(self.apply(DesktopAuthorityCommand::Lease(request))?.1)
    }

    pub fn fence(
        &self,
        command: DesktopFenceCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        let binding = command.binding.clone();
        let (_, outcome) = self.apply(DesktopAuthorityCommand::Fence(command))?;
        if let DesktopAuthorityOutcome::Fenced { fence_epoch, .. } = &outcome {
            self.cancel_and_confirm(&binding, *fence_epoch);
            // The lineage's claim is revoked, so this runtime no longer owns it.
            self.forget_granted_lineage(&binding.authority_scope.target_lineage_id);
        }
        Ok(outcome)
    }

    pub fn heartbeat(
        &self,
        command: DesktopHeartbeatCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        Ok(self.apply(DesktopAuthorityCommand::Heartbeat(command))?.1)
    }

    pub fn human_takeover(
        &self,
        command: DesktopHumanTakeoverCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        let binding = command.binding.clone();
        let (_, outcome) = self.apply(DesktopAuthorityCommand::HumanTakeover(command))?;
        if let DesktopAuthorityOutcome::HumanTakeover { fence_epoch } = &outcome {
            self.cancel_and_confirm(&binding, *fence_epoch);
            // The takeover fences the lineage's session and revokes its claim,
            // so this runtime no longer owns it.
            self.forget_granted_lineage(&binding.authority_scope.target_lineage_id);
        }
        Ok(outcome)
    }

    pub fn release(
        &self,
        command: DesktopReleaseCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        let binding = command.binding.clone();
        let (_, outcome) = self.apply(DesktopAuthorityCommand::Release(command))?;
        if let DesktopAuthorityOutcome::Released { fence_epoch } = &outcome {
            self.cancel_and_confirm(&binding, *fence_epoch);
            // The lineage's claim is revoked, so this runtime no longer owns it.
            self.forget_granted_lineage(&binding.authority_scope.target_lineage_id);
        }
        Ok(outcome)
    }

    /// Drop the runtime-local grant record for one lineage.
    ///
    /// The record exists only while this runtime holds the lineage's live
    /// claim. A fence, a release and a recovery all end that hold.
    fn forget_granted_lineage(&self, lineage: &TargetLineageId) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .granted_lineages
            .remove(lineage);
    }

    fn cancel_and_confirm(
        &self,
        binding: &DesktopBackendBinding,
        fence_epoch: mgo_core::phase1::identity::FenceEpoch,
    ) -> bool {
        let adapter = match self.adapter.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(adapter) => Arc::clone(adapter),
                None => {
                    self.mark_backend_uncertain();
                    return false;
                }
            },
            Err(_) => {
                self.mark_backend_uncertain();
                return false;
            }
        };
        let confirmed = adapter.cancel_and_confirm(binding, fence_epoch).is_ok();
        if !confirmed {
            self.mark_backend_uncertain();
        }
        confirmed
    }

    pub fn recover_with_activation_recovery(
        &self,
        context: DesktopRequestContext,
        activation_recovery: Option<&dyn super::model::DesktopActivationRecovery>,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        let outcome = self
            .apply(DesktopAuthorityCommand::Recover(
                super::model::DesktopRecoverCommand {
                    wall_at: self.clock.wall_at(),
                    monotonic_at: self.clock.monotonic_at(),
                    context,
                },
            ))?
            .1;
        if let DesktopAuthorityOutcome::Recovered { report } = &outcome {
            let snapshot = self.snapshot()?.ok_or(ErrorCode::LedgerCorrupt)?;
            let mut cancellation_uncertain = false;
            for session_id in &report.fenced_sessions {
                let session = snapshot
                    .sessions
                    .get(session_id)
                    .ok_or(ErrorCode::LedgerCorrupt)?;
                let transport_generation = snapshot
                    .transport_high_water
                    .get(&session.authority_scope.target_lineage_id)
                    .copied()
                    .ok_or(ErrorCode::LedgerCorrupt)?;
                let binding = DesktopBackendBinding {
                    authority_scope: session.authority_scope.clone(),
                    session_id: session.session_id.clone(),
                    daemon_boot_id: session.daemon_boot_id.clone(),
                    daemon_instance_id: session.daemon_instance_id.clone(),
                    backend_instance_id: session.backend_instance_id.clone(),
                    transport_generation,
                    destination_epoch: 0,
                };
                if !self.cancel_and_confirm(&binding, session.claim.fence_epoch) {
                    cancellation_uncertain = true;
                }
            }
            let mut unresolved_activation = false;
            if let Some(recovery) = activation_recovery {
                for lease_id in &report.unresolved_activation_receipts {
                    let receipt = snapshot
                        .activation_receipts
                        .get(lease_id)
                        .cloned()
                        .ok_or(ErrorCode::LedgerCorrupt)?;
                    match recovery.recover_activation(&receipt, self.clock.wall_at()) {
                        Ok(lease) if lease == receipt.lease => {
                            let mut confirmed = receipt;
                            confirmed.state = super::model::DesktopActivationState::Confirmed;
                            confirmed.session.state =
                                mgo_core::phase1::target::TargetSessionState::Ready;
                            if self.record_activation_receipt(confirmed).is_err() {
                                unresolved_activation = true;
                            }
                        }
                        _ => unresolved_activation = true,
                    }
                }
            } else if !report.unresolved_activation_receipts.is_empty() {
                unresolved_activation = true;
            }
            // Recovery fences every lineage it finds, so this runtime no longer
            // holds any of them. The grant records must not survive it.
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.granted_lineages.clear();
                state.held_lineages.clear();
            }
            let uncertain = !report.unknown_operations.is_empty()
                || unresolved_activation
                || cancellation_uncertain;
            self.set_backend_uncertain(uncertain);
            self.set_status(if uncertain {
                DesktopAuthorityStatus::BackendUncertain
            } else {
                DesktopAuthorityStatus::Available
            });
        }
        Ok(outcome)
    }

    pub fn recover(
        &self,
        context: DesktopRequestContext,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        self.recover_with_activation_recovery(context, None)
    }

    pub(crate) fn record_activation_receipt(
        &self,
        receipt: super::model::DesktopActivationReceipt,
    ) -> Result<DesktopAuthorityOutcome, DesktopRuntimeError> {
        Ok(self
            .apply(DesktopAuthorityCommand::RecordPeerActivation(Box::new(
                super::model::DesktopRecordPeerActivationCommand {
                    receipt,
                    wall_at: self.clock.wall_at(),
                    monotonic_at: self.clock.monotonic_at(),
                },
            )))?
            .1)
    }

    fn retained_input_outcome(
        &self,
        request: &DesktopReserveCommand,
    ) -> Result<Option<DesktopInputOutcome>, DesktopRuntimeError> {
        let envelope = &request.envelope;
        validate_desktop_scope(&envelope.authority_scope)?;
        let key = IdempotencyKeyScope::new(
            envelope.authority_scope.clone(),
            envelope.authority_scope.target_id.clone(),
            envelope.actor.actor_id.clone(),
            envelope.idempotency_key.clone(),
        )?;
        let snapshot =
            load_validated_snapshot(self.store.as_ref())?.ok_or(ErrorCode::LedgerCorrupt)?;
        let Some(existing) = snapshot.idempotency.get(&key) else {
            return Ok(None);
        };
        if existing.original_scope != envelope.original_scope
            || existing.canonical_hash != envelope.canonical_hash
            || existing.operation_id != envelope.operation_id
        {
            return Err(ErrorCode::IdempotencyConflict.into());
        }
        Ok(Some(match existing.state {
            IdempotencyRecordState::InProgress => DesktopInputOutcome::DuplicateInProgress {
                record: existing.clone(),
            },
            IdempotencyRecordState::Terminal => DesktopInputOutcome::DuplicateTerminal {
                record: existing.clone(),
            },
        }))
    }

    pub fn input(
        &self,
        request: DesktopReserveCommand,
    ) -> Result<DesktopInputOutcome, DesktopRuntimeError> {
        if let Some(outcome) = self.retained_input_outcome(&request)? {
            return Ok(outcome);
        }
        let envelope = request.envelope.clone();
        let request_context = request.context.clone();
        let (_, reserved) = self.apply(DesktopAuthorityCommand::Reserve(request))?;
        let record = match reserved {
            DesktopAuthorityOutcome::Reserved { record } => record,
            DesktopAuthorityOutcome::DuplicateInProgress { record } => {
                return Ok(DesktopInputOutcome::DuplicateInProgress { record });
            }
            DesktopAuthorityOutcome::DuplicateTerminal { record } => {
                return Ok(DesktopInputOutcome::DuplicateTerminal { record });
            }
            _ => return Err(ErrorCode::InvalidRequest.into()),
        };
        let key_scope = record.key_scope()?;
        self.apply(DesktopAuthorityCommand::RecordDispatchIntent(
            DesktopRecordDispatchIntentCommand {
                key_scope: key_scope.clone(),
                operation_id: record.operation_id.clone(),
                wall_at: self.clock.wall_at(),
                monotonic_at: self.clock.monotonic_at(),
                context: request_context.clone(),
            },
        ))?;
        let adapter = match self.adapter.lock() {
            Ok(guard) => match guard.as_ref() {
                Some(adapter) => Arc::clone(adapter),
                None => {
                    self.mark_backend_uncertain();
                    return Err(ErrorCode::BackendError.into());
                }
            },
            Err(_) => {
                self.mark_backend_uncertain();
                return Err(ErrorCode::BackendError.into());
            }
        };
        let dispatched_at = self.clock.wall_at();
        let dispatch = match adapter.dispatch(&envelope, record.accepted_at, dispatched_at) {
            Ok(dispatch) => dispatch,
            Err(error) => {
                self.set_backend_uncertain(true);
                return Err(error.into());
            }
        };
        let DesktopAdapterDispatch { receipt, result } = dispatch;
        if let Err(error) = validate_desktop_adapter_result(&record, &receipt, &result) {
            self.set_backend_uncertain(true);
            return Err(error);
        }
        match self.apply(DesktopAuthorityCommand::Commit(DesktopCommitCommand {
            key_scope,
            operation_id: record.operation_id,
            receipt,
            result,
            wall_at: self.clock.wall_at(),
            monotonic_at: self.clock.monotonic_at(),
            context: request_context,
        })) {
            Ok((_, DesktopAuthorityOutcome::Committed { record })) => {
                Ok(DesktopInputOutcome::Dispatched { record })
            }
            Ok(_) => {
                self.set_backend_uncertain(true);
                Err(ErrorCode::OutcomeUnknown.into())
            }
            Err(error) => {
                self.set_backend_uncertain(true);
                Err(error)
            }
        }
    }

    pub fn observe(
        &self,
        binding: &DesktopBackendBinding,
        observation: &TargetObservation,
        wall_at: TimestampMs,
        monotonic_at: MonotonicMillis,
    ) -> Result<(), DesktopRuntimeError> {
        self.ensure_global_admission()?;
        self.ensure_lineage_admission(&binding.authority_scope.target_lineage_id)?;
        let snapshot =
            load_validated_snapshot(self.store.as_ref())?.ok_or(ErrorCode::LedgerCorrupt)?;
        let session = usable_session(&snapshot, binding, wall_at, monotonic_at)?;
        observation.validate_against_session(&session, wall_at)?;
        Ok(())
    }

    pub fn authorize_remote_request(
        &self,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
        monotonic_at: MonotonicMillis,
    ) -> Result<AuthorizeRemoteReply, DesktopRuntimeError> {
        self.ensure_global_admission()?;
        request.validate()?;
        actor.validate()?;
        if request.actor_id != actor.actor_id {
            return Err(ErrorCode::ActorMismatch.into());
        }
        let snapshot =
            load_validated_snapshot(self.store.as_ref())?.ok_or(ErrorCode::LedgerCorrupt)?;
        let session = snapshot
            .sessions
            .get(&request.session.session_id)
            .ok_or(ErrorCode::StaleSession)?;
        if !peer_session_matches(session, &request.session)
            || session.authority_scope.control_direction != ControlDirection::ConnectedComputer
            || !session.is_usable_at(request.requested_at)
            || session.actor_id != actor.actor_id
            || snapshot
                .fence_high_water
                .get(&session.authority_scope.target_lineage_id)
                != Some(&session.claim.fence_epoch)
            || snapshot
                .session_high_water
                .get(&session.authority_scope.target_lineage_id)
                != Some(&session.session_generation)
            || snapshot
                .claim_high_water
                .get(&session.authority_scope.target_lineage_id)
                != Some(&session.claim.claim_epoch)
        {
            return Err(ErrorCode::StaleSession.into());
        }
        validate_desktop_scope(&session.authority_scope)?;
        // The lineage of the session the peer addressed is known only now, so
        // the per-lineage admission check runs here.
        self.ensure_lineage_admission(&session.authority_scope.target_lineage_id)?;
        let lease = session
            .remote_lease
            .as_ref()
            .ok_or(ErrorCode::StaleSession)?;
        let receipt = snapshot
            .activation_receipts
            .get(&lease.lease_id)
            .ok_or(ErrorCode::StaleSession)?;
        if receipt.state != super::model::DesktopActivationState::Confirmed
            || monotonic_at >= receipt.expires_monotonic_at
        {
            return Err(ErrorCode::StaleSession.into());
        }
        let reply = AuthorizeRemoteReply {
            operation_id: request.operation_id.clone(),
            authorized_at: request.requested_at,
            claim_scope: session.claim.clone(),
        };
        reply.validate(request)?;
        Ok(reply)
    }

    pub fn reconcile_remote_operation(
        &self,
        request: &ReconcileRemoteRequest,
        _monotonic_at: MonotonicMillis,
    ) -> Result<Option<TimestampMs>, DesktopRuntimeError> {
        request.session.validate()?;
        let snapshot =
            load_validated_snapshot(self.store.as_ref())?.ok_or(ErrorCode::LedgerCorrupt)?;
        let session = snapshot
            .sessions
            .get(&request.session.session_id)
            .ok_or(ErrorCode::StaleSession)?;
        // Reconciliation is allowed after the session has been fenced. Match
        // stable runtime/claim identity, then validate the retained operation's
        // original fence rather than requiring the old remote lease to remain live.
        if !peer_session_stable_matches(session, &request.session) {
            return Err(ErrorCode::StaleSession.into());
        }
        let record = snapshot
            .idempotency
            .values()
            .find(|record| record.operation_id == request.operation_id)
            .ok_or(ErrorCode::InvalidRequest)?;
        if record.original_scope.session_id != request.session.session_id
            || record.original_scope.session_generation != request.session.session_generation
            || record.original_scope.claim_id != request.session.claim_id
            || record.original_scope.claim_epoch != request.session.claim_epoch
            || record.original_scope.fence_epoch != request.session.fence_epoch
        {
            return Err(ErrorCode::StaleSession.into());
        }
        match (&record.state, &record.target_terminal_result) {
            (IdempotencyRecordState::InProgress, None) => match record.dispatch_intent {
                DispatchIntent::NotRecorded => Ok(None),
                DispatchIntent::Recorded | DispatchIntent::Unknown => {
                    Err(ErrorCode::OutcomeUnknown.into())
                }
            },
            (IdempotencyRecordState::Terminal, Some(result)) => match result.state {
                mgo_core::phase1::result::OperationState::OutcomeUnknown => {
                    Err(ErrorCode::OutcomeUnknown.into())
                }
                _ => Ok(result
                    .reconciled_at
                    .or(result.finished_at)
                    .or(Some(request.observed_at))),
            },
            _ => Err(ErrorCode::LedgerCorrupt.into()),
        }
    }
}

fn initial_status(snapshot: &DesktopAuthoritySnapshot) -> DesktopAuthorityStatus {
    let backend_uncertain = snapshot.idempotency.values().any(|record| {
        record.state == IdempotencyRecordState::InProgress
            || record
                .target_terminal_result
                .as_ref()
                .is_some_and(|result| {
                    result.state == mgo_core::phase1::result::OperationState::OutcomeUnknown
                })
    }) || snapshot
        .activation_receipts
        .values()
        .any(|receipt| receipt.state == super::model::DesktopActivationState::Prepared);
    if backend_uncertain {
        DesktopAuthorityStatus::BackendUncertain
    } else if snapshot.claims.values().any(|claim| {
        matches!(
            claim.state,
            ClaimState::Granted | ClaimState::Reserved | ClaimState::Uncertain
        )
    }) || snapshot.sessions.values().any(|session| {
        matches!(
            session.state,
            mgo_core::phase1::target::TargetSessionState::Open
                | mgo_core::phase1::target::TargetSessionState::Ready
                | mgo_core::phase1::target::TargetSessionState::Degraded
        )
    }) {
        DesktopAuthorityStatus::OwnershipUncertain
    } else {
        DesktopAuthorityStatus::Available
    }
}

fn validate_desktop_adapter_result(
    record: &mgo_core::phase1::idempotency::IdempotencyRecord,
    receipt: &mgo_core::phase1::action::DispatchReceipt,
    result: &mgo_core::phase1::target::TargetOperationResult,
) -> Result<(), DesktopRuntimeError> {
    // The frozen `DispatchReceipt` exposes `validate_against_result`, which
    // cross-checks the receipt against a core `OperationResult`. The daemon
    // works with `TargetOperationResult`, so the daemon-local cross-check
    // below performs the same acceptance/timestamp invariants.
    result.validate()?;
    validate_receipt_against_target_result(receipt, result)?;
    if result.operation_id != record.operation_id
        || result.actor_id != record.actor_id
        || result.authority_scope != record.original_scope.authority
        || result.session_id != record.original_scope.session_id
        || result.claim_id != record.original_scope.claim_id
        || result.claim_epoch != record.original_scope.claim_epoch
        || result.fence_epoch != record.original_scope.fence_epoch
        || result.accepted_at != record.accepted_at
    {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(())
}

fn usable_session(
    snapshot: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
    wall_at: TimestampMs,
    monotonic_at: MonotonicMillis,
) -> Result<TargetSession, DesktopRuntimeError> {
    binding.validate()?;
    let session = snapshot
        .sessions
        .get(&binding.session_id)
        .ok_or(ErrorCode::StaleSession)?
        .clone();
    if session.authority_scope != binding.authority_scope
        || session.daemon_boot_id != binding.daemon_boot_id
        || session.daemon_instance_id != binding.daemon_instance_id
        || session.backend_instance_id != binding.backend_instance_id
        || snapshot
            .transport_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&binding.transport_generation)
        || snapshot
            .session_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&session.session_generation)
        || snapshot
            .fence_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&session.claim.fence_epoch)
        || snapshot
            .claim_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&session.claim.claim_epoch)
        || !session.is_usable_at(wall_at)
    {
        return Err(ErrorCode::StaleSession.into());
    }
    if session.authority_scope.control_direction == ControlDirection::LocalDesktop {
        let claim = snapshot
            .claims
            .get(&session.authority_scope.target_lineage_id)
            .ok_or(ErrorCode::StaleClaim)?;
        if claim.state != ClaimState::Granted
            || claim.claim != session.claim
            || claim.session_id != session.session_id
            || claim.actor_id != session.actor_id
            || monotonic_at >= claim.expires_at
            || monotonic_at.0 >= claim.expires_at.0.saturating_sub(claim.safety_margin_ms)
        {
            return Err(ErrorCode::StaleClaim.into());
        }
    } else if let Some(lease) = &session.remote_lease {
        let receipt = snapshot
            .activation_receipts
            .get(&lease.lease_id)
            .ok_or(ErrorCode::StaleSession)?;
        if receipt.state != super::model::DesktopActivationState::Confirmed
            || monotonic_at >= receipt.expires_monotonic_at
        {
            return Err(ErrorCode::StaleSession.into());
        }
    }
    Ok(session)
}

fn peer_session_matches(
    session: &TargetSession,
    peer: &mgo_core::peer_ports::PeerSessionHandle,
) -> bool {
    peer_session_stable_matches(session, peer)
        && session.claim.fence_epoch == peer.fence_epoch
        && session.remote_lease == peer.remote_lease
}

fn peer_session_stable_matches(
    session: &TargetSession,
    peer: &mgo_core::peer_ports::PeerSessionHandle,
) -> bool {
    session.authority_scope == peer.authority_scope
        && session.session_id == peer.session_id
        && session.session_generation == peer.session_generation
        && session.daemon_boot_id == peer.daemon_boot_id
        && session.daemon_instance_id == peer.daemon_instance_id
        && session.backend_instance_id == peer.backend_instance_id
        && session.protocol_version == peer.protocol_version
        && session.schema_version == peer.schema_version
        && session.claim.claim_id == peer.claim_id
        && session.claim.claim_epoch == peer.claim_epoch
        && session.capabilities == peer.capabilities
        && session.policy == peer.policy
}

#[derive(Debug, Clone)]
struct AuditMetadata {
    scope: Option<mgo_core::phase1::domain::AuthorityScope>,
    session_id: Option<mgo_core::phase1::identity::SessionId>,
    claim_id: Option<mgo_core::phase1::identity::ClaimId>,
    claim_epoch: Option<mgo_core::phase1::identity::ClaimEpoch>,
    fence_epoch: Option<mgo_core::phase1::identity::FenceEpoch>,
    operation_id: Option<mgo_core::phase1::identity::OperationId>,
    actor: Option<AuditActor>,
    action: Option<mgo_core::phase1::action::ActionAuditSummary>,
    lease_renewed: bool,
    fence_trigger: Option<FenceTrigger>,
    context: DesktopRequestContext,
}

impl AuditMetadata {
    fn from_command(command: &DesktopAuthorityCommand) -> Self {
        let mut metadata = Self {
            scope: None,
            session_id: None,
            claim_id: None,
            claim_epoch: None,
            fence_epoch: None,
            operation_id: None,
            actor: None,
            action: None,
            lease_renewed: false,
            fence_trigger: None,
            context: command.context().clone(),
        };
        match command {
            DesktopAuthorityCommand::Connect(request) => {
                metadata.bind_binding(&request.binding, Some(request.claim_id.clone()), None, None);
                metadata.actor = Some(AuditActor {
                    actor_id: Some(request.actor_id.clone()),
                    actor_class: ActorClass::AiOrUntrustedSameUser,
                });
            }
            DesktopAuthorityCommand::Activate(request) => {
                metadata.bind_binding(
                    &request.binding,
                    Some(request.claim_id.clone()),
                    Some(request.claim_epoch),
                    Some(request.fence_epoch),
                );
            }
            DesktopAuthorityCommand::Lease(request) => {
                metadata.bind_binding(
                    &request.binding,
                    Some(request.claim_id.clone()),
                    Some(request.claim_epoch),
                    Some(request.fence_epoch),
                );
                metadata.lease_renewed = matches!(
                    &request.operation,
                    super::model::DesktopLeaseOperation::Renew { .. }
                );
            }
            DesktopAuthorityCommand::Reserve(request) => {
                metadata.bind_envelope(&request.envelope);
                metadata.action = Some(redact_action(
                    &request.envelope.action,
                    &RedactionPolicy::default(),
                ));
            }
            DesktopAuthorityCommand::RecordDispatchIntent(request) => {
                metadata.operation_id = Some(request.operation_id.clone());
            }
            DesktopAuthorityCommand::Commit(request) => {
                metadata.operation_id = Some(request.operation_id.clone());
                metadata.scope = Some(request.result.authority_scope.clone());
                metadata.session_id = Some(request.result.session_id.clone());
                metadata.claim_id = Some(request.result.claim_id.clone());
                metadata.claim_epoch = Some(request.result.claim_epoch);
                metadata.fence_epoch = Some(request.result.fence_epoch);
            }
            DesktopAuthorityCommand::Recover(_) => {}
            DesktopAuthorityCommand::Fence(request) => {
                metadata.bind_binding(&request.binding, None, None, Some(request.next_fence_epoch));
                metadata.fence_trigger = Some(request.trigger);
            }
            DesktopAuthorityCommand::Heartbeat(request) => {
                metadata.bind_binding(
                    &request.binding,
                    Some(request.claim_id.clone()),
                    Some(request.claim_epoch),
                    None,
                );
            }
            DesktopAuthorityCommand::HumanTakeover(request) => {
                metadata.bind_binding(&request.binding, None, None, None);
                metadata.actor = Some(audit_actor(&request.actor));
                metadata.fence_trigger = Some(FenceTrigger::HumanTakeover);
            }
            DesktopAuthorityCommand::Release(request) => {
                metadata.bind_binding(&request.binding, None, None, None);
                metadata.fence_trigger = Some(FenceTrigger::Shutdown);
            }
            DesktopAuthorityCommand::RecordPeerActivation(command) => {
                metadata.bind_session(&command.receipt.session);
                // Direction-D activation is an AI/untrusted remote action;
                // the canonical mapping preflight has already proven this
                // exact actor before the durable receipt is prepared.
                metadata.actor = Some(AuditActor {
                    actor_id: Some(command.receipt.session.actor_id.clone()),
                    actor_class: ActorClass::AiOrUntrustedSameUser,
                });
            }
        }
        metadata
    }

    fn bind_binding(
        &mut self,
        binding: &DesktopBackendBinding,
        claim_id: Option<mgo_core::phase1::identity::ClaimId>,
        claim_epoch: Option<mgo_core::phase1::identity::ClaimEpoch>,
        fence_epoch: Option<mgo_core::phase1::identity::FenceEpoch>,
    ) {
        self.scope = Some(binding.authority_scope.clone());
        self.session_id = Some(binding.session_id.clone());
        self.claim_id = claim_id;
        self.claim_epoch = claim_epoch;
        self.fence_epoch = fence_epoch;
    }

    fn bind_envelope(&mut self, envelope: &TargetActionEnvelope) {
        self.scope = Some(envelope.authority_scope.clone());
        self.session_id = Some(envelope.session_id.clone());
        self.claim_id = Some(envelope.claim_id.clone());
        self.claim_epoch = Some(envelope.claim_epoch);
        self.fence_epoch = Some(envelope.fence_epoch);
        self.operation_id = Some(envelope.operation_id.clone());
        self.actor = Some(audit_actor(&envelope.actor));
    }

    fn bind_session(&mut self, session: &TargetSession) {
        self.scope = Some(session.authority_scope.clone());
        self.session_id = Some(session.session_id.clone());
        self.claim_id = Some(session.claim.claim_id.clone());
        self.claim_epoch = Some(session.claim.claim_epoch);
        self.fence_epoch = Some(session.claim.fence_epoch);
    }
}

fn audit_event(
    outcome: &DesktopAuthorityOutcome,
    metadata: &AuditMetadata,
) -> Result<AuditEvent, ErrorCode> {
    Ok(match outcome {
        DesktopAuthorityOutcome::Connected { claim_epoch, .. }
        | DesktopAuthorityOutcome::Activated { claim_epoch, .. } => {
            let to = if matches!(outcome, DesktopAuthorityOutcome::Activated { .. }) {
                ClaimState::Granted
            } else {
                ClaimState::Reserved
            };
            AuditEvent::ClaimChanged {
                transition: ClaimAuditTransition {
                    claim_id: metadata
                        .claim_id
                        .clone()
                        .ok_or(ErrorCode::AuditUnavailable)?,
                    claim_epoch: *claim_epoch,
                    from: ClaimState::Reserved,
                    to,
                    reason: None,
                },
            }
        }
        DesktopAuthorityOutcome::Heartbeat { .. } => AuditEvent::ClaimChanged {
            transition: ClaimAuditTransition {
                claim_id: metadata
                    .claim_id
                    .clone()
                    .ok_or(ErrorCode::AuditUnavailable)?,
                claim_epoch: metadata.claim_epoch.ok_or(ErrorCode::AuditUnavailable)?,
                from: ClaimState::Granted,
                to: ClaimState::Granted,
                reason: None,
            },
        },
        DesktopAuthorityOutcome::LeaseChanged { lease_id, state } => AuditEvent::LeaseChanged {
            lease_id: lease_id.clone(),
            state: *state,
            outcome: match state {
                LeaseState::Active => {
                    if metadata.lease_renewed {
                        LeaseAuditOutcome::Renewed
                    } else {
                        LeaseAuditOutcome::Granted
                    }
                }
                LeaseState::Released => LeaseAuditOutcome::Released,
                LeaseState::Expired => LeaseAuditOutcome::Expired,
                LeaseState::Fenced => LeaseAuditOutcome::Fenced,
            },
        },
        DesktopAuthorityOutcome::Reserved { .. } => AuditEvent::ActionAdmitted {
            operation_id: metadata
                .operation_id
                .clone()
                .ok_or(ErrorCode::AuditUnavailable)?,
            action: metadata.action.clone().ok_or(ErrorCode::AuditUnavailable)?,
        },
        DesktopAuthorityOutcome::DispatchIntentRecorded { .. } => AuditEvent::ActionDispatched {
            operation_id: metadata
                .operation_id
                .clone()
                .ok_or(ErrorCode::AuditUnavailable)?,
        },
        DesktopAuthorityOutcome::Committed { record } => AuditEvent::ActionResult {
            operation_id: record.operation_id.clone(),
            result: OperationResultSummary {
                state: record
                    .target_terminal_result
                    .as_ref()
                    .ok_or(ErrorCode::AuditUnavailable)?
                    .state,
                outcome: record
                    .target_terminal_result
                    .as_ref()
                    .ok_or(ErrorCode::AuditUnavailable)?
                    .outcome,
                was_dispatched: record
                    .target_terminal_result
                    .as_ref()
                    .ok_or(ErrorCode::AuditUnavailable)?
                    .was_dispatched,
                lease_invalidated: record
                    .target_terminal_result
                    .as_ref()
                    .ok_or(ErrorCode::AuditUnavailable)?
                    .lease_invalidated,
                error: record
                    .target_terminal_result
                    .as_ref()
                    .ok_or(ErrorCode::AuditUnavailable)?
                    .error,
            },
        },
        DesktopAuthorityOutcome::Fenced { fence_epoch, .. }
        | DesktopAuthorityOutcome::HumanTakeover { fence_epoch, .. }
        | DesktopAuthorityOutcome::Released { fence_epoch, .. } => AuditEvent::FenceChanged {
            transition: FenceAuditTransition {
                previous_fence_epoch: match outcome {
                    DesktopAuthorityOutcome::Fenced {
                        previous_fence_epoch,
                        ..
                    } => *previous_fence_epoch,
                    _ => mgo_core::phase1::identity::FenceEpoch::new(
                        fence_epoch
                            .get()
                            .checked_sub(1)
                            .ok_or(ErrorCode::AuditUnavailable)?,
                    ),
                },
                fence_epoch: *fence_epoch,
                trigger: metadata.fence_trigger.ok_or(ErrorCode::AuditUnavailable)?,
                queued_ai_removed: 0,
                cancellation_requested: false,
                journaled: true,
            },
        },
        DesktopAuthorityOutcome::Recovered { report } => AuditEvent::RecoveryDecision {
            decision: if report.fenced_sessions.is_empty()
                && report.unknown_operations.is_empty()
                && report.unresolved_activation_receipts.is_empty()
            {
                RecoveryDecision::Ready
            } else {
                RecoveryDecision::FencedPendingReconciliation
            },
        },
        DesktopAuthorityOutcome::PeerActivationConfirmed { lease } => {
            AuditEvent::RemoteLeaseIssued {
                lease_id: lease.lease_id.clone(),
                target_session_id: lease.target_session_id.clone(),
                expires_at: lease.expires_at,
            }
        }
        DesktopAuthorityOutcome::DispatchIntentAlreadyRecorded { .. }
        | DesktopAuthorityOutcome::PeerActivationPrepared { .. }
        | DesktopAuthorityOutcome::PeerActivationAlreadyRecorded { .. } => {
            return Err(ErrorCode::AuditUnavailable);
        }
        DesktopAuthorityOutcome::DuplicateInProgress { .. }
        | DesktopAuthorityOutcome::DuplicateTerminal { .. } => {
            return Err(ErrorCode::AuditUnavailable);
        }
    })
}

fn audit_actor(actor: &ActorIdentity) -> AuditActor {
    AuditActor {
        actor_id: Some(actor.actor_id.clone()),
        actor_class: actor.actor_class,
    }
}

fn system_actor() -> AuditActor {
    AuditActor {
        actor_id: None,
        actor_class: ActorClass::AiOrUntrustedSameUser,
    }
}
