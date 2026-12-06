//! Deterministic process-local store implementing the atomic authority boundary.
//!
//! This is a regression/fixture store, not production persistence. All state is
//! cloned before a transition; invalid transitions leave the prior revision intact.

use std::collections::BTreeSet;

use mgo_core::phase1::{
    audit::FenceTrigger,
    claim::ClaimState,
    domain::ControlDirection,
    error::ErrorCode,
    human::ActorClass,
    idempotency::{DispatchIntent, IdempotencyKeyScope, IdempotencyRecord, IdempotencyRecordState},
    identity::{ClaimEpoch, FenceEpoch, MonotonicMillis, SessionGeneration},
    session::LeaseState,
    target::{
        TargetCapabilitySnapshot, TargetClaimScope, TargetLease, TargetLeaseKey,
        TargetPolicySnapshot, TargetSession, TargetSessionState,
    },
    version::{ProtocolVersion, SchemaVersion},
};

use super::model::{
    DesktopActivateCommand, DesktopAuthorityCommand, DesktopAuthorityConfig,
    DesktopAuthorityOutcome, DesktopAuthoritySnapshot, DesktopAuthorityStore,
    DesktopBackendBinding, DesktopCommitCommand, DesktopDurableClaim, DesktopDurableLease,
    DesktopFenceEvidence, DesktopHeartbeatCommand, DesktopLeaseCommandRequest,
    DesktopLeaseOperation, DesktopRecordDispatchIntentCommand, DesktopRecoveryReport,
    DesktopReserveCommand, DesktopStoreError, unknown_result_for_record, validate_desktop_scope,
    validate_receipt_against_target_result,
};

#[derive(Debug, Default)]
pub struct MockDesktopAuthorityStore {
    state: std::sync::Mutex<Option<DesktopAuthoritySnapshot>>,
}

impl MockDesktopAuthorityStore {
    pub fn new(config: DesktopAuthorityConfig) -> Result<Self, DesktopStoreError> {
        config.validate()?;
        Ok(Self {
            state: std::sync::Mutex::new(Some(DesktopAuthoritySnapshot::new(config))),
        })
    }

    fn apply_transition(
        state: &mut DesktopAuthoritySnapshot,
        command: DesktopAuthorityCommand,
    ) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
        let wall_at = command.wall_at();
        let monotonic_at = command.monotonic_at();
        if wall_at < state.last_wall_at || monotonic_at < state.last_monotonic_at {
            return Err(DesktopStoreError::Rejected(ErrorCode::InvalidRequest));
        }
        let outcome = match command {
            DesktopAuthorityCommand::Connect(request) => connect(state, request)?,
            DesktopAuthorityCommand::Activate(command) => activate(state, command)?,
            DesktopAuthorityCommand::Lease(request) => lease(state, request)?,
            DesktopAuthorityCommand::Reserve(request) => reserve(state, request)?,
            DesktopAuthorityCommand::RecordDispatchIntent(request) => {
                record_dispatch_intent(state, request)?
            }
            DesktopAuthorityCommand::Commit(request) => commit(state, request)?,
            DesktopAuthorityCommand::Recover(request) => recover(
                state,
                request.wall_at,
                request.monotonic_at,
                request.context,
            )?,
            DesktopAuthorityCommand::Fence(request) => fence(
                state,
                request.binding,
                request.expected_fence_epoch,
                request.next_fence_epoch,
                request.trigger,
                request.wall_at,
                request.context,
            )?,
            DesktopAuthorityCommand::Heartbeat(request) => heartbeat(state, request)?,
            DesktopAuthorityCommand::HumanTakeover(request) => human_takeover(state, request)?,
            DesktopAuthorityCommand::Release(request) => {
                release(state, request.binding, request.wall_at, request.context)?
            }
            DesktopAuthorityCommand::RecordPeerActivation(command) => {
                record_peer_activation(state, command.receipt)?
            }
        };
        let no_op = matches!(
            &outcome,
            DesktopAuthorityOutcome::DuplicateInProgress { .. }
                | DesktopAuthorityOutcome::DuplicateTerminal { .. }
                | DesktopAuthorityOutcome::DispatchIntentAlreadyRecorded { .. }
                | DesktopAuthorityOutcome::PeerActivationAlreadyRecorded { .. }
        );
        if !no_op {
            state.last_wall_at = wall_at;
            state.last_monotonic_at = monotonic_at;
            state.revision = state
                .revision
                .checked_add(1)
                .ok_or(DesktopStoreError::Rejected(ErrorCode::LedgerUnavailable))?;
            state.audit_high_water = state
                .audit_high_water
                .checked_add(1)
                .ok_or(DesktopStoreError::Rejected(ErrorCode::LedgerUnavailable))?;
        }
        state.validate()?;
        Ok(outcome)
    }
}

impl DesktopAuthorityStore for MockDesktopAuthorityStore {
    fn load(&self) -> Result<Option<DesktopAuthoritySnapshot>, DesktopStoreError> {
        let state = self
            .state
            .lock()
            .map_err(|_| DesktopStoreError::Unavailable)?;
        Ok(state.clone())
    }

    fn apply(
        &self,
        expected_revision: u64,
        command: DesktopAuthorityCommand,
    ) -> Result<(DesktopAuthoritySnapshot, DesktopAuthorityOutcome), DesktopStoreError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| DesktopStoreError::Unavailable)?;
        let current = guard.as_ref().ok_or(DesktopStoreError::Corrupt(
            "desktop authority state is absent".into(),
        ))?;
        if current.revision != expected_revision {
            return Err(DesktopStoreError::RevisionConflict {
                expected: expected_revision,
                actual: current.revision,
            });
        }
        let mut candidate = current.clone();
        let outcome = Self::apply_transition(&mut candidate, command)?;
        *guard = Some(candidate.clone());
        Ok((candidate, outcome))
    }
}

fn rejected(code: ErrorCode) -> DesktopStoreError {
    DesktopStoreError::Rejected(code)
}

fn advance(previous: u64) -> Result<u64, DesktopStoreError> {
    previous
        .checked_add(1)
        .ok_or(rejected(ErrorCode::LedgerUnavailable))
}

fn validate_clock_state(
    state: &DesktopAuthoritySnapshot,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    monotonic_at: MonotonicMillis,
) -> Result<(), DesktopStoreError> {
    if wall_at < state.last_wall_at || monotonic_at < state.last_monotonic_at {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    Ok(())
}

fn check_binding(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
) -> Result<(), DesktopStoreError> {
    binding.validate()?;
    let lineage = &binding.authority_scope.target_lineage_id;
    if state.transport_high_water.get(lineage) != Some(&binding.transport_generation) {
        return Err(rejected(ErrorCode::StaleSession));
    }
    Ok(())
}

fn check_claim_identity(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
    claim_id: &mgo_core::phase1::identity::ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
) -> Result<DesktopDurableClaim, DesktopStoreError> {
    check_binding(state, binding)?;
    let lineage = &binding.authority_scope.target_lineage_id;
    if state.fence_high_water.get(lineage) != Some(&fence_epoch) {
        return Err(rejected(ErrorCode::StaleFence));
    }
    let durable = state
        .claims
        .get(lineage)
        .ok_or(rejected(ErrorCode::StaleClaim))?;
    if durable.claim.claim_id != *claim_id
        || durable.claim.claim_epoch != claim_epoch
        || durable.claim.fence_epoch != fence_epoch
        || durable.claim.authority_scope != binding.authority_scope
        || durable.session_id != binding.session_id
        || state.claim_high_water.get(lineage) != Some(&claim_epoch)
    {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    Ok(durable.clone())
}

fn check_claim(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
    claim_id: &mgo_core::phase1::identity::ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    monotonic_at: MonotonicMillis,
) -> Result<DesktopDurableClaim, DesktopStoreError> {
    let durable = check_claim_identity(state, binding, claim_id, claim_epoch, fence_epoch)?;
    if durable.state != ClaimState::Granted {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    if monotonic_at >= durable.expires_at {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    let safe_until = durable
        .expires_at
        .0
        .checked_sub(durable.safety_margin_ms)
        .ok_or(rejected(ErrorCode::OwnershipUncertain))?;
    if monotonic_at.0 >= safe_until {
        return Err(rejected(ErrorCode::OwnershipUncertain));
    }
    Ok(durable)
}

fn check_reserved_claim(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
    claim_id: &mgo_core::phase1::identity::ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    monotonic_at: MonotonicMillis,
) -> Result<DesktopDurableClaim, DesktopStoreError> {
    let durable = check_claim_identity(state, binding, claim_id, claim_epoch, fence_epoch)?;
    if durable.state != ClaimState::Reserved || monotonic_at < durable.issued_at {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    if monotonic_at >= durable.expires_at {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    let safe_until = durable
        .expires_at
        .0
        .checked_sub(durable.safety_margin_ms)
        .ok_or(rejected(ErrorCode::OwnershipUncertain))?;
    if monotonic_at.0 >= safe_until {
        return Err(rejected(ErrorCode::OwnershipUncertain));
    }
    Ok(durable)
}

fn check_session_binding(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
) -> Result<TargetSession, DesktopStoreError> {
    check_binding(state, binding)?;
    let session = state
        .sessions
        .get(&binding.session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?
        .clone();
    validate_desktop_scope(&session.authority_scope)?;
    if session.authority_scope != binding.authority_scope
        || session.daemon_boot_id != binding.daemon_boot_id
        || session.daemon_instance_id != binding.daemon_instance_id
        || session.backend_instance_id != binding.backend_instance_id
    {
        return Err(rejected(ErrorCode::StaleSession));
    }
    Ok(session)
}

fn check_ready_session(
    state: &DesktopAuthoritySnapshot,
    binding: &DesktopBackendBinding,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    monotonic_at: MonotonicMillis,
) -> Result<TargetSession, DesktopStoreError> {
    let session = check_session_binding(state, binding)?;
    if !matches!(
        session.state,
        TargetSessionState::Ready | TargetSessionState::Degraded
    ) || state
        .session_high_water
        .get(&session.authority_scope.target_lineage_id)
        != Some(&session.session_generation)
        || state
            .fence_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&session.claim.fence_epoch)
        || !session.is_usable_at(wall_at)
    {
        return Err(rejected(ErrorCode::StaleSession));
    }
    if session.authority_scope.control_direction == ControlDirection::LocalDesktop {
        check_claim(
            state,
            binding,
            &session.claim.claim_id,
            session.claim.claim_epoch,
            session.claim.fence_epoch,
            monotonic_at,
        )?;
        if let Some(lease) = &session.local_lease {
            let durable = state
                .leases
                .get(&lease.key.lease_id)
                .ok_or(rejected(ErrorCode::InvalidLease))?;
            if durable.state != LeaseState::Active
                || durable.lease != *lease
                || wall_at >= lease.expires_at
                || monotonic_at >= durable.expires_monotonic_at
            {
                return Err(rejected(ErrorCode::InvalidLease));
            }
        }
    } else {
        let lease = session
            .remote_lease
            .as_ref()
            .ok_or(rejected(ErrorCode::StaleSession))?;
        let receipt = state
            .activation_receipts
            .get(&lease.lease_id)
            .ok_or(rejected(ErrorCode::StaleSession))?;
        if receipt.state != super::model::DesktopActivationState::Confirmed
            || monotonic_at >= receipt.expires_monotonic_at
            || state
                .claim_high_water
                .get(&session.authority_scope.target_lineage_id)
                != Some(&session.claim.claim_epoch)
        {
            return Err(rejected(ErrorCode::StaleSession));
        }
    }
    Ok(session)
}

fn connect(
    state: &mut DesktopAuthoritySnapshot,
    request: super::model::DesktopConnectRequest,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    let binding = request.binding;
    binding.validate()?;
    if binding.authority_scope.control_direction != ControlDirection::LocalDesktop {
        return Err(rejected(ErrorCode::PermissionDenied));
    }
    request.backend_exclusivity.validate()?;
    let ttl = request.requested_claim_ttl_ms;
    // `DesktopAuthorityConfig::validate` requires `heartbeat_interval_ms +
    // claim_safety_margin_ms < claim_ttl_ms`. Accepting equality here would
    // issue a claim whose safe-until is exactly the first heartbeat instant,
    // so a caller following the documented cadence would always be refused by
    // `check_claim` with `OwnershipUncertain` on its first renewal.
    if ttl
        <= state
            .config
            .heartbeat_interval_ms
            .checked_add(state.config.claim_safety_margin_ms)
            .ok_or(rejected(ErrorCode::InvalidRequest))?
        || ttl > state.config.claim_ttl_ms
    {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    if state.sessions.contains_key(&binding.session_id) {
        return Err(rejected(ErrorCode::StaleSession));
    }
    let lineage = binding.authority_scope.target_lineage_id.clone();
    let previous_transport = state.transport_high_water.get(&lineage).copied();
    if previous_transport.is_some_and(|old| binding.transport_generation <= old) {
        return Err(rejected(ErrorCode::StaleSession));
    }
    if let Some(old) = state.claims.get(&lineage) {
        match old.state {
            ClaimState::Reserved | ClaimState::Granted => {
                if request.monotonic_at
                    < MonotonicMillis(old.expires_at.0.saturating_sub(old.safety_margin_ms))
                {
                    return Err(rejected(ErrorCode::DeviceClaimed));
                }
            }
            ClaimState::Uncertain => return Err(rejected(ErrorCode::DeviceClaimed)),
            ClaimState::Expired | ClaimState::Revoked => {}
        }
    }
    let claim_epoch = ClaimEpoch::new(advance(
        state
            .claim_high_water
            .get(&lineage)
            .map_or(0, |epoch| epoch.get()),
    )?);
    let session_generation = SessionGeneration::new(advance(
        state
            .session_high_water
            .get(&lineage)
            .map_or(0, |generation| generation.get()),
    )?);
    let fence_epoch = FenceEpoch::new(advance(
        state
            .fence_high_water
            .get(&lineage)
            .map_or(0, |epoch| epoch.get()),
    )?);
    let replaced_session = state
        .claims
        .get(&lineage)
        .and_then(|old| {
            (old.session_id != binding.session_id && old.state != ClaimState::Revoked)
                .then(|| old.session_id.clone())
        })
        .or_else(|| {
            let generation = state.session_high_water.get(&lineage)?;
            state
                .sessions
                .values()
                .find(|session| {
                    session.authority_scope.target_lineage_id == lineage
                        && session.session_generation == *generation
                        && session.session_id != binding.session_id
                        && matches!(
                            session.state,
                            TargetSessionState::Open
                                | TargetSessionState::Ready
                                | TargetSessionState::Degraded
                        )
                })
                .map(|session| session.session_id.clone())
        });
    if let Some(old_session_id) = replaced_session {
        // The replacement session and the old owner's fence are one atomic
        // generation transition. Reuse the computed epoch instead of advancing
        // the lineage twice for a single reconnect.
        fence_session(
            state,
            &old_session_id,
            fence_epoch,
            FenceTrigger::TransportChanged,
            request.wall_at,
            request.context.request_id,
            request.context.correlation_id,
        )?;
    }
    let expires_at = MonotonicMillis(
        request
            .monotonic_at
            .0
            .checked_add(ttl)
            .ok_or(rejected(ErrorCode::InvalidRequest))?,
    );
    let claim = TargetClaimScope {
        authority_scope: binding.authority_scope.clone(),
        claim_id: request.claim_id.clone(),
        claim_epoch,
        fence_epoch,
        device_id: None,
    };
    claim.validate()?;
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: binding.authority_scope.clone(),
        session_id: binding.session_id.clone(),
        revision: 1,
        allowed_actions: request
            .allowed_actions
            .iter()
            .map(|action| action.capability_name().to_owned())
            .collect(),
        evidence_hash: request.capability_evidence_hash,
    };
    let policy = TargetPolicySnapshot {
        authority_scope: binding.authority_scope.clone(),
        revision: 1,
        allowed_actions: request.allowed_actions,
        human_confirmation_required: true,
    };
    capabilities.validate()?;
    policy.validate()?;
    let session = TargetSession {
        authority_scope: binding.authority_scope.clone(),
        session_id: binding.session_id.clone(),
        session_generation,
        daemon_boot_id: binding.daemon_boot_id.clone(),
        daemon_instance_id: binding.daemon_instance_id.clone(),
        backend_instance_id: binding.backend_instance_id.clone(),
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        state: TargetSessionState::Open,
        claim: claim.clone(),
        actor_id: request.actor_id.clone(),
        capabilities,
        policy,
        local_lease: None,
        remote_lease: None,
    };
    session.validate()?;
    state.claims.insert(
        lineage.clone(),
        DesktopDurableClaim {
            claim,
            session_id: binding.session_id.clone(),
            actor_id: request.actor_id,
            state: ClaimState::Reserved,
            issued_at: request.monotonic_at,
            expires_at,
            heartbeat_interval_ms: state.config.heartbeat_interval_ms,
            safety_margin_ms: state.config.claim_safety_margin_ms,
            backend_exclusivity: request.backend_exclusivity,
            last_wall_at: request.wall_at,
        },
    );
    state.sessions.insert(binding.session_id.clone(), session);
    state
        .transport_high_water
        .insert(lineage.clone(), binding.transport_generation);
    state.claim_high_water.insert(lineage.clone(), claim_epoch);
    state.session_high_water.insert(lineage, session_generation);
    state
        .fence_high_water
        .insert(binding.authority_scope.target_lineage_id, fence_epoch);
    Ok(DesktopAuthorityOutcome::Connected {
        session_generation,
        claim_epoch,
        fence_epoch,
    })
}

fn activate(
    state: &mut DesktopAuthoritySnapshot,
    command: DesktopActivateCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, command.wall_at, command.monotonic_at)?;
    let durable = check_reserved_claim(
        state,
        &command.binding,
        &command.claim_id,
        command.claim_epoch,
        command.fence_epoch,
        command.monotonic_at,
    )?;
    if durable.state != ClaimState::Reserved {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    let session = state
        .sessions
        .get_mut(&command.binding.session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?;
    if session.state != TargetSessionState::Open {
        return Err(rejected(ErrorCode::StaleSession));
    }
    let session_generation = session.session_generation;
    session.state = TargetSessionState::Ready;
    let lineage = session.authority_scope.target_lineage_id.clone();
    let claim = state
        .claims
        .get_mut(&lineage)
        .ok_or(rejected(ErrorCode::StaleClaim))?;
    claim.state = ClaimState::Granted;
    claim.last_wall_at = command.wall_at;
    Ok(DesktopAuthorityOutcome::Activated {
        session_generation,
        claim_epoch: command.claim_epoch,
        fence_epoch: command.fence_epoch,
    })
}

fn lease(
    state: &mut DesktopAuthoritySnapshot,
    request: DesktopLeaseCommandRequest,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    // Direction-D authority is represented only by the canonical remote lease.
    // Local target leases are a local-desktop concern and must not become a
    // second lease authority for connected-computer sessions.
    if request.binding.authority_scope.control_direction != ControlDirection::LocalDesktop {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    let mut session = match &request.operation {
        DesktopLeaseOperation::Release { .. } => {
            // Release is cleanup and remains available after lease/claim expiry;
            // it still requires the exact current session and fence lineage.
            let session = check_session_binding(state, &request.binding)?;
            check_claim_identity(
                state,
                &request.binding,
                &request.claim_id,
                request.claim_epoch,
                request.fence_epoch,
            )?;
            if !matches!(
                session.state,
                TargetSessionState::Ready | TargetSessionState::Degraded
            ) || state
                .session_high_water
                .get(&session.authority_scope.target_lineage_id)
                != Some(&session.session_generation)
                || state
                    .fence_high_water
                    .get(&session.authority_scope.target_lineage_id)
                    != Some(&session.claim.fence_epoch)
            {
                return Err(rejected(ErrorCode::StaleSession));
            }
            session
        }
        _ => check_ready_session(
            state,
            &request.binding,
            request.wall_at,
            request.monotonic_at,
        )?,
    };
    match request.operation {
        DesktopLeaseOperation::Issue {
            lease_id,
            ttl_ms,
            allowed_actions,
        } => {
            if state.leases.contains_key(&lease_id)
                || ttl_ms == 0
                || ttl_ms > state.config.maximum_lease_ttl_ms
                || !allowed_actions.is_subset(&session.policy.allowed_actions)
                || allowed_actions.is_empty()
            {
                return Err(rejected(ErrorCode::InvalidRequest));
            }
            if session.local_lease.is_some() {
                // There is only one live target lease per local desktop session.
                // Renew it explicitly instead of silently replacing its identity.
                return Err(rejected(ErrorCode::InvalidLease));
            }
            let wall_expiry = request
                .wall_at
                .0
                .checked_add(ttl_ms)
                .ok_or(rejected(ErrorCode::InvalidRequest))?;
            let mono_expiry = request
                .monotonic_at
                .0
                .checked_add(ttl_ms)
                .ok_or(rejected(ErrorCode::InvalidRequest))?;
            let value = TargetLease {
                key: TargetLeaseKey {
                    authority_scope: session.authority_scope.clone(),
                    session_id: session.session_id.clone(),
                    lease_id: lease_id.clone(),
                    actor_id: session.actor_id.clone(),
                    fence_epoch: session.claim.fence_epoch,
                },
                granted_at: request.wall_at,
                expires_at: mgo_core::phase1::identity::TimestampMs(wall_expiry),
                allowed_actions,
            };
            state.leases.insert(
                lease_id.clone(),
                DesktopDurableLease {
                    lease: value.clone(),
                    state: LeaseState::Active,
                    issued_monotonic_at: request.monotonic_at,
                    expires_monotonic_at: MonotonicMillis(mono_expiry),
                },
            );
            session.local_lease = Some(value);
            state.sessions.insert(session.session_id.clone(), session);
            Ok(DesktopAuthorityOutcome::LeaseChanged {
                lease_id,
                state: LeaseState::Active,
            })
        }
        DesktopLeaseOperation::Renew { lease_id, ttl_ms } => {
            let durable = state
                .leases
                .get(&lease_id)
                .ok_or(rejected(ErrorCode::InvalidRequest))?
                .clone();
            if durable.state != LeaseState::Active
                || durable.lease.key.session_id != session.session_id
                || durable.lease.key.fence_epoch != session.claim.fence_epoch
                || ttl_ms == 0
                || ttl_ms > state.config.maximum_lease_ttl_ms
                || request.monotonic_at >= durable.expires_monotonic_at
            {
                return Err(rejected(ErrorCode::InvalidLease));
            }
            let wall_expiry = request
                .wall_at
                .0
                .checked_add(ttl_ms)
                .ok_or(rejected(ErrorCode::InvalidRequest))?;
            let mono_expiry = request
                .monotonic_at
                .0
                .checked_add(ttl_ms)
                .ok_or(rejected(ErrorCode::InvalidRequest))?;
            let mut renewed = durable.clone();
            renewed.lease.granted_at = request.wall_at;
            renewed.lease.expires_at = mgo_core::phase1::identity::TimestampMs(wall_expiry);
            renewed.issued_monotonic_at = request.monotonic_at;
            renewed.expires_monotonic_at = MonotonicMillis(mono_expiry);
            state.leases.insert(lease_id.clone(), renewed.clone());
            session.local_lease = Some(renewed.lease);
            state.sessions.insert(session.session_id.clone(), session);
            Ok(DesktopAuthorityOutcome::LeaseChanged {
                lease_id,
                state: LeaseState::Active,
            })
        }
        DesktopLeaseOperation::Release { lease_id } => {
            let durable = state
                .leases
                .get_mut(&lease_id)
                .ok_or(rejected(ErrorCode::InvalidRequest))?;
            if durable.lease.key.session_id != session.session_id
                || durable.lease.key.fence_epoch != session.claim.fence_epoch
                || !matches!(durable.state, LeaseState::Active | LeaseState::Expired)
            {
                return Err(rejected(ErrorCode::InvalidLease));
            }
            durable.state = LeaseState::Released;
            if session
                .local_lease
                .as_ref()
                .is_some_and(|lease| lease.key.lease_id == lease_id)
            {
                session.local_lease = None;
            }
            state.sessions.insert(session.session_id.clone(), session);
            Ok(DesktopAuthorityOutcome::LeaseChanged {
                lease_id,
                state: LeaseState::Released,
            })
        }
    }
}

fn reserve(
    state: &mut DesktopAuthoritySnapshot,
    request: DesktopReserveCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    let envelope = request.envelope;
    validate_desktop_scope(&envelope.authority_scope)?;
    let key = IdempotencyKeyScope::new(
        envelope.authority_scope.clone(),
        envelope.authority_scope.target_id.clone(),
        envelope.actor.actor_id.clone(),
        envelope.idempotency_key.clone(),
    )?;
    if let Some(existing) = state.idempotency.get(&key) {
        if existing.original_scope != envelope.original_scope
            || existing.canonical_hash != envelope.canonical_hash
            || existing.operation_id != envelope.operation_id
        {
            return Err(rejected(ErrorCode::IdempotencyConflict));
        }
        return Ok(match existing.state {
            IdempotencyRecordState::InProgress => DesktopAuthorityOutcome::DuplicateInProgress {
                record: existing.clone(),
            },
            IdempotencyRecordState::Terminal => DesktopAuthorityOutcome::DuplicateTerminal {
                record: existing.clone(),
            },
        });
    }
    let binding = DesktopBackendBinding {
        authority_scope: envelope.authority_scope.clone(),
        session_id: envelope.session_id.clone(),
        daemon_boot_id: envelope.daemon_boot_id.clone(),
        daemon_instance_id: envelope.daemon_instance_id.clone(),
        backend_instance_id: envelope.backend_instance_id.clone(),
        transport_generation: *state
            .transport_high_water
            .get(&envelope.authority_scope.target_lineage_id)
            .ok_or(rejected(ErrorCode::StaleSession))?,
        destination_epoch: 0,
    };
    let session = check_ready_session(state, &binding, request.wall_at, request.monotonic_at)?;
    envelope.validate_against_session(&session, request.wall_at)?;
    let record = IdempotencyRecord {
        device_id: None,
        actor_id: envelope.actor.actor_id,
        original_scope: envelope.original_scope,
        idempotency_key: envelope.idempotency_key,
        canonical_hash: envelope.canonical_hash,
        operation_id: envelope.operation_id,
        state: IdempotencyRecordState::InProgress,
        accepted_at: request.wall_at,
        dispatch_intent: DispatchIntent::NotRecorded,
        backend_receipt: None,
        terminal_result: None,
        target_terminal_result: None,
    };
    record.validate()?;
    state.idempotency.insert(key, record.clone());
    Ok(DesktopAuthorityOutcome::Reserved { record })
}

fn record_dispatch_intent(
    state: &mut DesktopAuthoritySnapshot,
    request: DesktopRecordDispatchIntentCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    let record = state
        .idempotency
        .get_mut(&request.key_scope)
        .ok_or(rejected(ErrorCode::InvalidRequest))?;
    if record.operation_id != request.operation_id
        || record.state != IdempotencyRecordState::InProgress
        || record.dispatch_intent == DispatchIntent::Unknown
    {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    if record.dispatch_intent == DispatchIntent::Recorded {
        return Ok(DesktopAuthorityOutcome::DispatchIntentAlreadyRecorded {
            record: record.clone(),
        });
    }
    record.dispatch_intent = DispatchIntent::Recorded;
    record.validate()?;
    Ok(DesktopAuthorityOutcome::DispatchIntentRecorded {
        record: record.clone(),
    })
}

fn commit(
    state: &mut DesktopAuthoritySnapshot,
    request: DesktopCommitCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    // The frozen `DispatchReceipt` exposes `validate_against_result`, which
    // cross-checks the receipt against a core `OperationResult`. The daemon
    // works with `TargetOperationResult`, so the daemon-local cross-check
    // below performs the same acceptance/timestamp invariants.
    request.result.validate()?;
    validate_desktop_scope(&request.result.authority_scope)?;
    validate_receipt_against_target_result(&request.receipt, &request.result)?;
    let record = state
        .idempotency
        .get_mut(&request.key_scope)
        .ok_or(rejected(ErrorCode::InvalidRequest))?;
    if record.operation_id != request.operation_id
        || record.dispatch_intent != DispatchIntent::Recorded
        || record.state != IdempotencyRecordState::InProgress
        || request.result.operation_id != record.operation_id
        || request.result.actor_id != record.actor_id
        || request.result.authority_scope != record.original_scope.authority
        || request.result.session_id != record.original_scope.session_id
        || request.result.claim_id != record.original_scope.claim_id
        || request.result.claim_epoch != record.original_scope.claim_epoch
        || request.result.fence_epoch != record.original_scope.fence_epoch
        || request.result.accepted_at != record.accepted_at
        || request.receipt.observed_at < record.accepted_at
    {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    record.backend_receipt = Some(request.receipt);
    record.target_terminal_result = Some(request.result);
    record.state = IdempotencyRecordState::Terminal;
    record.validate()?;
    Ok(DesktopAuthorityOutcome::Committed {
        record: record.clone(),
    })
}

fn invalidate_leases_for_session(
    state: &mut DesktopAuthoritySnapshot,
    session_id: &mgo_core::phase1::identity::SessionId,
    fence_epoch: FenceEpoch,
    next_state: LeaseState,
) {
    for durable in state.leases.values_mut() {
        if durable.lease.key.session_id == *session_id
            && durable.lease.key.fence_epoch == fence_epoch
            && durable.state == LeaseState::Active
        {
            durable.state = next_state;
        }
    }
}

fn fence_session(
    state: &mut DesktopAuthoritySnapshot,
    session_id: &mgo_core::phase1::identity::SessionId,
    next_fence: FenceEpoch,
    trigger: mgo_core::phase1::audit::FenceTrigger,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    request_id: mgo_core::phase1::identity::RequestId,
    correlation_id: mgo_core::phase1::identity::CorrelationId,
) -> Result<FenceEpoch, DesktopStoreError> {
    let session = state
        .sessions
        .get(session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?
        .clone();
    let previous = session.claim.fence_epoch;
    if next_fence <= previous
        || state
            .fence_high_water
            .get(&session.authority_scope.target_lineage_id)
            != Some(&previous)
    {
        return Err(rejected(ErrorCode::StaleFence));
    }
    let lineage = session.authority_scope.target_lineage_id.clone();
    let claim_id = session.claim.claim_id.clone();
    invalidate_leases_for_session(state, session_id, previous, LeaseState::Fenced);
    if let Some(claim) = state.claims.get_mut(&lineage)
        && claim.claim.claim_id == claim_id
    {
        claim.state = ClaimState::Revoked;
        claim.claim.fence_epoch = next_fence;
    }
    let session = state
        .sessions
        .get_mut(session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?;
    session.claim.fence_epoch = next_fence;
    session.state = TargetSessionState::Fenced;
    session.local_lease = None;
    session.remote_lease = None;
    state.fence_high_water.insert(lineage.clone(), next_fence);
    state.fence_evidence.insert(
        lineage.clone(),
        DesktopFenceEvidence {
            target_lineage_id: lineage,
            session_id: session_id.clone(),
            previous_fence_epoch: previous,
            fence_epoch: next_fence,
            trigger,
            recorded_at: wall_at,
            request_id,
            correlation_id,
        },
    );
    Ok(next_fence)
}

fn fence(
    state: &mut DesktopAuthoritySnapshot,
    binding: DesktopBackendBinding,
    expected: FenceEpoch,
    next: FenceEpoch,
    trigger: mgo_core::phase1::audit::FenceTrigger,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    context: super::model::DesktopRequestContext,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    check_binding(state, &binding)?;
    // The session identity is validated before the fence epoch, in the order
    // the frozen WP1 contract uses: `mgo_core::phase1::session::validate_lease`
    // reports `LeaseValidationError::StaleSession` before `StaleFence`, and
    // `mgo_core::phase1::human::validate_human_action` reports
    // `HumanActionValidationError::StaleSession` before `StaleFence`.
    // `fence_session` below uses the same order.
    //
    // Observable behaviour change: a caller that is stale in both the session
    // identity and the fence epoch now sees `StaleSession` instead of
    // `StaleFence`. The fail-closed property is unchanged - every stale input
    // is still rejected and nothing that was previously rejected is admitted;
    // only the reported code differs.
    let session = state
        .sessions
        .get(&binding.session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?;
    if session.authority_scope != binding.authority_scope
        || session.daemon_boot_id != binding.daemon_boot_id
        || session.daemon_instance_id != binding.daemon_instance_id
        || session.backend_instance_id != binding.backend_instance_id
    {
        return Err(rejected(ErrorCode::StaleSession));
    }
    let current = *state
        .fence_high_water
        .get(&binding.authority_scope.target_lineage_id)
        .ok_or(rejected(ErrorCode::StaleFence))?;
    if expected != current || next != FenceEpoch::new(advance(current.get())?) {
        return Err(rejected(ErrorCode::StaleFence));
    }
    let fence_epoch = fence_session(
        state,
        &binding.session_id,
        next,
        trigger,
        wall_at,
        context.request_id,
        context.correlation_id,
    )?;
    Ok(DesktopAuthorityOutcome::Fenced {
        previous_fence_epoch: current,
        fence_epoch,
    })
}

fn heartbeat(
    state: &mut DesktopAuthoritySnapshot,
    command: DesktopHeartbeatCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, command.wall_at, command.monotonic_at)?;
    // Resolve the fence epoch only after the binding is validated. The frozen
    // WP1 contract reports a stale session before a stale fence:
    // `mgo_core::phase1::session::validate_lease` reports
    // `LeaseValidationError::StaleSession` before `StaleFence`, and
    // `mgo_core::phase1::human::validate_human_action` reports
    // `HumanActionValidationError::StaleSession` before `StaleFence`.
    // `check_claim` re-checks the binding through `check_claim_identity`; the
    // repeated check is idempotent and harmless.
    //
    // Observable behaviour changes: a caller with a stale transport generation
    // and a lineage that has no fence entry now sees `StaleSession` instead of
    // `StaleFence`. A malformed binding that also has no fence entry now
    // reports `InvalidRequest` instead of `StaleFence`, because request
    // validation runs before session validation and session before fence. That
    // is the correct order and it admits nothing that was previously rejected.
    // The fail-closed property is unchanged - every stale input is still
    // rejected and only the reported code changes.
    check_binding(state, &command.binding)?;
    let durable = check_claim(
        state,
        &command.binding,
        &command.claim_id,
        command.claim_epoch,
        state
            .fence_high_water
            .get(&command.binding.authority_scope.target_lineage_id)
            .copied()
            .ok_or(rejected(ErrorCode::StaleFence))?,
        command.monotonic_at,
    )?;
    let expires_at = MonotonicMillis(
        command
            .monotonic_at
            .0
            .checked_add(state.config.claim_ttl_ms)
            .ok_or(rejected(ErrorCode::InvalidRequest))?,
    );
    if expires_at <= durable.expires_at {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    let lineage = command.binding.authority_scope.target_lineage_id.clone();
    let claim = state
        .claims
        .get_mut(&lineage)
        .ok_or(rejected(ErrorCode::StaleClaim))?;
    // A heartbeat slides the whole claim window: the renewal instant becomes
    // the new `issued_at`, so the claim's lifetime (`expires_at - issued_at`)
    // stays exactly `config.claim_ttl_ms`. Moving only `expires_at` grows the
    // lifetime by the elapsed interval, and `DesktopAuthoritySnapshot::validate`
    // rightly refuses a lifetime above the configured ceiling. That snapshot
    // boundary is a security invariant and is deliberately left untouched;
    // the arithmetic here is what has to be correct.
    claim.issued_at = command.monotonic_at;
    claim.expires_at = expires_at;
    claim.last_wall_at = command.wall_at;
    Ok(DesktopAuthorityOutcome::Heartbeat { expires_at })
}

fn human_takeover(
    state: &mut DesktopAuthoritySnapshot,
    request: super::model::DesktopHumanTakeoverCommand,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    validate_clock_state(state, request.wall_at, request.monotonic_at)?;
    request.actor.validate()?;
    if request.actor.actor_class != ActorClass::HumanBrokerVerified {
        return Err(rejected(ErrorCode::HumanActionNotAuthorized));
    }
    // Human takeover is an emergency authority transition. It must remain
    // available when the prior owner's lease/claim is expired or uncertain.
    check_session_binding(state, &request.binding)?;
    let next = FenceEpoch::new(advance(
        state
            .fence_high_water
            .get(&request.binding.authority_scope.target_lineage_id)
            .map_or(0, |epoch| epoch.get()),
    )?);
    let fence_epoch = fence_session(
        state,
        &request.binding.session_id,
        next,
        mgo_core::phase1::audit::FenceTrigger::HumanTakeover,
        request.wall_at,
        request.context.request_id,
        request.context.correlation_id,
    )?;
    Ok(DesktopAuthorityOutcome::HumanTakeover { fence_epoch })
}

fn release(
    state: &mut DesktopAuthoritySnapshot,
    binding: DesktopBackendBinding,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    context: super::model::DesktopRequestContext,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    check_binding(state, &binding)?;
    let session = state
        .sessions
        .get(&binding.session_id)
        .ok_or(rejected(ErrorCode::StaleSession))?;
    if session.authority_scope != binding.authority_scope
        || session.daemon_boot_id != binding.daemon_boot_id
        || session.daemon_instance_id != binding.daemon_instance_id
        || session.backend_instance_id != binding.backend_instance_id
    {
        return Err(rejected(ErrorCode::StaleSession));
    }
    let current = session.claim.fence_epoch;
    let next = FenceEpoch::new(advance(current.get())?);
    let fence_epoch = fence_session(
        state,
        &binding.session_id,
        next,
        mgo_core::phase1::audit::FenceTrigger::Shutdown,
        wall_at,
        context.request_id,
        context.correlation_id,
    )?;
    Ok(DesktopAuthorityOutcome::Released { fence_epoch })
}

fn recover(
    state: &mut DesktopAuthoritySnapshot,
    wall_at: mgo_core::phase1::identity::TimestampMs,
    monotonic_at: MonotonicMillis,
    context: super::model::DesktopRequestContext,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    let mut report = DesktopRecoveryReport::default();
    let mut to_fence = BTreeSet::new();
    for claim in state.claims.values_mut() {
        match claim.state {
            ClaimState::Granted | ClaimState::Reserved | ClaimState::Uncertain => {
                // Recovery starts a new authority runtime. No prior live owner
                // is carried forward, even if its old wall/monotonic clock has
                // not yet reached the persisted expiry value.
                claim.state = ClaimState::Uncertain;
                to_fence.insert(claim.session_id.clone());
            }
            ClaimState::Expired => {
                to_fence.insert(claim.session_id.clone());
            }
            ClaimState::Revoked => {}
        }
    }
    for durable in state.leases.values_mut() {
        if durable.state == LeaseState::Active {
            durable.state = if monotonic_at >= durable.expires_monotonic_at {
                LeaseState::Expired
            } else {
                LeaseState::Fenced
            };
            to_fence.insert(durable.lease.key.session_id.clone());
        }
    }
    for session in state.sessions.values() {
        if matches!(
            session.state,
            TargetSessionState::Open | TargetSessionState::Ready | TargetSessionState::Degraded
        ) {
            to_fence.insert(session.session_id.clone());
        }
    }
    for session_id in to_fence {
        let current = state
            .sessions
            .get(&session_id)
            .ok_or(rejected(ErrorCode::StaleSession))?
            .claim
            .fence_epoch;
        let next = FenceEpoch::new(advance(current.get())?);
        fence_session(
            state,
            &session_id,
            next,
            mgo_core::phase1::audit::FenceTrigger::SessionRecovery,
            wall_at,
            context.request_id.clone(),
            context.correlation_id.clone(),
        )?;
        report.fenced_sessions.push(session_id);
    }
    let cutoff = wall_at
        .0
        .saturating_sub(state.config.retention.maximum_retention_ms);
    let mut retained = Vec::new();
    for (key, record) in std::mem::take(&mut state.idempotency) {
        if record.state == IdempotencyRecordState::InProgress {
            let mut terminal = record.clone();
            terminal.state = IdempotencyRecordState::Terminal;
            terminal.target_terminal_result = Some(unknown_result_for_record(&record, wall_at));
            // Recovery is atomic. If the frozen result contract rejects the
            // synthesized terminal state, fail the whole transition instead of
            // silently leaving an unreported in-progress operation behind.
            terminal.validate()?;
            if record.dispatch_intent == DispatchIntent::NotRecorded {
                report
                    .not_dispatched_operations
                    .push(record.operation_id.clone());
            }
            retained.push((key, terminal));
        } else if record.accepted_at.0 > cutoff
            || record
                .target_terminal_result
                .as_ref()
                .is_some_and(|result| {
                    result.state == mgo_core::phase1::result::OperationState::OutcomeUnknown
                })
        {
            // Unresolved outcomes are fail-closed evidence, not expendable
            // retention entries. Keep them until an explicit reconciliation
            // implementation is approved; repeated recovery must continue to
            // report the uncertainty rather than silently clearing it.
            retained.push((key, record));
        }
    }
    state.idempotency = retained.into_iter().collect();
    report.unknown_operations = state
        .idempotency
        .values()
        .filter(|record| {
            record
                .target_terminal_result
                .as_ref()
                .is_some_and(|result| {
                    result.state == mgo_core::phase1::result::OperationState::OutcomeUnknown
                })
        })
        .map(|record| record.operation_id.clone())
        .collect();
    // Recovery fences the prepared/active session before asking the canonical
    // owner to prove the original remote lease. A confirmed receipt is already
    // resolved; a prepared receipt remains retryable until that proof succeeds.
    report.unresolved_activation_receipts = state
        .activation_receipts
        .iter()
        .filter(|(_, receipt)| {
            receipt.state == super::model::DesktopActivationState::Prepared
                && state
                    .sessions
                    .get(&receipt.session.session_id)
                    .is_some_and(|session| {
                        matches!(
                            session.state,
                            TargetSessionState::Fenced | TargetSessionState::Closed
                        )
                    })
        })
        .map(|(lease_id, _)| lease_id.clone())
        .collect();
    Ok(DesktopAuthorityOutcome::Recovered { report })
}

fn record_peer_activation(
    state: &mut DesktopAuthoritySnapshot,
    receipt: super::model::DesktopActivationReceipt,
) -> Result<DesktopAuthorityOutcome, DesktopStoreError> {
    receipt.validate(&state.config)?;
    let lease_id = receipt.lease.lease_id.clone();
    if let Some(existing) = state.activation_receipts.get(&lease_id) {
        if existing == &receipt {
            return Ok(DesktopAuthorityOutcome::PeerActivationAlreadyRecorded {
                lease: receipt.lease,
                state: receipt.state,
            });
        }
        if existing.state == super::model::DesktopActivationState::Confirmed
            && receipt.state == super::model::DesktopActivationState::Prepared
        {
            let mut confirmed = receipt.clone();
            confirmed.state = super::model::DesktopActivationState::Confirmed;
            confirmed.session.state = TargetSessionState::Ready;
            if existing == &confirmed {
                return Ok(DesktopAuthorityOutcome::PeerActivationAlreadyRecorded {
                    lease: existing.lease.clone(),
                    state: existing.state,
                });
            }
        }
        let mut prepared = existing.clone();
        prepared.state = super::model::DesktopActivationState::Confirmed;
        prepared.session.state = TargetSessionState::Ready;
        if existing.state == super::model::DesktopActivationState::Prepared && prepared == receipt {
            // Recovery may already have fenced the retained session. Confirming
            // canonical proof must not revive that fenced authority.
            if let Some(session) = state.sessions.get_mut(&receipt.session.session_id)
                && matches!(
                    session.state,
                    TargetSessionState::Open
                        | TargetSessionState::Ready
                        | TargetSessionState::Degraded
                )
            {
                *session = receipt.session.clone();
            }
            state.activation_receipts.insert(lease_id, receipt.clone());
            return Ok(DesktopAuthorityOutcome::PeerActivationConfirmed {
                lease: receipt.lease,
            });
        }
        return Err(rejected(ErrorCode::IdempotencyConflict));
    }
    if receipt.observed_at < state.last_wall_at || receipt.monotonic_at < state.last_monotonic_at {
        return Err(rejected(ErrorCode::StaleSession));
    }
    if state.last_monotonic_at >= receipt.expires_monotonic_at
        || state.last_wall_at >= receipt.lease.expires_at
    {
        return Err(rejected(ErrorCode::LeaseExpired));
    }
    if receipt.state != super::model::DesktopActivationState::Prepared
        || receipt.session.state != TargetSessionState::Open
    {
        return Err(rejected(ErrorCode::InvalidRequest));
    }
    let lineage = receipt.session.authority_scope.target_lineage_id.clone();
    // A newly prepared remote session is a new generation of every authority
    // epoch. Equality is valid only for prepared -> confirmed evidence for the
    // already-retained receipt handled above.
    //
    // The staleness dimensions are checked in the order the frozen WP1 contract
    // uses: the session identity first, then the fence epoch, then the claim
    // epoch. `mgo_core::phase1::session::validate_lease` reports
    // `LeaseValidationError::StaleSession` before `StaleFence`, and
    // `mgo_core::phase1::human::validate_human_action` reports
    // `HumanActionValidationError::StaleSession` before `StaleFence`.
    //
    // Observable behaviour change: a request that is stale in more than one
    // dimension is now rejected with `StaleSession` instead of `StaleFence`.
    // The fail-closed property is unchanged - every stale input is still
    // rejected and nothing that was previously rejected is admitted; only the
    // reported error code differs.
    if state
        .session_high_water
        .get(&lineage)
        .is_some_and(|generation| *generation >= receipt.session.session_generation)
        || state
            .transport_high_water
            .get(&lineage)
            .is_some_and(|generation| *generation >= receipt.binding.transport_generation)
    {
        return Err(rejected(ErrorCode::StaleSession));
    }
    if state
        .fence_high_water
        .get(&lineage)
        .is_some_and(|epoch| *epoch >= receipt.lease.fence_epoch)
    {
        return Err(rejected(ErrorCode::StaleFence));
    }
    if state
        .claim_high_water
        .get(&lineage)
        .is_some_and(|epoch| *epoch >= receipt.session.claim.claim_epoch)
    {
        return Err(rejected(ErrorCode::StaleClaim));
    }
    if state
        .sessions
        .get(&receipt.session.session_id)
        .is_some_and(|session| session != &receipt.session)
    {
        return Err(rejected(ErrorCode::IdempotencyConflict));
    }
    if state.sessions.values().any(|session| {
        session.authority_scope.target_lineage_id == lineage
            && session.session_id != receipt.session.session_id
            && matches!(
                session.state,
                TargetSessionState::Open | TargetSessionState::Ready | TargetSessionState::Degraded
            )
    }) || state.claims.get(&lineage).is_some_and(|claim| {
        matches!(
            claim.state,
            ClaimState::Granted | ClaimState::Reserved | ClaimState::Uncertain
        )
    }) {
        return Err(rejected(ErrorCode::DeviceClaimed));
    }
    // A direction-D activation supersedes any retained local claim for this
    // lineage. Live claims were rejected above; removing expired/revoked claim
    // state prevents an obsolete local claim from masquerading as the current
    // generation.
    state.claims.remove(&lineage);
    let claim_epoch = receipt.session.claim.claim_epoch;
    let session_generation = receipt.session.session_generation;
    let session_id = receipt.session.session_id.clone();
    let fence_epoch = receipt.lease.fence_epoch;
    let transport_generation = receipt.binding.transport_generation;
    state.sessions.insert(session_id, receipt.session.clone());
    state.activation_receipts.insert(lease_id, receipt.clone());
    state.claim_high_water.insert(lineage.clone(), claim_epoch);
    state
        .session_high_water
        .insert(lineage.clone(), session_generation);
    state.fence_high_water.insert(lineage.clone(), fence_epoch);
    state
        .transport_high_water
        .insert(lineage, transport_generation);
    Ok(DesktopAuthorityOutcome::PeerActivationPrepared {
        lease: receipt.lease,
    })
}
