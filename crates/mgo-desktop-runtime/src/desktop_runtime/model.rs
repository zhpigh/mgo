//! Additive target-general desktop authority model.
//!
//! Frozen WP1 deliberately represents a desktop target with `device_id: None`.
//! This module reuses the frozen target/session/claim/result/idempotency/audit
//! contracts instead of routing desktop work through the phone-only WP3 runtime.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use mgo_core::{
    peer_ports::{
        AuthorizeRemoteReply, AuthorizeRemoteRequest, IssueRemoteLeaseRequest, PeerAuditHook,
        PeerAuthorityHook, PeerBridgeError, PeerBridgeOperation, PeerBridgePort, PeerBridgeRequest,
        PeerPolicyHook, ReconcileRemoteRequest, RemotePrincipalMapping, RemotePrincipalRequest,
        validate_peer_request,
    },
    phase1::{
        action::{DispatchAcceptance, DispatchReceipt},
        audit::{AuditRecord, FenceTrigger},
        capability::{EvidenceReference, Sha256},
        claim::ClaimState,
        delivery::{DeliveryDisposition, EffectConfirmation},
        domain::{AuthorityScope, ControlDirection, TargetKind},
        error::{ContractError, ErrorCode},
        human::{ActorClass, ActorIdentity},
        idempotency::{
            DEFAULT_MINIMUM_RETENTION_MS, IdempotencyKeyScope, IdempotencyRecord,
            IdempotencyRetention,
        },
        identity::{
            ActorId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId,
            DaemonInstanceId, FenceEpoch, LeaseId, MonotonicMillis, OperationId, RequestId,
            SessionGeneration, SessionId, TargetLineageId, TimestampMs, TransportGeneration,
        },
        result::{OperationOutcome, OperationState, WasDispatched},
        session::LeaseState,
        target::{
            RemoteLease, TargetAction, TargetActionEnvelope, TargetClaimScope, TargetLease,
            TargetOperationResult, TargetSession, TargetSessionState,
        },
        version::SchemaVersion,
    },
};
use serde::{Deserialize, Serialize};

pub const DESKTOP_AUTHORITY_SNAPSHOT_VERSION: u32 = 1;
pub const MAX_CLAIM_TTL_MS: u64 = 60_000;
pub const MAX_TARGET_LEASE_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopAuthorityStatus {
    Available,
    OwnershipUncertain,
    BackendUncertain,
    HandoffPending,
    ControlDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAuthorityConfig {
    pub claim_ttl_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub claim_safety_margin_ms: u64,
    pub maximum_lease_ttl_ms: u64,
    pub retention: IdempotencyRetention,
}
impl DesktopAuthorityConfig {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.claim_ttl_ms == 0
            || self.claim_ttl_ms > MAX_CLAIM_TTL_MS
            || self.heartbeat_interval_ms == 0
            || self.claim_safety_margin_ms == 0
            || self
                .heartbeat_interval_ms
                .checked_add(self.claim_safety_margin_ms)
                .is_none_or(|n| n >= self.claim_ttl_ms)
            || self.maximum_lease_ttl_ms == 0
            || self.maximum_lease_ttl_ms > MAX_TARGET_LEASE_TTL_MS
            || self.retention.policy_version == 0
            || self.retention.minimum_retention_ms < DEFAULT_MINIMUM_RETENTION_MS
            || self.retention.maximum_retention_ms < self.retention.minimum_retention_ms
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
    pub const DEFAULT: Self = Self {
        claim_ttl_ms: 30_000,
        heartbeat_interval_ms: 5_000,
        claim_safety_margin_ms: 2_000,
        maximum_lease_ttl_ms: 60_000,
        retention: IdempotencyRetention::DEFAULT,
    };
}
impl Default for DesktopAuthorityConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRequestContext {
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopBackendBinding {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub transport_generation: TransportGeneration,
    /// Reserved for source-ledger activation; canonical remote leases use zero.
    pub destination_epoch: u64,
}
impl DesktopBackendBinding {
    pub fn validate(&self) -> Result<(), ContractError> {
        validate_desktop_scope(&self.authority_scope)?;
        if self.transport_generation.get() == 0 {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopConnectRequest {
    pub binding: DesktopBackendBinding,
    pub claim_id: ClaimId,
    pub actor_id: ActorId,
    pub allowed_actions: BTreeSet<TargetAction>,
    pub capability_evidence_hash: Sha256,
    pub backend_exclusivity: EvidenceReference,
    pub requested_claim_ttl_ms: u64,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopActivateCommand {
    pub binding: DesktopBackendBinding,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopLeaseOperation {
    Issue {
        lease_id: LeaseId,
        ttl_ms: u64,
        allowed_actions: BTreeSet<TargetAction>,
    },
    Renew {
        lease_id: LeaseId,
        ttl_ms: u64,
    },
    Release {
        lease_id: LeaseId,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopLeaseCommandRequest {
    pub binding: DesktopBackendBinding,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub operation: DesktopLeaseOperation,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReserveCommand {
    pub envelope: TargetActionEnvelope,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRecordDispatchIntentCommand {
    pub key_scope: IdempotencyKeyScope,
    pub operation_id: OperationId,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCommitCommand {
    pub key_scope: IdempotencyKeyScope,
    pub operation_id: OperationId,
    pub receipt: DispatchReceipt,
    pub result: TargetOperationResult,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRecoverCommand {
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopFenceCommand {
    pub binding: DesktopBackendBinding,
    pub expected_fence_epoch: FenceEpoch,
    pub next_fence_epoch: FenceEpoch,
    pub trigger: FenceTrigger,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopHeartbeatCommand {
    pub binding: DesktopBackendBinding,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopHumanTakeoverCommand {
    pub binding: DesktopBackendBinding,
    pub actor: ActorIdentity,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopReleaseCommand {
    pub binding: DesktopBackendBinding,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}

/// Direction D is delegated through the canonical owner's frozen remote lease,
/// not through the phone-only transfer state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopActivationState {
    /// Durable expected lease/session evidence recorded before canonical I/O.
    Prepared,
    /// The canonical owner returned or proved the exact prepared lease.
    Confirmed,
}

/// Durable recovery proof for a direction-D remote lease. A prepared receipt is
/// not usable authority; only a confirmed receipt can make its session ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopActivationReceipt {
    pub binding: DesktopBackendBinding,
    pub session: TargetSession,
    pub lease: RemoteLease,
    pub state: DesktopActivationState,
    pub backend_exclusivity: EvidenceReference,
    pub observed_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
    pub expires_monotonic_at: MonotonicMillis,
    pub context: DesktopRequestContext,
}
impl DesktopActivationReceipt {
    pub fn validate(&self, config: &DesktopAuthorityConfig) -> Result<(), ContractError> {
        config.validate()?;
        self.binding.validate()?;
        self.session.validate()?;
        self.lease.validate()?;
        self.backend_exclusivity.validate()?;
        let expected_session_state = match self.state {
            DesktopActivationState::Prepared => TargetSessionState::Open,
            DesktopActivationState::Confirmed => TargetSessionState::Ready,
        };
        let ttl = self
            .lease
            .expires_at
            .0
            .checked_sub(self.lease.issued_at.0)
            .ok_or(ContractError::InvalidRequest)?;
        let monotonic_ttl = self
            .expires_monotonic_at
            .0
            .checked_sub(self.monotonic_at.0)
            .ok_or(ContractError::InvalidRequest)?;
        if self.binding.authority_scope.control_direction != ControlDirection::ConnectedComputer
            || self.binding.destination_epoch != 0
            || self.session.authority_scope != self.binding.authority_scope
            || self.session.session_id != self.binding.session_id
            || self.session.daemon_boot_id != self.binding.daemon_boot_id
            || self.session.daemon_instance_id != self.binding.daemon_instance_id
            || self.session.backend_instance_id != self.binding.backend_instance_id
            || self.session.state != expected_session_state
            || self.session.remote_lease.as_ref() != Some(&self.lease)
            || self.lease.authority_scope != self.session.authority_scope
            || self.lease.target_session_id != self.session.session_id
            || self.lease.target_session_generation != self.session.session_generation
            || self.lease.claim_id != self.session.claim.claim_id
            || self.lease.claim_epoch != self.session.claim.claim_epoch
            || self.lease.fence_epoch != self.session.claim.fence_epoch
            || self.lease.capabilities != self.session.capabilities
            || self.lease.policy != self.session.policy
            || self.lease.issued_at != self.observed_at
            || ttl == 0
            || ttl > config.maximum_lease_ttl_ms
            || monotonic_ttl != ttl
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Records an activation receipt at the current transition time while retaining
/// the original lease issuance/expiry timestamps inside the receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRecordPeerActivationCommand {
    pub receipt: DesktopActivationReceipt,
    pub wall_at: TimestampMs,
    pub monotonic_at: MonotonicMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopAuthorityCommand {
    Connect(DesktopConnectRequest),
    Activate(DesktopActivateCommand),
    Lease(DesktopLeaseCommandRequest),
    Reserve(DesktopReserveCommand),
    RecordDispatchIntent(DesktopRecordDispatchIntentCommand),
    Commit(DesktopCommitCommand),
    Recover(DesktopRecoverCommand),
    Fence(DesktopFenceCommand),
    Heartbeat(DesktopHeartbeatCommand),
    HumanTakeover(DesktopHumanTakeoverCommand),
    Release(DesktopReleaseCommand),
    /// The peer-activation command embeds a full activation receipt, which is
    /// far larger than every other variant. It is boxed so the enum does not
    /// pay for the largest variant on every command.
    RecordPeerActivation(Box<DesktopRecordPeerActivationCommand>),
}
impl DesktopAuthorityCommand {
    // The accessors below are plain functions rather than `const fn`: the
    // boxed peer-activation variant can only be dereferenced at runtime.
    pub fn context(&self) -> &DesktopRequestContext {
        match self {
            Self::Connect(r) => &r.context,
            Self::Activate(r) => &r.context,
            Self::Lease(r) => &r.context,
            Self::Reserve(r) => &r.context,
            Self::RecordDispatchIntent(r) => &r.context,
            Self::Commit(r) => &r.context,
            Self::Recover(r) => &r.context,
            Self::Fence(r) => &r.context,
            Self::Heartbeat(r) => &r.context,
            Self::HumanTakeover(r) => &r.context,
            Self::Release(r) => &r.context,
            Self::RecordPeerActivation(r) => &r.receipt.context,
        }
    }
    pub fn wall_at(&self) -> TimestampMs {
        match self {
            Self::Connect(r) => r.wall_at,
            Self::Activate(r) => r.wall_at,
            Self::Lease(r) => r.wall_at,
            Self::Reserve(r) => r.wall_at,
            Self::RecordDispatchIntent(r) => r.wall_at,
            Self::Commit(r) => r.wall_at,
            Self::Recover(r) => r.wall_at,
            Self::Fence(r) => r.wall_at,
            Self::Heartbeat(r) => r.wall_at,
            Self::HumanTakeover(r) => r.wall_at,
            Self::Release(r) => r.wall_at,
            Self::RecordPeerActivation(r) => r.wall_at,
        }
    }
    pub fn monotonic_at(&self) -> MonotonicMillis {
        match self {
            Self::Connect(r) => r.monotonic_at,
            Self::Activate(r) => r.monotonic_at,
            Self::Lease(r) => r.monotonic_at,
            Self::Reserve(r) => r.monotonic_at,
            Self::RecordDispatchIntent(r) => r.monotonic_at,
            Self::Commit(r) => r.monotonic_at,
            Self::Recover(r) => r.monotonic_at,
            Self::Fence(r) => r.monotonic_at,
            Self::Heartbeat(r) => r.monotonic_at,
            Self::HumanTakeover(r) => r.monotonic_at,
            Self::Release(r) => r.monotonic_at,
            Self::RecordPeerActivation(r) => r.monotonic_at,
        }
    }
    /// The target lineage this command addresses, when it addresses one.
    ///
    /// Recovery and the two idempotency-ledger commands are not bound to a
    /// single lineage: recovery fences every lineage it finds, and the ledger
    /// commands are keyed by their own scope.
    pub fn target_lineage(&self) -> Option<&TargetLineageId> {
        match self {
            Self::Connect(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::Activate(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::Lease(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::Reserve(r) => Some(&r.envelope.authority_scope.target_lineage_id),
            Self::Fence(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::Heartbeat(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::HumanTakeover(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::Release(r) => Some(&r.binding.authority_scope.target_lineage_id),
            Self::RecordPeerActivation(r) => {
                Some(&r.receipt.binding.authority_scope.target_lineage_id)
            }
            Self::RecordDispatchIntent(_) | Self::Commit(_) | Self::Recover(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopDurableClaim {
    pub claim: TargetClaimScope,
    pub session_id: SessionId,
    pub actor_id: ActorId,
    pub state: ClaimState,
    pub issued_at: MonotonicMillis,
    pub expires_at: MonotonicMillis,
    pub heartbeat_interval_ms: u64,
    pub safety_margin_ms: u64,
    pub backend_exclusivity: EvidenceReference,
    pub last_wall_at: TimestampMs,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopDurableLease {
    pub lease: TargetLease,
    pub state: LeaseState,
    pub issued_monotonic_at: MonotonicMillis,
    pub expires_monotonic_at: MonotonicMillis,
}
/// Target-general fence evidence; frozen `FenceJournalRecord` is phone-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopFenceEvidence {
    pub target_lineage_id: TargetLineageId,
    pub session_id: SessionId,
    pub previous_fence_epoch: FenceEpoch,
    pub fence_epoch: FenceEpoch,
    pub trigger: FenceTrigger,
    pub recorded_at: TimestampMs,
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRecoveryReport {
    pub fenced_sessions: Vec<SessionId>,
    pub unknown_operations: Vec<OperationId>,
    pub not_dispatched_operations: Vec<OperationId>,
    /// Prepared receipts fenced by recovery that still require canonical-owner proof.
    pub unresolved_activation_receipts: Vec<LeaseId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAuthoritySnapshot {
    pub version: u32,
    pub revision: u64,
    pub config: DesktopAuthorityConfig,
    pub claims: BTreeMap<TargetLineageId, DesktopDurableClaim>,
    pub sessions: BTreeMap<SessionId, TargetSession>,
    pub leases: BTreeMap<LeaseId, DesktopDurableLease>,
    pub idempotency: BTreeMap<IdempotencyKeyScope, IdempotencyRecord>,
    pub activation_receipts: BTreeMap<LeaseId, DesktopActivationReceipt>,
    pub fence_evidence: BTreeMap<TargetLineageId, DesktopFenceEvidence>,
    pub claim_high_water: BTreeMap<TargetLineageId, ClaimEpoch>,
    pub session_high_water: BTreeMap<TargetLineageId, SessionGeneration>,
    pub fence_high_water: BTreeMap<TargetLineageId, FenceEpoch>,
    pub transport_high_water: BTreeMap<TargetLineageId, TransportGeneration>,
    pub audit_high_water: u64,
    pub last_wall_at: TimestampMs,
    pub last_monotonic_at: MonotonicMillis,
}
impl DesktopAuthoritySnapshot {
    pub fn new(config: DesktopAuthorityConfig) -> Self {
        Self {
            version: DESKTOP_AUTHORITY_SNAPSHOT_VERSION,
            revision: 0,
            config,
            claims: BTreeMap::new(),
            sessions: BTreeMap::new(),
            leases: BTreeMap::new(),
            idempotency: BTreeMap::new(),
            activation_receipts: BTreeMap::new(),
            fence_evidence: BTreeMap::new(),
            claim_high_water: BTreeMap::new(),
            session_high_water: BTreeMap::new(),
            fence_high_water: BTreeMap::new(),
            transport_high_water: BTreeMap::new(),
            audit_high_water: 0,
            last_wall_at: TimestampMs(0),
            last_monotonic_at: MonotonicMillis(0),
        }
    }
    pub fn validate(&self) -> Result<(), ContractError> {
        self.config.validate()?;
        if self.version != DESKTOP_AUTHORITY_SNAPSHOT_VERSION
            || self.audit_high_water != self.revision
        {
            return Err(ContractError::InvalidRequest);
        }
        for (lineage, epoch) in &self.claim_high_water {
            if epoch.get() == 0
                || !self
                    .sessions
                    .values()
                    .any(|session| session.authority_scope.target_lineage_id == *lineage)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for (lineage, generation) in &self.session_high_water {
            if generation.get() == 0
                || !self
                    .sessions
                    .values()
                    .any(|session| session.authority_scope.target_lineage_id == *lineage)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for (lineage, epoch) in &self.fence_high_water {
            if epoch.get() == 0
                || !self
                    .sessions
                    .values()
                    .any(|session| session.authority_scope.target_lineage_id == *lineage)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for (lineage, generation) in &self.transport_high_water {
            if generation.get() == 0
                || !self
                    .sessions
                    .values()
                    .any(|session| session.authority_scope.target_lineage_id == *lineage)
            {
                return Err(ContractError::InvalidScope);
            }
        }

        for (lineage, durable) in &self.claims {
            durable.claim.validate()?;
            validate_desktop_scope(&durable.claim.authority_scope)?;
            durable.backend_exclusivity.validate()?;
            let claim_ttl = durable
                .expires_at
                .0
                .checked_sub(durable.issued_at.0)
                .ok_or(ContractError::InvalidScope)?;
            if durable.claim.authority_scope.target_lineage_id != *lineage
                || claim_ttl == 0
                || claim_ttl > self.config.claim_ttl_ms
                || claim_ttl
                    < durable
                        .heartbeat_interval_ms
                        .checked_add(durable.safety_margin_ms)
                        .ok_or(ContractError::InvalidScope)?
                || durable.heartbeat_interval_ms != self.config.heartbeat_interval_ms
                || durable.safety_margin_ms != self.config.claim_safety_margin_ms
                || durable.safety_margin_ms >= claim_ttl
                || durable.issued_at > self.last_monotonic_at
                || durable.last_wall_at > self.last_wall_at
                || self.claim_high_water.get(lineage) != Some(&durable.claim.claim_epoch)
                || self
                    .fence_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < durable.claim.fence_epoch)
            {
                return Err(ContractError::InvalidScope);
            }
            let session = self
                .sessions
                .get(&durable.session_id)
                .ok_or(ContractError::InvalidScope)?;
            if session.authority_scope != durable.claim.authority_scope
                || session.claim != durable.claim
                || session.actor_id != durable.actor_id
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for session in self.sessions.values() {
            validate_stored_session(session)?;
            let lineage = &session.authority_scope.target_lineage_id;
            if self
                .session_high_water
                .get(lineage)
                .is_none_or(|epoch| *epoch < session.session_generation)
                || self
                    .claim_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < session.claim.claim_epoch)
                || self
                    .fence_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < session.claim.fence_epoch)
                || !self.transport_high_water.contains_key(lineage)
            {
                return Err(ContractError::InvalidScope);
            }
            if matches!(
                session.state,
                TargetSessionState::Open | TargetSessionState::Ready | TargetSessionState::Degraded
            ) {
                if self.session_high_water.get(lineage) != Some(&session.session_generation)
                    || self.claim_high_water.get(lineage) != Some(&session.claim.claim_epoch)
                    || self.fence_high_water.get(lineage) != Some(&session.claim.fence_epoch)
                {
                    return Err(ContractError::InvalidScope);
                }
                if session.authority_scope.control_direction == ControlDirection::LocalDesktop {
                    let claim = self
                        .claims
                        .get(lineage)
                        .ok_or(ContractError::InvalidScope)?;
                    if claim.session_id != session.session_id
                        || claim.claim != session.claim
                        || claim.actor_id != session.actor_id
                    {
                        return Err(ContractError::InvalidScope);
                    }
                }
            }
            if matches!(
                session.state,
                TargetSessionState::Fenced | TargetSessionState::Closed
            ) && (session.local_lease.is_some() || session.remote_lease.is_some())
            {
                return Err(ContractError::InvalidScope);
            }
            if session.authority_scope.control_direction == ControlDirection::ConnectedComputer
                && matches!(
                    session.state,
                    TargetSessionState::Open
                        | TargetSessionState::Ready
                        | TargetSessionState::Degraded
                )
            {
                let lease = session
                    .remote_lease
                    .as_ref()
                    .ok_or(ContractError::InvalidScope)?;
                let receipt = self
                    .activation_receipts
                    .get(&lease.lease_id)
                    .ok_or(ContractError::InvalidScope)?;
                let expected = match session.state {
                    TargetSessionState::Open => DesktopActivationState::Prepared,
                    TargetSessionState::Ready | TargetSessionState::Degraded => {
                        DesktopActivationState::Confirmed
                    }
                    _ => unreachable!(),
                };
                if receipt.state != expected || receipt.lease != *lease {
                    return Err(ContractError::InvalidScope);
                }
            }
        }
        for (lease_id, durable) in &self.leases {
            durable.lease.validate()?;
            validate_desktop_scope(&durable.lease.key.authority_scope)?;
            let wall_ttl = durable
                .lease
                .expires_at
                .0
                .checked_sub(durable.lease.granted_at.0)
                .ok_or(ContractError::InvalidRequest)?;
            let monotonic_ttl = durable
                .expires_monotonic_at
                .0
                .checked_sub(durable.issued_monotonic_at.0)
                .ok_or(ContractError::InvalidRequest)?;
            if durable.lease.key.lease_id != *lease_id
                || durable.lease.key.authority_scope.control_direction
                    != ControlDirection::LocalDesktop
                || wall_ttl == 0
                || monotonic_ttl != wall_ttl
                || monotonic_ttl > self.config.maximum_lease_ttl_ms
                || durable.lease.granted_at > self.last_wall_at
                || durable.issued_monotonic_at > self.last_monotonic_at
            {
                return Err(ContractError::InvalidRequest);
            }
            let session = self
                .sessions
                .get(&durable.lease.key.session_id)
                .ok_or(ContractError::InvalidScope)?;
            if session.authority_scope != durable.lease.key.authority_scope
                || session.actor_id != durable.lease.key.actor_id
                || self
                    .fence_high_water
                    .get(&session.authority_scope.target_lineage_id)
                    .is_none_or(|epoch| *epoch < durable.lease.key.fence_epoch)
            {
                return Err(ContractError::InvalidScope);
            }
            if durable.state == LeaseState::Active
                && (!matches!(
                    session.state,
                    TargetSessionState::Ready | TargetSessionState::Degraded
                ) || session.local_lease.as_ref() != Some(&durable.lease))
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for record in self.idempotency.values() {
            record.validate()?;
            let session = self
                .sessions
                .get(&record.original_scope.session_id)
                .ok_or(ContractError::InvalidScope)?;
            if record.device_id.is_some()
                || record.original_scope.authority != session.authority_scope
                || record.original_scope.actor_id != session.actor_id
                || record.original_scope.session_generation != session.session_generation
                || record.original_scope.claim_id != session.claim.claim_id
                || record.original_scope.claim_epoch != session.claim.claim_epoch
                || self
                    .fence_high_water
                    .get(&session.authority_scope.target_lineage_id)
                    .is_none_or(|epoch| *epoch < record.original_scope.fence_epoch)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        for (lease_id, receipt) in &self.activation_receipts {
            receipt.validate(&self.config)?;
            let lineage = &receipt.session.authority_scope.target_lineage_id;
            let retained = self
                .sessions
                .get(&receipt.session.session_id)
                .ok_or(ContractError::InvalidScope)?;
            if receipt.lease.lease_id != *lease_id
                || self
                    .session_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < receipt.session.session_generation)
                || self
                    .claim_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < receipt.session.claim.claim_epoch)
                || self
                    .fence_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < receipt.lease.fence_epoch)
                || self
                    .transport_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < receipt.binding.transport_generation)
                || retained.authority_scope != receipt.session.authority_scope
                || retained.session_generation != receipt.session.session_generation
                || retained.daemon_boot_id != receipt.session.daemon_boot_id
                || retained.daemon_instance_id != receipt.session.daemon_instance_id
                || retained.backend_instance_id != receipt.session.backend_instance_id
                || retained.claim.claim_id != receipt.session.claim.claim_id
                || retained.claim.claim_epoch != receipt.session.claim.claim_epoch
                || retained.actor_id != receipt.session.actor_id
                || retained.capabilities != receipt.session.capabilities
                || retained.policy != receipt.session.policy
            {
                return Err(ContractError::InvalidScope);
            }
            match (receipt.state, retained.state) {
                (DesktopActivationState::Prepared, TargetSessionState::Open) => {
                    if retained.remote_lease.as_ref() != Some(&receipt.lease) {
                        return Err(ContractError::InvalidScope);
                    }
                }
                (
                    DesktopActivationState::Confirmed,
                    TargetSessionState::Ready | TargetSessionState::Degraded,
                ) => {
                    if retained.remote_lease.as_ref() != Some(&receipt.lease) {
                        return Err(ContractError::InvalidScope);
                    }
                }
                (_, TargetSessionState::Fenced | TargetSessionState::Closed) => {}
                _ => return Err(ContractError::InvalidScope),
            }
        }
        for (lineage, evidence) in &self.fence_evidence {
            let session = self
                .sessions
                .get(&evidence.session_id)
                .ok_or(ContractError::StaleFence)?;
            if evidence.target_lineage_id != *lineage
                || evidence.previous_fence_epoch >= evidence.fence_epoch
                || self
                    .fence_high_water
                    .get(lineage)
                    .is_none_or(|epoch| *epoch < evidence.fence_epoch)
                || session.authority_scope.target_lineage_id != *lineage
                || session.claim.fence_epoch != evidence.fence_epoch
                || !matches!(
                    session.state,
                    TargetSessionState::Fenced | TargetSessionState::Closed
                )
            {
                return Err(ContractError::StaleFence);
            }
        }
        Ok(())
    }
}
/// Fenced/closed sessions are recovery evidence, not usable sessions. A
/// connected-computer session cannot retain a live remote lease after fencing.
pub fn validate_stored_session(session: &TargetSession) -> Result<(), ContractError> {
    validate_desktop_scope(&session.authority_scope)?;
    session.claim.validate()?;
    session.capabilities.validate()?;
    session.policy.validate()?;
    if session.session_generation.get() == 0
        || session.claim.authority_scope != session.authority_scope
        || session.capabilities.authority_scope != session.authority_scope
        || session.capabilities.session_id != session.session_id
        || session.policy.authority_scope != session.authority_scope
    {
        return Err(ContractError::InvalidScope);
    }
    if matches!(
        session.state,
        TargetSessionState::Open | TargetSessionState::Ready | TargetSessionState::Degraded
    ) {
        session.validate()?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopAuthorityOutcome {
    Connected {
        session_generation: SessionGeneration,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
    },
    Activated {
        session_generation: SessionGeneration,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
    },
    LeaseChanged {
        lease_id: LeaseId,
        state: LeaseState,
    },
    Reserved {
        record: IdempotencyRecord,
    },
    DuplicateInProgress {
        record: IdempotencyRecord,
    },
    DuplicateTerminal {
        record: IdempotencyRecord,
    },
    DispatchIntentRecorded {
        record: IdempotencyRecord,
    },
    DispatchIntentAlreadyRecorded {
        record: IdempotencyRecord,
    },
    Committed {
        record: IdempotencyRecord,
    },
    Recovered {
        report: DesktopRecoveryReport,
    },
    Fenced {
        previous_fence_epoch: FenceEpoch,
        fence_epoch: FenceEpoch,
    },
    Heartbeat {
        expires_at: MonotonicMillis,
    },
    HumanTakeover {
        fence_epoch: FenceEpoch,
    },
    Released {
        fence_epoch: FenceEpoch,
    },
    PeerActivationPrepared {
        lease: RemoteLease,
    },
    PeerActivationAlreadyRecorded {
        lease: RemoteLease,
        state: DesktopActivationState,
    },
    PeerActivationConfirmed {
        lease: RemoteLease,
    },
}
#[derive(Debug, PartialEq, Eq)]
pub enum DesktopStoreError {
    Unavailable,
    RevisionConflict { expected: u64, actual: u64 },
    Corrupt(String),
    Rejected(ErrorCode),
    Contract(ContractError),
}
impl Clone for DesktopStoreError {
    fn clone(&self) -> Self {
        match self {
            Self::Unavailable => Self::Unavailable,
            Self::RevisionConflict { expected, actual } => Self::RevisionConflict {
                expected: *expected,
                actual: *actual,
            },
            Self::Corrupt(message) => Self::Corrupt(message.clone()),
            Self::Rejected(code) => Self::Rejected(*code),
            Self::Contract(error) => Self::Contract(clone_contract_error(error)),
        }
    }
}
impl From<ContractError> for DesktopStoreError {
    fn from(value: ContractError) -> Self {
        Self::Contract(value)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum DesktopRuntimeError {
    Contract(ContractError),
    Authority(ErrorCode),
    Store(DesktopStoreError),
    Peer(PeerBridgeError),
}
impl Clone for DesktopRuntimeError {
    fn clone(&self) -> Self {
        match self {
            Self::Contract(error) => Self::Contract(clone_contract_error(error)),
            Self::Authority(code) => Self::Authority(*code),
            Self::Store(error) => Self::Store(error.clone()),
            Self::Peer(error) => Self::Peer(*error),
        }
    }
}
impl From<ContractError> for DesktopRuntimeError {
    fn from(v: ContractError) -> Self {
        Self::Contract(v)
    }
}
impl From<ErrorCode> for DesktopRuntimeError {
    fn from(v: ErrorCode) -> Self {
        Self::Authority(v)
    }
}
impl From<DesktopStoreError> for DesktopRuntimeError {
    fn from(v: DesktopStoreError) -> Self {
        Self::Store(v)
    }
}
impl From<PeerBridgeError> for DesktopRuntimeError {
    fn from(v: PeerBridgeError) -> Self {
        Self::Peer(v)
    }
}
impl DesktopRuntimeError {
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::Contract(e) => contract_error_code(e),
            Self::Authority(e) => *e,
            Self::Store(
                DesktopStoreError::Unavailable | DesktopStoreError::RevisionConflict { .. },
            ) => ErrorCode::LedgerUnavailable,
            Self::Store(DesktopStoreError::Corrupt(_)) => ErrorCode::LedgerCorrupt,
            Self::Store(DesktopStoreError::Rejected(e)) => *e,
            Self::Store(DesktopStoreError::Contract(e)) => contract_error_code(e),
            Self::Peer(e) => ErrorCode::from(*e),
        }
    }
}

/// The frozen `mgo_core::phase1::ContractError` is a fieldless enum that is
/// deliberately neither `Copy` nor `Clone`, so a borrowed contract error cannot
/// be moved out of a shared reference and the daemon error enums cannot derive
/// `Clone`. Rebuild the variant by value instead. The match is exhaustive on
/// purpose: a new frozen variant becomes a compile error here rather than a
/// silently wrong clone.
fn clone_contract_error(error: &ContractError) -> ContractError {
    match error {
        ContractError::InvalidRequest => ContractError::InvalidRequest,
        ContractError::InvalidId => ContractError::InvalidId,
        ContractError::MonotonicOverflow => ContractError::MonotonicOverflow,
        ContractError::InvalidResultTransition => ContractError::InvalidResultTransition,
        ContractError::InvalidDeadline => ContractError::InvalidDeadline,
        ContractError::InvalidScope => ContractError::InvalidScope,
        ContractError::StaleClaim => ContractError::StaleClaim,
        ContractError::StaleSession => ContractError::StaleSession,
        ContractError::StaleFence => ContractError::StaleFence,
        ContractError::ExpiredLease => ContractError::ExpiredLease,
        ContractError::ActorMismatch => ContractError::ActorMismatch,
        ContractError::InvalidFrameCredit => ContractError::InvalidFrameCredit,
        ContractError::StaleReference => ContractError::StaleReference,
        ContractError::IncompatibleVersion => ContractError::IncompatibleVersion,
        ContractError::VersionMismatch => ContractError::VersionMismatch,
    }
}

/// Same reasoning as [`clone_contract_error`]: the frozen contract error
/// cannot be moved out of a shared reference, so rebuild it and let the frozen
/// `From<ContractError> for ErrorCode` mapping decide the wire code.
fn contract_error_code(error: &ContractError) -> ErrorCode {
    ErrorCode::from(clone_contract_error(error))
}

/// One atomic compare-and-apply boundary. A production implementation must
/// persist the complete transition before acknowledging it.
pub trait DesktopAuthorityStore: Send + Sync {
    fn load(&self) -> Result<Option<DesktopAuthoritySnapshot>, DesktopStoreError>;
    fn apply(
        &self,
        expected_revision: u64,
        command: DesktopAuthorityCommand,
    ) -> Result<(DesktopAuthoritySnapshot, DesktopAuthorityOutcome), DesktopStoreError>;
}
/// Production persistence is unavailable until an approved crash-safe,
/// cross-platform store is selected; callers fail closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableDesktopAuthorityStore;
impl DesktopAuthorityStore for UnavailableDesktopAuthorityStore {
    fn load(&self) -> Result<Option<DesktopAuthoritySnapshot>, DesktopStoreError> {
        Err(DesktopStoreError::Unavailable)
    }
    fn apply(
        &self,
        _: u64,
        _: DesktopAuthorityCommand,
    ) -> Result<(DesktopAuthoritySnapshot, DesktopAuthorityOutcome), DesktopStoreError> {
        Err(DesktopStoreError::Unavailable)
    }
}
pub trait DesktopAuditSink: Send + Sync {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoopDesktopAuditSink;
impl DesktopAuditSink for NoopDesktopAuditSink {
    fn append(&self, _: AuditRecord) -> Result<(), ErrorCode> {
        Ok(())
    }
}

/// Backend I/O only: no `DeviceId`, authority epochs, idempotency, or peer ownership.
pub trait DesktopInputAdapter: Send + Sync {
    /// `accepted_at` is the durable reservation time carried by the target result;
    /// `dispatched_at` is the actual backend invocation/observation time.
    fn dispatch(
        &self,
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> Result<DesktopAdapterDispatch, ErrorCode>;
    fn cancel_and_confirm(
        &self,
        binding: &DesktopBackendBinding,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAdapterDispatch {
    pub receipt: DispatchReceipt,
    pub result: TargetOperationResult,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopInputOutcome {
    Dispatched { record: IdempotencyRecord },
    DuplicateInProgress { record: IdempotencyRecord },
    DuplicateTerminal { record: IdempotencyRecord },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopPeerActivationContext {
    pub actor_id: ActorId,
    pub transport_generation: TransportGeneration,
    pub backend_exclusivity: EvidenceReference,
    pub monotonic_at: MonotonicMillis,
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
}
/// Forwarding seam only; the canonical `PeerBridgePort` remains the sole peer state-machine owner.
pub trait DesktopPeerBridgeBinding: Send + Sync {
    fn issue_remote_lease(
        &self,
        authority: &dyn mgo_core::peer_ports::PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
        context: DesktopPeerActivationContext,
    ) -> Result<RemoteLease, DesktopRuntimeError>;
}
/// Reuses one already-validated remote-principal mapping for the durable
/// receipt and for the canonical issuance, so the desktop receipt actor and
/// the canonical owner actor can never diverge. Authorization and
/// reconciliation stay delegated to the caller's authority hook.
struct PrevalidatedPeerAuthority<'a> {
    delegate: &'a dyn PeerAuthorityHook,
    request: RemotePrincipalRequest,
    mapping: RemotePrincipalMapping,
}
impl PeerAuthorityHook for PrevalidatedPeerAuthority<'_> {
    fn map_remote_principal(
        &self,
        request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        if request != &self.request {
            return Err(PeerBridgeError::InvalidRequest);
        }
        Ok(self.mapping.clone())
    }
    fn authorize_remote_request(
        &self,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.delegate.authorize_remote_request(request, actor)
    }
    fn reconcile_remote_state(
        &self,
        request: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        self.delegate.reconcile_remote_state(request)
    }
}
pub struct CanonicalDesktopPeerBridgeBinding {
    bridge: Arc<dyn PeerBridgePort>,
    runtime: Arc<crate::desktop_runtime::runtime::DesktopAuthorityRuntime>,
}
impl CanonicalDesktopPeerBridgeBinding {
    pub fn new(
        bridge: Arc<dyn PeerBridgePort>,
        runtime: Arc<crate::desktop_runtime::runtime::DesktopAuthorityRuntime>,
    ) -> Self {
        Self { bridge, runtime }
    }
}
impl DesktopPeerBridgeBinding for CanonicalDesktopPeerBridgeBinding {
    fn issue_remote_lease(
        &self,
        authority: &dyn mgo_core::peer_ports::PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
        context: DesktopPeerActivationContext,
    ) -> Result<RemoteLease, DesktopRuntimeError> {
        validate_peer_request(&PeerBridgeRequest::IssueRemoteLease(request.clone()))?;
        context.backend_exclusivity.validate()?;
        if context.transport_generation.get() == 0 {
            return Err(ContractError::InvalidRequest.into());
        }
        // The durable desktop receipt must name the same authenticated actor
        // that the canonical owner will use. The asserted actor is only an
        // audit input to the authority hook; it is never trusted as proof.
        let asserted_actor_id = ActorId::new(request.session.remote_principal_id.as_str())
            .map_err(|_| PeerBridgeError::InvalidRequest)?;
        let mapping_request = RemotePrincipalRequest {
            session: request.session.clone(),
            asserted_actor_id,
        };
        let mapping = authority.map_remote_principal(&mapping_request)?;
        mapping.validate(&mapping_request)?;
        if mapping.actor.actor_class != ActorClass::AiOrUntrustedSameUser
            || mapping.actor.actor_id != context.actor_id
        {
            return Err(PeerBridgeError::Unauthenticated.into());
        }
        // Policy is consulted before any durable preparation. A definitive
        // denial must not leave a prepared receipt behind. The canonical owner
        // authorizes again inside its own issuance, so this preflight never
        // replaces the canonical policy decision.
        policy.authorize(&mapping.actor, PeerBridgeOperation::IssueRemoteLease)?;
        // The canonical owner must use the exact mapping that the durable
        // receipt was prepared from, so the delegated issuance cannot resolve a
        // different actor than the one validated above.
        let validated_authority = PrevalidatedPeerAuthority {
            delegate: authority,
            request: mapping_request,
            mapping,
        };
        let expires_at = TimestampMs(
            request
                .observed_at
                .0
                .checked_add(request.requested_ttl_ms)
                .ok_or(ContractError::MonotonicOverflow)?,
        );
        let expires_monotonic_at = MonotonicMillis(
            context
                .monotonic_at
                .0
                .checked_add(request.requested_ttl_ms)
                .ok_or(ContractError::MonotonicOverflow)?,
        );
        let lease = RemoteLease {
            lease_id: request.lease_id.clone(),
            pairing_id: request.session.pairing_id.clone(),
            origin_peer_id: request.session.peer_id.clone(),
            remote_principal_id: request.session.remote_principal_id.clone(),
            authority_scope: request.session.authority_scope.clone(),
            target_session_id: request.session.session_id.clone(),
            target_session_generation: request.session.session_generation,
            claim_id: request.session.claim_id.clone(),
            claim_epoch: request.session.claim_epoch,
            fence_epoch: request.session.fence_epoch,
            allowed_actions: request.allowed_actions.clone(),
            issued_at: request.observed_at,
            expires_at,
            capabilities: request.session.capabilities.clone(),
            policy: request.session.policy.clone(),
        };
        lease.validate()?;
        let session = TargetSession {
            authority_scope: request.session.authority_scope.clone(),
            session_id: request.session.session_id.clone(),
            session_generation: request.session.session_generation,
            daemon_boot_id: request.session.daemon_boot_id.clone(),
            daemon_instance_id: request.session.daemon_instance_id.clone(),
            backend_instance_id: request.session.backend_instance_id.clone(),
            protocol_version: request.session.protocol_version,
            schema_version: request.session.schema_version,
            state: TargetSessionState::Open,
            claim: TargetClaimScope {
                authority_scope: request.session.authority_scope.clone(),
                claim_id: request.session.claim_id.clone(),
                claim_epoch: request.session.claim_epoch,
                fence_epoch: request.session.fence_epoch,
                device_id: None,
            },
            actor_id: context.actor_id.clone(),
            capabilities: request.session.capabilities.clone(),
            policy: request.session.policy.clone(),
            local_lease: None,
            remote_lease: Some(lease.clone()),
        };
        session.validate()?;
        let receipt = DesktopActivationReceipt {
            binding: DesktopBackendBinding {
                authority_scope: session.authority_scope.clone(),
                session_id: session.session_id.clone(),
                daemon_boot_id: session.daemon_boot_id.clone(),
                daemon_instance_id: session.daemon_instance_id.clone(),
                backend_instance_id: session.backend_instance_id.clone(),
                transport_generation: context.transport_generation,
                destination_epoch: 0,
            },
            session,
            lease: lease.clone(),
            state: DesktopActivationState::Prepared,
            backend_exclusivity: context.backend_exclusivity,
            observed_at: request.observed_at,
            monotonic_at: context.monotonic_at,
            expires_monotonic_at,
            context: DesktopRequestContext {
                request_id: context.request_id,
                correlation_id: context.correlation_id,
            },
        };
        // The expected lease is durable before canonical I/O. A duplicate call
        // returns that evidence without reissuing: canonical lease insertion is
        // deliberately not idempotent after a lost acknowledgment.
        match self.runtime.record_activation_receipt(receipt.clone())? {
            DesktopAuthorityOutcome::PeerActivationPrepared { .. } => {}
            DesktopAuthorityOutcome::PeerActivationAlreadyRecorded {
                lease: retained_lease,
                state,
            } if state == DesktopActivationState::Confirmed && retained_lease == lease => {
                return Ok(retained_lease);
            }
            DesktopAuthorityOutcome::PeerActivationAlreadyRecorded { .. } => {
                // A prepared receipt proves only that canonical I/O may have
                // started. It is never a successful activation acknowledgment.
                self.runtime.mark_backend_uncertain();
                return Err(ErrorCode::OutcomeUnknown.into());
            }
            _ => return Err(ErrorCode::InvalidRequest.into()),
        }
        let issued =
            match self
                .bridge
                .issue_remote_lease(&validated_authority, policy, audit, request)
            {
                Ok(issued) => issued,
                Err(error) => {
                    self.runtime.mark_backend_uncertain();
                    return Err(error.into());
                }
            };
        if issued != lease {
            self.runtime.mark_backend_uncertain();
            return Err(ErrorCode::OutcomeUnknown.into());
        }
        let mut confirmed = receipt;
        confirmed.state = DesktopActivationState::Confirmed;
        confirmed.session.state = TargetSessionState::Ready;
        match self.runtime.record_activation_receipt(confirmed)? {
            DesktopAuthorityOutcome::PeerActivationConfirmed { .. }
            | DesktopAuthorityOutcome::PeerActivationAlreadyRecorded { .. } => Ok(issued),
            _ => {
                self.runtime.mark_backend_uncertain();
                Err(ErrorCode::OutcomeUnknown.into())
            }
        }
    }
}
/// Prove a durably prepared remote lease through the canonical owner. Recovery
/// must never blindly reissue: the frozen lease slot accepts only one lease per
/// session, so a retry after a lost acknowledgment would be stale.
pub trait DesktopActivationRecovery: Send + Sync {
    fn recover_activation(
        &self,
        receipt: &DesktopActivationReceipt,
        observed_at: TimestampMs,
    ) -> Result<RemoteLease, DesktopRuntimeError>;
}
/// Peer authority hook: remote-principal mapping fails closed unless the
/// canonical owner supplies authentication evidence; authorization is local-state checked.
pub struct DesktopPeerAuthorityHook {
    pub runtime: Arc<crate::desktop_runtime::runtime::DesktopAuthorityRuntime>,
    pub clock: Arc<dyn crate::desktop_runtime::runtime::DesktopClock>,
}
impl mgo_core::peer_ports::PeerAuthorityHook for DesktopPeerAuthorityHook {
    fn map_remote_principal(
        &self,
        _: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        Err(PeerBridgeError::Unauthenticated)
    }
    fn authorize_remote_request(
        &self,
        r: &AuthorizeRemoteRequest,
        a: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.runtime
            .authorize_remote_request(r, a, self.clock.monotonic_at())
            .map_err(|e| match e.error_code() {
                ErrorCode::StaleClaim | ErrorCode::StaleSession => PeerBridgeError::StaleSession,
                ErrorCode::StaleFence => PeerBridgeError::StaleFence,
                ErrorCode::PermissionDenied | ErrorCode::HumanActionNotAuthorized => {
                    PeerBridgeError::PermissionDenied
                }
                ErrorCode::LedgerUnavailable | ErrorCode::LedgerCorrupt => {
                    PeerBridgeError::AuthorityUnavailable
                }
                _ => PeerBridgeError::InvalidRequest,
            })
    }
    fn reconcile_remote_state(
        &self,
        r: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        self.runtime
            .reconcile_remote_operation(r, self.clock.monotonic_at())
            .map_err(|e| match e.error_code() {
                ErrorCode::LedgerUnavailable | ErrorCode::LedgerCorrupt => {
                    PeerBridgeError::AuthorityUnavailable
                }
                ErrorCode::OutcomeUnknown => PeerBridgeError::OutcomeUnknown,
                _ => PeerBridgeError::InvalidRequest,
            })
    }
}

pub fn validate_desktop_scope(scope: &AuthorityScope) -> Result<(), ContractError> {
    scope.validate()?;
    if scope.target_kind != TargetKind::DesktopApp
        || scope.device_id.is_some()
        || scope.app_id.is_none()
        || scope.surface_id.is_some()
        || !matches!(
            scope.control_direction,
            ControlDirection::LocalDesktop | ControlDirection::ConnectedComputer
        )
    {
        return Err(ContractError::InvalidScope);
    }
    Ok(())
}

pub fn unknown_result_for_record(
    record: &IdempotencyRecord,
    at: TimestampMs,
) -> TargetOperationResult {
    let dispatched = matches!(
        record.dispatch_intent,
        mgo_core::phase1::idempotency::DispatchIntent::Recorded
            | mgo_core::phase1::idempotency::DispatchIntent::Unknown
    );
    TargetOperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        authority_scope: record.original_scope.authority.clone(),
        session_id: record.original_scope.session_id.clone(),
        claim_id: record.original_scope.claim_id.clone(),
        claim_epoch: record.original_scope.claim_epoch,
        fence_epoch: record.original_scope.fence_epoch,
        actor_id: record.actor_id.clone(),
        operation_id: record.operation_id.clone(),
        state: if dispatched {
            OperationState::OutcomeUnknown
        } else {
            OperationState::Fenced
        },
        outcome: if dispatched {
            OperationOutcome::Unknown
        } else {
            OperationOutcome::NotDispatched
        },
        was_dispatched: if dispatched {
            WasDispatched::Unknown
        } else {
            WasDispatched::False
        },
        effect_confirmation: if dispatched {
            EffectConfirmation::Unknown
        } else {
            EffectConfirmation::NotRequested
        },
        delivery_disposition: if dispatched {
            DeliveryDisposition::Unknown
        } else {
            DeliveryDisposition::NotDelivered
        },
        lease_invalidated: true,
        error: if dispatched {
            Some(ErrorCode::OutcomeUnknown)
        } else {
            Some(ErrorCode::StaleFence)
        },
        evidence: None,
        accepted_at: record.accepted_at,
        dispatched_at: None,
        finished_at: Some(at),
        reconciled_at: dispatched.then_some(at),
    }
}
pub fn validate_receipt_against_target_result(
    receipt: &DispatchReceipt,
    result: &TargetOperationResult,
) -> Result<(), ContractError> {
    match receipt.acceptance {
        DispatchAcceptance::Accepted
            if result.was_dispatched != WasDispatched::True
                || result.dispatched_at != Some(receipt.observed_at) =>
        {
            return Err(ContractError::InvalidResultTransition);
        }
        DispatchAcceptance::NotAccepted if result.was_dispatched == WasDispatched::True => {
            return Err(ContractError::InvalidResultTransition);
        }
        DispatchAcceptance::Unknown
            if result.was_dispatched == WasDispatched::False && result.dispatched_at.is_some() =>
        {
            return Err(ContractError::InvalidResultTransition);
        }
        _ => (),
    }
    if receipt.accepted_at.is_some_and(|a| a > receipt.observed_at) {
        return Err(ContractError::InvalidResultTransition);
    }
    Ok(())
}
