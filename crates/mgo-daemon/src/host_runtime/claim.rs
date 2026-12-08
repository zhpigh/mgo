//! Host-scoped claim ownership and the authority-owned durable idempotency ledger.
//!
//! WP3 owns policy and persistence orchestration here. It does not implement a
//! peer transport, remote lease, pairing validator, or endpoint state machine.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use mgo_core::phase1::{
    action::{ActionEnvelope, DispatchAcceptance, DispatchReceipt},
    audit::validate_fence_transition,
    capability::EvidenceReference,
    claim::{AuthenticatedClaimHandle, ClaimLease, ClaimScope, ClaimState, validate_claim},
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::AuthorityScope,
    error::{ErrorCode, OwnerClass, ProtocolError},
    human::HumanActionRequest,
    idempotency::{
        CanonicalRequestHash, ClaimScopedIdempotencyAuthority, CurrentValidity, DispatchIntent,
        IdempotencyAuthorityError, IdempotencyKeyScope, IdempotencyLookupOutcome,
        IdempotencyReconcileOutcome, IdempotencyRecord, IdempotencyRecordState,
        IdempotencyReservationRequest, IdempotencyReserveOutcome, IdempotencyRetention,
        validate_claim_handle,
    },
    identity::{
        ActorId, ClaimEpoch, ClaimId, CorrelationId, DaemonInstanceId, DeviceId, FenceEpoch,
        IdempotencyKey, MonotonicMillis, OperationId, OsSessionId, OsUserId, RequestId, SessionId,
        TimestampMs, TransportGeneration,
    },
    result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
    session::DeviceSession,
    version::SchemaVersion,
};

use super::audit::PendingFenceEvidence;

const SHA256_INITIAL: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Durable storage boundary. A production implementation must fsync the
/// snapshot before returning success; there is deliberately no memory fallback.
pub trait ClaimLedgerStorage: Send + Sync {
    fn load(&self) -> Result<ClaimLedgerSnapshot, IdempotencyAuthorityError>;
    fn persist(&self, snapshot: &ClaimLedgerSnapshot) -> Result<(), IdempotencyAuthorityError>;
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LedgerKey {
    pub scope: IdempotencyKeyScope,
}

impl LedgerKey {
    fn from_scope(scope: IdempotencyKeyScope) -> Self {
        Self { scope }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub record: IdempotencyRecord,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
}

/// Durable ownership is retained across restart so a new login session cannot
/// silently preempt an owner whose cleanup was never confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurableClaim {
    pub lease: ClaimLease,
    pub session_id: SessionId,
    pub actor_id: ActorId,
    pub fence_epoch: FenceEpoch,
    pub cleanup_confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimLedgerSnapshot {
    pub revision: u64,
    pub retention: IdempotencyRetention,
    pub entries: BTreeMap<LedgerKey, LedgerEntry>,
    pub claims: BTreeMap<DeviceId, DurableClaim>,
    /// High-water marks survive entry pruning, recovery, and authority handoff.
    pub claim_epochs: BTreeMap<DeviceId, ClaimEpoch>,
    pub fence_epochs: BTreeMap<DeviceId, FenceEpoch>,
    /// Partial fence evidence is durable before journal/audit I/O and removed
    /// only after both correlated writes succeed.
    pub pending_fences: BTreeMap<DeviceId, PendingFenceEvidence>,
    /// A prepared handoff is durable so a restarted old authority cannot grant
    /// a competing claim before the replacement explicitly accepts ownership.
    pub handoff_pending: bool,
}

impl ClaimLedgerSnapshot {
    pub fn empty(retention: IdempotencyRetention) -> Self {
        Self {
            revision: 0,
            retention,
            entries: BTreeMap::new(),
            claims: BTreeMap::new(),
            claim_epochs: BTreeMap::new(),
            fence_epochs: BTreeMap::new(),
            pending_fences: BTreeMap::new(),
            handoff_pending: false,
        }
    }

    fn validate(&self) -> Result<(), IdempotencyAuthorityError> {
        if self.handoff_pending && (!self.claims.is_empty() || !self.pending_fences.is_empty()) {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        if self.retention.minimum_retention_ms < IdempotencyRetention::DEFAULT.minimum_retention_ms
            || self.retention.maximum_retention_ms < self.retention.minimum_retention_ms
            || self.retention.policy_version == 0
        {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        for (key, entry) in &self.entries {
            entry
                .record
                .validate()
                .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
            if key.scope
                != entry
                    .record
                    .key_scope()
                    .map_err(|_| IdempotencyAuthorityError::Corrupt)?
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
            if entry.record.original_scope.session_id != entry.session_id
                || entry.record.original_scope.claim_id != entry.claim_id
                || entry.record.original_scope.claim_epoch != entry.claim_epoch
                || entry.record.original_scope.fence_epoch != entry.fence_epoch
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
            // This ledger is exclusively the connected-phone claim authority.
            // A target-general record without a device identity is invalid here,
            // not something to repair by inventing a synthetic device ID.
            let Some(device_id) = entry.record.device_id.as_ref() else {
                return Err(IdempotencyAuthorityError::Corrupt);
            };
            let high_water = self
                .claim_epochs
                .get(device_id)
                .copied()
                .unwrap_or(ClaimEpoch::new(0));
            if high_water < entry.claim_epoch
                || self
                    .fence_epochs
                    .get(device_id)
                    .copied()
                    .unwrap_or(FenceEpoch::new(0))
                    < entry.fence_epoch
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
        }
        for (device_id, claim) in &self.claims {
            if claim.lease.scope.device_id != *device_id
                || self
                    .claim_epochs
                    .get(device_id)
                    .copied()
                    .unwrap_or(ClaimEpoch::new(0))
                    < claim.lease.scope.claim_epoch
                || self
                    .fence_epochs
                    .get(device_id)
                    .copied()
                    .unwrap_or(FenceEpoch::new(0))
                    < claim.fence_epoch
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
        }
        for (device_id, pending) in &self.pending_fences {
            validate_fence_transition(&pending.transition)
                .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
            let pending_claim_epoch = pending
                .context
                .claim_epoch
                .ok_or(IdempotencyAuthorityError::Corrupt)?;
            if pending.context.device_id.as_ref() != Some(device_id)
                || pending.context.session_id.is_none()
                || pending.context.claim_id.is_none()
                || pending.context.fence_epoch != Some(pending.transition.fence_epoch)
                || self
                    .claim_epochs
                    .get(device_id)
                    .copied()
                    .unwrap_or(ClaimEpoch::new(0))
                    < pending_claim_epoch
                || self
                    .fence_epochs
                    .get(device_id)
                    .copied()
                    .unwrap_or(FenceEpoch::new(0))
                    < pending.transition.fence_epoch
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
            if let Some(claim) = self.claims.get(device_id) {
                let pending_session = pending
                    .context
                    .session_id
                    .as_ref()
                    .ok_or(IdempotencyAuthorityError::Corrupt)?;
                let pending_claim = pending
                    .context
                    .claim_id
                    .as_ref()
                    .ok_or(IdempotencyAuthorityError::Corrupt)?;
                if claim.session_id != *pending_session
                    || claim.lease.scope.claim_id != *pending_claim
                    || claim.lease.scope.claim_epoch != pending_claim_epoch
                    || claim.fence_epoch != pending.transition.fence_epoch
                {
                    return Err(IdempotencyAuthorityError::Corrupt);
                }
            }
            if let Some(journal) = &pending.journal {
                journal
                    .validate()
                    .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
                if pending.transition.journaled
                    || journal.device_id != *device_id
                    || Some(journal.session_id.clone()) != pending.context.session_id
                    || journal.recorded_at != pending.occurred_at
                    || journal.transition.previous_fence_epoch
                        != pending.transition.previous_fence_epoch
                    || journal.transition.fence_epoch != pending.transition.fence_epoch
                    || journal.transition.trigger != pending.transition.trigger
                    || journal.transition.queued_ai_removed != pending.transition.queued_ai_removed
                    || journal.transition.cancellation_requested
                        != pending.transition.cancellation_requested
                {
                    return Err(IdempotencyAuthorityError::Corrupt);
                }
            } else if !pending.transition.journaled {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
            if pending.correlated_audit_recorded
                && (pending.journal.is_some()
                    || !pending.transition.journaled
                    || !pending.human_grants.is_empty())
            {
                return Err(IdempotencyAuthorityError::Corrupt);
            }
            for grant in &pending.human_grants {
                if grant.context.device_id != pending.context.device_id
                    || grant.context.session_id != pending.context.session_id
                    || grant.context.claim_id != pending.context.claim_id
                    || grant.context.claim_epoch != pending.context.claim_epoch
                    || grant.context.fence_epoch != pending.context.fence_epoch
                    || grant.context.operation_id.is_some()
                    || grant.context.actor.actor_id.is_none()
                    || grant.context.actor.actor_class
                        != mgo_core::phase1::human::ActorClass::HumanBrokerVerified
                {
                    return Err(IdempotencyAuthorityError::Corrupt);
                }
            }
        }
        Ok(())
    }

    fn prune(&mut self, now: TimestampMs) -> bool {
        let before = self.entries.len();
        let retention = self.retention.maximum_retention_ms;
        self.entries.retain(|_, entry| {
            now.0 < entry.record.accepted_at.0
                || now.0.saturating_sub(entry.record.accepted_at.0) <= retention
        });
        before != self.entries.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAuthorityStatus {
    Available,
    Unavailable,
    Recovering,
    HandoffPending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorityHealth {
    Healthy,
    LedgerUnavailable,
    OwnershipUncertain,
    BackendUncertain,
    HandoffPending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimAuthorityConfig {
    pub heartbeat_interval_ms: u64,
    pub expiry_ms: u64,
    pub safety_margin_ms: u64,
    pub retention: IdempotencyRetention,
}

impl Default for ClaimAuthorityConfig {
    fn default() -> Self {
        Self {
            heartbeat_interval_ms: 5_000,
            expiry_ms: 15_000,
            safety_margin_ms: 2_000,
            retention: IdempotencyRetention::DEFAULT,
        }
    }
}

pub struct ClaimAuthenticationRequest<'a> {
    pub expected_scope: &'a ClaimScope,
    pub os_user_id: &'a OsUserId,
    pub os_session_id: &'a OsSessionId,
    pub now: MonotonicMillis,
}

/// OS/local IPC authentication hook. Implementations bind the process
/// credential and endpoint permission to the exact OS user and login session.
pub trait ClaimAuthenticator: Send + Sync {
    fn authenticate(&self, request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode>;
}

#[derive(Debug, Clone)]
pub struct ClaimRequest {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub actor_id: ActorId,
    pub daemon_instance_id: DaemonInstanceId,
    pub os_user_id: OsUserId,
    pub os_session_id: OsSessionId,
    pub transport_generation: TransportGeneration,
    pub fence_epoch: FenceEpoch,
    pub now: MonotonicMillis,
    pub backend_exclusivity: EvidenceReference,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimFailure {
    pub code: ErrorCode,
    pub owner_class: Option<OwnerClass>,
}

#[derive(Debug, Clone)]
struct ActiveClaim {
    lease: ClaimLease,
    session_id: SessionId,
    actor_id: ActorId,
    fence_epoch: FenceEpoch,
    cleanup_confirmed: bool,
}

struct AuthorityInner {
    status: ClaimAuthorityStatus,
    health: AuthorityHealth,
    claims: BTreeMap<DeviceId, ActiveClaim>,
    ledger: Option<ClaimLedgerSnapshot>,
    ledger_error: Option<IdempotencyAuthorityError>,
    last_now: MonotonicMillis,
    last_timestamp: TimestampMs,
}

/// One host-scoped owner for each target device. A second login session cannot
/// preempt a current or uncertain owner, even when it shares the same OS user.
pub struct HostClaimAuthority<S: ClaimLedgerStorage> {
    storage: Arc<S>,
    authenticator: Arc<dyn ClaimAuthenticator>,
    config: ClaimAuthorityConfig,
    inner: Mutex<AuthorityInner>,
}

impl<S: ClaimLedgerStorage> HostClaimAuthority<S> {
    pub fn new(
        storage: Arc<S>,
        authenticator: Arc<dyn ClaimAuthenticator>,
        config: ClaimAuthorityConfig,
    ) -> Self {
        let loaded = storage.load();
        let (ledger, ledger_error, claims, status, health) = match loaded {
            Ok(mut snapshot) => match snapshot.validate() {
                Ok(()) if snapshot.retention == config.retention => {
                    let recovered_claims = snapshot
                        .claims
                        .iter()
                        .map(|(device_id, claim)| {
                            let mut active = ActiveClaim {
                                lease: claim.lease.clone(),
                                session_id: claim.session_id.clone(),
                                actor_id: claim.actor_id.clone(),
                                fence_epoch: claim.fence_epoch,
                                cleanup_confirmed: false,
                            };
                            active.lease.state = ClaimState::Uncertain;
                            (device_id.clone(), active)
                        })
                        .collect::<BTreeMap<_, _>>();
                    let recovering =
                        !recovered_claims.is_empty() || !snapshot.pending_fences.is_empty();
                    let handoff_pending = snapshot.handoff_pending;
                    snapshot.claims.clear();
                    (
                        Some(snapshot),
                        None,
                        recovered_claims,
                        if handoff_pending {
                            ClaimAuthorityStatus::HandoffPending
                        } else if recovering {
                            ClaimAuthorityStatus::Recovering
                        } else {
                            ClaimAuthorityStatus::Available
                        },
                        if handoff_pending {
                            AuthorityHealth::HandoffPending
                        } else if recovering {
                            AuthorityHealth::OwnershipUncertain
                        } else {
                            AuthorityHealth::Healthy
                        },
                    )
                }
                Ok(()) => (
                    None,
                    Some(IdempotencyAuthorityError::Corrupt),
                    BTreeMap::new(),
                    ClaimAuthorityStatus::Unavailable,
                    AuthorityHealth::LedgerUnavailable,
                ),
                Err(error) => (
                    None,
                    Some(error),
                    BTreeMap::new(),
                    ClaimAuthorityStatus::Unavailable,
                    AuthorityHealth::LedgerUnavailable,
                ),
            },
            Err(error) => (
                None,
                Some(error),
                BTreeMap::new(),
                ClaimAuthorityStatus::Unavailable,
                AuthorityHealth::LedgerUnavailable,
            ),
        };
        Self {
            storage,
            authenticator,
            config,
            inner: Mutex::new(AuthorityInner {
                status,
                health,
                claims,
                ledger,
                ledger_error,
                last_now: MonotonicMillis(0),
                last_timestamp: TimestampMs(0),
            }),
        }
    }

    pub fn status(&self) -> ClaimAuthorityStatus {
        self.inner.lock().unwrap().status
    }

    pub fn health(&self) -> AuthorityHealth {
        self.inner.lock().unwrap().health
    }

    pub fn request_claim(&self, request: ClaimRequest) -> Result<ClaimLease, ClaimFailure> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::Available || inner.ledger.is_none() {
            return Err(ClaimFailure {
                code: ErrorCode::OwnershipUncertain,
                owner_class: None,
            });
        }
        if request.now < inner.last_now {
            return Err(ClaimFailure {
                code: ErrorCode::InvalidRequest,
                owner_class: None,
            });
        }
        // WP1 requires a positive fence epoch in every durable original
        // operation scope. Zero is the ledger's "no observation yet" sentinel,
        // not a usable initial session epoch; reject it before creating ownership.
        if request.fence_epoch.get() == 0 {
            return Err(ClaimFailure {
                code: ErrorCode::InvalidRequest,
                owner_class: None,
            });
        }
        if self.config.heartbeat_interval_ms == 0
            || self.config.safety_margin_ms == 0
            || self.config.expiry_ms <= self.config.safety_margin_ms
        {
            return Err(ClaimFailure {
                code: ErrorCode::InvalidRequest,
                owner_class: None,
            });
        }
        let previous_fence = inner
            .ledger
            .as_ref()
            .and_then(|ledger| ledger.fence_epochs.get(&request.device_id))
            .copied()
            .unwrap_or(FenceEpoch::new(0));
        if request.fence_epoch < previous_fence {
            return Err(ClaimFailure {
                code: ErrorCode::StaleFence,
                owner_class: None,
            });
        }

        if let Some(owner) = inner.claims.get_mut(&request.device_id) {
            let same_owner = owner.session_id == request.session_id
                && owner.lease.scope.claim_id == request.claim_id
                && owner.lease.scope.os_user_id == request.os_user_id
                && owner.lease.scope.os_session_id == request.os_session_id
                && owner.actor_id == request.actor_id;
            if same_owner && owner.lease.state == ClaimState::Granted && owner.cleanup_confirmed {
                if request.fence_epoch != owner.fence_epoch {
                    return Err(ClaimFailure {
                        code: ErrorCode::StaleFence,
                        owner_class: None,
                    });
                }
                self.authenticator
                    .authenticate(ClaimAuthenticationRequest {
                        expected_scope: &owner.lease.scope,
                        os_user_id: &owner.lease.scope.os_user_id,
                        os_session_id: &owner.lease.scope.os_session_id,
                        now: request.now,
                    })
                    .map_err(|code| ClaimFailure {
                        code,
                        owner_class: None,
                    })?;
                if validate_claim(&owner.lease, &owner.lease.scope, request.now).is_ok() {
                    let lease = owner.lease.clone();
                    inner.last_now = request.now;
                    return Ok(lease);
                }
                owner.lease.state = ClaimState::Uncertain;
                owner.cleanup_confirmed = false;
                inner.health = AuthorityHealth::OwnershipUncertain;
                return Err(ClaimFailure {
                    code: ErrorCode::OwnershipUncertain,
                    owner_class: None,
                });
            }
            // An inactive, cleanup-confirmed owner may be replaced only by a
            // new explicit claim request. Active or uncertain ownership is
            // never preempted, including for another login session of the same
            // OS user.
            let may_replace_cleaned_claim = owner.cleanup_confirmed
                && matches!(owner.lease.state, ClaimState::Revoked | ClaimState::Expired);
            if !may_replace_cleaned_claim {
                let owner_class = if owner.lease.scope.os_user_id == request.os_user_id {
                    OwnerClass::SameUser
                } else {
                    OwnerClass::OtherUser
                };
                return Err(ClaimFailure {
                    code: if owner.lease.state == ClaimState::Uncertain {
                        ErrorCode::OwnershipUncertain
                    } else {
                        ErrorCode::DeviceClaimed
                    },
                    owner_class: Some(owner_class),
                });
            }
        }

        let previous_epoch = inner
            .ledger
            .as_ref()
            .and_then(|ledger| ledger.claim_epochs.get(&request.device_id))
            .copied()
            .unwrap_or(ClaimEpoch::new(0));
        let claim_epoch = previous_epoch.next().map_err(|_| ClaimFailure {
            code: ErrorCode::InvalidRequest,
            owner_class: None,
        })?;
        let expires_at = request
            .now
            .0
            .checked_add(self.config.expiry_ms)
            .map(MonotonicMillis)
            .ok_or(ClaimFailure {
                code: ErrorCode::InvalidRequest,
                owner_class: None,
            })?;
        let scope = ClaimScope {
            device_id: request.device_id.clone(),
            claim_id: request.claim_id,
            claim_epoch,
            daemon_instance_id: request.daemon_instance_id,
            os_user_id: request.os_user_id,
            os_session_id: request.os_session_id,
            transport_generation: request.transport_generation,
        };
        let lease = ClaimLease {
            scope: scope.clone(),
            state: ClaimState::Granted,
            issued_at: request.now,
            expires_at,
            heartbeat_interval_ms: self.config.heartbeat_interval_ms,
            safety_margin_ms: self.config.safety_margin_ms,
            backend_exclusivity: Some(request.backend_exclusivity),
        };
        validate_claim(&lease, &scope, request.now).map_err(|error| ClaimFailure {
            code: error.into(),
            owner_class: None,
        })?;
        self.authenticator
            .authenticate(ClaimAuthenticationRequest {
                expected_scope: &scope,
                os_user_id: &scope.os_user_id,
                os_session_id: &scope.os_session_id,
                now: request.now,
            })
            .map_err(|code| ClaimFailure {
                code,
                owner_class: None,
            })?;

        let mut next = inner.ledger.clone().ok_or(ClaimFailure {
            code: ErrorCode::LedgerUnavailable,
            owner_class: None,
        })?;
        next.claim_epochs
            .insert(request.device_id.clone(), claim_epoch);
        next.fence_epochs
            .insert(request.device_id.clone(), request.fence_epoch);
        next.claims.insert(
            request.device_id.clone(),
            DurableClaim {
                lease: lease.clone(),
                session_id: request.session_id.clone(),
                actor_id: request.actor_id.clone(),
                fence_epoch: request.fence_epoch,
                cleanup_confirmed: true,
            },
        );
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ClaimFailure {
                code: error.into(),
                owner_class: None,
            })?;
        inner.claims.insert(
            request.device_id,
            ActiveClaim {
                lease: lease.clone(),
                session_id: request.session_id,
                actor_id: request.actor_id,
                fence_epoch: request.fence_epoch,
                cleanup_confirmed: true,
            },
        );
        inner.last_now = request.now;
        inner.health = AuthorityHealth::Healthy;
        Ok(lease)
    }

    pub fn authenticated_handle(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        now: MonotonicMillis,
    ) -> Result<AuthenticatedClaimHandle, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::Available {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let active = inner
            .claims
            .get(device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        if &active.session_id != session_id
            || active.lease.state != ClaimState::Granted
            || !active.cleanup_confirmed
        {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        validate_claim(&active.lease, &active.lease.scope, now)
            .map_err(|error| ProtocolError::new(error.into()))?;
        self.authenticator
            .authenticate(ClaimAuthenticationRequest {
                expected_scope: &active.lease.scope,
                os_user_id: &active.lease.scope.os_user_id,
                os_session_id: &active.lease.scope.os_session_id,
                now,
            })
            .map_err(ProtocolError::new)?;
        let scope = active.lease.scope.clone();
        inner.last_now = inner.last_now.max(now);
        Ok(AuthenticatedClaimHandle::from_authenticated_transport(
            scope,
        ))
    }

    pub fn validate_current(
        &self,
        lease: &ClaimLease,
        session_id: &SessionId,
        now: MonotonicMillis,
    ) -> Result<(), ProtocolError> {
        let inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::Available {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let active = inner
            .claims
            .get(&lease.scope.device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        if active.session_id != *session_id || active.lease != *lease || !active.cleanup_confirmed {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        validate_claim(&active.lease, &lease.scope, now)
            .map_err(|error| ProtocolError::new(error.into()))
    }

    /// Extend the active lease for `device_id` by one heartbeat interval.
    ///
    /// The lease already declares `heartbeat_interval_ms`; this implements the
    /// missing renewal so a long-lived daemon session keeps its claim. It
    /// extends the same lease only: `claim_epoch`, `fence_epoch` and the claim
    /// identity are never changed, and no new claim, fence or grant is created.
    ///
    /// `expected` is the caller's own copy of the lease. The renewal is refused
    /// unless it is still exactly the active lease, so a renewal can never
    /// extend a lease that another session or another daemon now holds.
    ///
    /// Fail closed: the renewal is refused unless the authority is available,
    /// the active claim is still the same lease, the lease is still granted and
    /// cleanup-confirmed, and the lease has not already expired. An expired
    /// lease is never resurrected.
    pub fn renew_lease(
        &self,
        device_id: &DeviceId,
        expected: &ClaimLease,
        now: MonotonicMillis,
    ) -> Result<ClaimLease, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::Available {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if now < inner.last_now {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        let active = inner
            .claims
            .get(device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        // The caller's lease must still be exactly the active one. A different
        // session, claim, epoch, daemon instance or OS identity is refused, and
        // so is a stale copy of the caller's own lease.
        if active.lease != *expected {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        if active.lease.state != ClaimState::Granted {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if !active.cleanup_confirmed {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        // An already expired lease stays expired: renewal never revives it.
        if now >= active.lease.expires_at {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        }
        let expires_at = MonotonicMillis(
            now.0
                .checked_add(self.config.expiry_ms)
                .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidRequest))?,
        );
        let mut renewed = active.lease.clone();
        // Slide the window as a whole so the lifetime stays exactly
        // `expiry_ms` and can never grow beyond the configured ceiling.
        renewed.issued_at = now;
        renewed.expires_at = expires_at;
        validate_claim(&renewed, &renewed.scope, now)
            .map_err(|error| ProtocolError::new(error.into()))?;
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        let Some(claim) = next.claims.get_mut(device_id) else {
            return Err(ProtocolError::new(ErrorCode::StaleClaim));
        };
        claim.lease = renewed.clone();
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        if let Some(stored) = inner.claims.get_mut(device_id) {
            stored.lease = renewed.clone();
        }
        inner.last_now = now;
        inner.health = AuthorityHealth::Healthy;
        Ok(renewed)
    }

    pub fn begin_outage(&self, health: AuthorityHealth) {
        let mut inner = self.inner.lock().unwrap();
        inner.status = ClaimAuthorityStatus::Unavailable;
        inner.health = health;
        for active in inner.claims.values_mut() {
            active.lease.state = ClaimState::Uncertain;
            active.cleanup_confirmed = false;
        }
    }

    pub fn begin_recovery(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.status = ClaimAuthorityStatus::Recovering;
        inner.health = AuthorityHealth::OwnershipUncertain;
        for active in inner.claims.values_mut() {
            active.lease.state = ClaimState::Uncertain;
            active.cleanup_confirmed = false;
        }
    }

    /// Records adapter/backend cleanup evidence before recovery or handoff.
    pub fn confirm_cleanup(&self, device_id: &DeviceId) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        let status = inner.status;
        let active = inner
            .claims
            .get_mut(device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        let cleaned_inactive_claim = status == ClaimAuthorityStatus::Available
            && matches!(
                active.lease.state,
                ClaimState::Revoked | ClaimState::Expired
            );
        if !matches!(
            status,
            ClaimAuthorityStatus::Recovering | ClaimAuthorityStatus::HandoffPending
        ) && !cleaned_inactive_claim
        {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        active.cleanup_confirmed = true;
        let lease = active.lease.clone();
        let session_id = active.session_id.clone();
        let actor_id = active.actor_id.clone();
        let fence_epoch = active.fence_epoch;
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if let Some(claim) = next.claims.get_mut(device_id) {
            claim.cleanup_confirmed = true;
        } else {
            next.claims.insert(
                device_id.clone(),
                DurableClaim {
                    lease,
                    session_id,
                    actor_id,
                    fence_epoch,
                    cleanup_confirmed: true,
                },
            );
        }
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    /// Reloads durable state and clears ownership only after every retained
    /// claim has confirmed cleanup. Claim epoch high-water marks are retained.
    pub fn complete_recovery(
        &self,
        authority_observed_at: TimestampMs,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        let loaded = self
            .storage
            .load()
            .map_err(|error| ProtocolError::new(error.into()))?;
        loaded
            .validate()
            .map_err(|error| ProtocolError::new(error.into()))?;
        if inner.status != ClaimAuthorityStatus::Recovering {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if inner.claims.values().any(|claim| !claim.cleanup_confirmed)
            || loaded.claims.values().any(|claim| !claim.cleanup_confirmed)
            || !loaded.pending_fences.is_empty()
        {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        for entry in loaded.entries.values() {
            if entry.record.state == IdempotencyRecordState::InProgress
                && Self::reconciliation_finished_at(entry, authority_observed_at)
                    != authority_observed_at
            {
                return Err(ProtocolError::new(ErrorCode::InternalError));
            }
        }
        inner.last_timestamp = inner.last_timestamp.max(authority_observed_at);
        let mut next = loaded;
        next.claims.clear();
        let mut reconciled_entries = false;
        for entry in next.entries.values_mut() {
            if entry.record.state != IdempotencyRecordState::InProgress {
                continue;
            }
            let finished_at = Self::reconciliation_finished_at(entry, authority_observed_at);
            let result = Self::reconciled_result(entry, finished_at);
            result
                .validate()
                .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
            entry.record.terminal_result = Some(result);
            entry.record.state = IdempotencyRecordState::Terminal;
            reconciled_entries = true;
        }
        next.validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if reconciled_entries || !inner.claims.is_empty() {
            self.persist_snapshot(&mut inner, next)?;
        } else {
            inner.ledger = Some(next);
        }
        inner.claims.clear();
        inner.ledger_error = None;
        inner.status = ClaimAuthorityStatus::Available;
        inner.health = AuthorityHealth::Healthy;
        Ok(())
    }

    pub fn revoke(&self, device_id: &DeviceId) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        let active = inner
            .claims
            .get_mut(device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
        active.lease.state = ClaimState::Revoked;
        active.cleanup_confirmed = false;
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if let Some(claim) = next.claims.get_mut(device_id) {
            claim.lease.state = ClaimState::Revoked;
            claim.cleanup_confirmed = false;
        }
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    /// Atomically advances the fence high-water mark and reserves durable
    /// correlated fence evidence before any journal or main-audit I/O.
    pub(crate) fn commit_fence_evidence(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        fence_epoch: FenceEpoch,
        pending: PendingFenceEvidence,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .ledger
            .as_ref()
            .is_some_and(|ledger| ledger.pending_fences.contains_key(device_id))
        {
            // Never overwrite unresolved journal/audit evidence with a later
            // fence. The earlier obligation must be reconciled first.
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        {
            let active = inner
                .claims
                .get(device_id)
                .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?;
            if active.session_id != *session_id
                || active.lease.state != ClaimState::Granted
                || fence_epoch <= active.fence_epoch
                || pending.context.device_id.as_ref() != Some(device_id)
                || pending.context.session_id.as_ref() != Some(session_id)
                || pending.context.claim_id.as_ref() != Some(&active.lease.scope.claim_id)
                || pending.context.claim_epoch != Some(active.lease.scope.claim_epoch)
                || pending.context.fence_epoch != Some(fence_epoch)
                || pending.transition.fence_epoch != fence_epoch
            {
                return Err(ProtocolError::new(ErrorCode::StaleFence));
            }
        }
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if let Some(claim) = next.claims.get_mut(device_id) {
            claim.fence_epoch = fence_epoch;
        }
        next.fence_epochs.insert(device_id.clone(), fence_epoch);
        next.pending_fences.insert(device_id.clone(), pending);
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        // The durable high-water mark and pending evidence are authoritative.
        // Mirror them into the live claim only after persistence succeeds.
        inner
            .claims
            .get_mut(device_id)
            .ok_or_else(|| ProtocolError::new(ErrorCode::StaleClaim))?
            .fence_epoch = fence_epoch;
        Ok(())
    }

    /// Records successful reserved-journal I/O before the correlated main-audit
    /// attempt. This is idempotent for crash retries.
    pub(crate) fn mark_pending_fence_journaled(
        &self,
        device_id: &DeviceId,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if !matches!(
            inner.status,
            ClaimAuthorityStatus::Available
                | ClaimAuthorityStatus::Recovering
                | ClaimAuthorityStatus::HandoffPending
        ) {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        let Some(pending) = next.pending_fences.get_mut(device_id) else {
            return Err(ProtocolError::new(ErrorCode::StaleFence));
        };
        if pending.journal.is_none() {
            return if pending.transition.journaled {
                Ok(())
            } else {
                Err(ProtocolError::new(ErrorCode::LedgerCorrupt))
            };
        }
        pending.journal = None;
        pending.transition.journaled = true;
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    /// Durably retires human-grant audit obligations after their appends succeed.
    /// A crash before this write may replay the appends, but can never lose them.
    pub(crate) fn mark_pending_fence_human_grants_audited(
        &self,
        device_id: &DeviceId,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if !matches!(
            inner.status,
            ClaimAuthorityStatus::Available
                | ClaimAuthorityStatus::Recovering
                | ClaimAuthorityStatus::HandoffPending
        ) {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        let Some(pending) = next.pending_fences.get_mut(device_id) else {
            return Err(ProtocolError::new(ErrorCode::StaleFence));
        };
        if pending.journal.is_some() || !pending.transition.journaled {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        if pending.human_grants.is_empty() {
            return Ok(());
        }
        pending.human_grants.clear();
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    /// Durably records that the correlated main-audit fence event and all human
    /// grant revocation events were appended. This is idempotent for crash retry.
    pub(crate) fn mark_pending_fence_audited(
        &self,
        device_id: &DeviceId,
    ) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if !matches!(
            inner.status,
            ClaimAuthorityStatus::Available
                | ClaimAuthorityStatus::Recovering
                | ClaimAuthorityStatus::HandoffPending
        ) {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        let Some(pending) = next.pending_fences.get_mut(device_id) else {
            return Err(ProtocolError::new(ErrorCode::StaleFence));
        };
        if pending.correlated_audit_recorded {
            return Ok(());
        }
        if pending.journal.is_some()
            || !pending.transition.journaled
            || !pending.human_grants.is_empty()
        {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        pending.correlated_audit_recorded = true;
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    /// Clears partial fence evidence only after durable proof of both the
    /// reserved journal write and correlated main/grant audits. Missing evidence
    /// is treated as an idempotent success.
    pub(crate) fn clear_pending_fence(&self, device_id: &DeviceId) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if !matches!(
            inner.status,
            ClaimAuthorityStatus::Available
                | ClaimAuthorityStatus::Recovering
                | ClaimAuthorityStatus::HandoffPending
        ) {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut next = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if let Some(pending) = next.pending_fences.get(device_id) {
            // Clearing is the final step after the journal, correlated main
            // audit, and grant revocation obligations are all durably complete.
            if pending.journal.is_some()
                || !pending.transition.journaled
                || !pending.human_grants.is_empty()
                || !pending.correlated_audit_recorded
            {
                return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
            }
        }
        if next.pending_fences.remove(device_id).is_none() {
            return Ok(());
        }
        self.persist_snapshot(&mut inner, next)
            .map_err(|error| ProtocolError::new(error.into()))?;
        Ok(())
    }

    pub(crate) fn pending_fences(&self) -> Result<Vec<PendingFenceEvidence>, ProtocolError> {
        let inner = self.inner.lock().unwrap();
        Ok(inner
            .ledger
            .as_ref()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?
            .pending_fences
            .values()
            .cloned()
            .collect())
    }

    pub fn prepare_handoff(&self) -> Result<ClaimLedgerSnapshot, ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::Available
            || inner
                .claims
                .values()
                .any(|claim| claim.lease.state == ClaimState::Granted || !claim.cleanup_confirmed)
            || inner
                .ledger
                .as_ref()
                .is_some_and(|ledger| !ledger.pending_fences.is_empty())
        {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut snapshot = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        // All retained owners are inactive and cleanup-confirmed. The successor
        // receives high-water marks and ledger history, not live ownership.
        snapshot.claims.clear();
        snapshot.handoff_pending = true;
        self.persist_snapshot(&mut inner, snapshot.clone())
            .map_err(|error| ProtocolError::new(error.into()))?;
        // The durable handoff snapshot intentionally contains no live ownership.
        // Mirror that fact in memory so cancel/accept cannot resurrect a cleaned
        // predecessor claim and block the successor's explicit claim request.
        inner.claims.clear();
        inner.status = ClaimAuthorityStatus::HandoffPending;
        inner.health = AuthorityHealth::HandoffPending;
        Ok(snapshot)
    }

    pub fn cancel_handoff(&self) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::HandoffPending || inner.ledger.is_none() {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut snapshot = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if !snapshot.handoff_pending {
            return Err(ProtocolError::new(ErrorCode::LedgerCorrupt));
        }
        snapshot.handoff_pending = false;
        self.persist_snapshot(&mut inner, snapshot)
            .map_err(|error| ProtocolError::new(error.into()))?;
        inner.status = ClaimAuthorityStatus::Available;
        inner.health = AuthorityHealth::Healthy;
        Ok(())
    }

    /// Explicitly accepts a durably prepared handoff. Until this succeeds both a
    /// restarted predecessor and the successor remain fail-closed for new claims.
    pub fn accept_handoff(&self) -> Result<(), ProtocolError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.status != ClaimAuthorityStatus::HandoffPending || inner.ledger.is_none() {
            return Err(ProtocolError::new(ErrorCode::OwnershipUncertain));
        }
        let mut snapshot = inner
            .ledger
            .clone()
            .ok_or_else(|| ProtocolError::new(ErrorCode::LedgerUnavailable))?;
        if !snapshot.handoff_pending {
            return Err(ProtocolError::new(ErrorCode::LedgerCorrupt));
        }
        snapshot.handoff_pending = false;
        self.persist_snapshot(&mut inner, snapshot)
            .map_err(|error| ProtocolError::new(error.into()))?;
        inner.status = ClaimAuthorityStatus::Available;
        inner.health = AuthorityHealth::Healthy;
        Ok(())
    }

    pub fn claim_for(&self, device_id: &DeviceId) -> Option<ClaimLease> {
        self.inner
            .lock()
            .unwrap()
            .claims
            .get(device_id)
            .map(|claim| claim.lease.clone())
    }

    pub fn ledger_snapshot(&self) -> Result<ClaimLedgerSnapshot, IdempotencyAuthorityError> {
        self.inner
            .lock()
            .unwrap()
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)
    }

    fn check_handle(
        inner: &AuthorityInner,
        handle: &AuthenticatedClaimHandle,
    ) -> Result<(), IdempotencyAuthorityError> {
        if inner.status != ClaimAuthorityStatus::Available {
            return Err(IdempotencyAuthorityError::Unavailable);
        }
        let active = inner
            .claims
            .get(&handle.scope().device_id)
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        validate_claim_handle(handle, &active.lease.scope)?;
        if active.lease.state != ClaimState::Granted || !active.cleanup_confirmed {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        Ok(())
    }

    fn fail_ledger_closed(
        inner: &mut AuthorityInner,
        error: IdempotencyAuthorityError,
    ) -> IdempotencyAuthorityError {
        inner.ledger = None;
        inner.ledger_error = Some(error);
        inner.status = ClaimAuthorityStatus::Unavailable;
        inner.health = AuthorityHealth::LedgerUnavailable;
        for claim in inner.claims.values_mut() {
            claim.lease.state = ClaimState::Uncertain;
            claim.cleanup_confirmed = false;
        }
        error
    }

    fn persist_snapshot(
        &self,
        inner: &mut AuthorityInner,
        mut next: ClaimLedgerSnapshot,
    ) -> Result<(), IdempotencyAuthorityError> {
        let revision = match inner.ledger.as_ref() {
            Some(ledger) => ledger.revision,
            None => {
                return Err(Self::fail_ledger_closed(
                    inner,
                    IdempotencyAuthorityError::Unavailable,
                ));
            }
        };
        next.revision = match revision.checked_add(1) {
            Some(revision) => revision,
            None => {
                return Err(Self::fail_ledger_closed(
                    inner,
                    IdempotencyAuthorityError::Internal,
                ));
            }
        };
        if next.validate().is_err() {
            return Err(Self::fail_ledger_closed(
                inner,
                IdempotencyAuthorityError::Corrupt,
            ));
        }
        if let Err(error) = self.storage.persist(&next) {
            return Err(Self::fail_ledger_closed(inner, error));
        }
        inner.ledger = Some(next);
        inner.ledger_error = None;
        Ok(())
    }

    fn current_validity(
        inner: &AuthorityInner,
        entry: &LedgerEntry,
        authority_observed_at: TimestampMs,
    ) -> CurrentValidity {
        let active = entry
            .record
            .device_id
            .as_ref()
            .and_then(|device_id| inner.claims.get(device_id));
        CurrentValidity {
            claim_current: active.is_some_and(|claim| {
                claim.lease.state == ClaimState::Granted
                    && claim.lease.scope.claim_id == entry.claim_id
                    && claim.lease.scope.claim_epoch == entry.claim_epoch
            }),
            session_current: active.is_some_and(|claim| claim.session_id == entry.session_id),
            // Controller leases are owned outside the host-claim layer.
            lease_valid: false,
            reconciled_at: authority_observed_at,
        }
    }

    fn check_entry_scope(
        handle: &AuthenticatedClaimHandle,
        entry: &LedgerEntry,
    ) -> Result<(), IdempotencyAuthorityError> {
        // Idempotency keys deliberately outlive session, claim, boot, and fence
        // generations. A current successor handle may finish or reconcile an
        // operation admitted by its predecessor, but never cross device scope.
        if entry.record.device_id.as_ref() != Some(&handle.scope().device_id) {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        Ok(())
    }

    fn reconcile_entry(
        &self,
        inner: &mut AuthorityInner,
        key: &LedgerKey,
        handle: &AuthenticatedClaimHandle,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReconcileOutcome, IdempotencyAuthorityError> {
        let mut next = inner
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        let entry = next
            .entries
            .get_mut(key)
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        Self::check_entry_scope(handle, entry)?;
        if authority_observed_at < entry.record.accepted_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        inner.last_timestamp = TimestampMs(
            inner
                .last_timestamp
                .0
                .max(authority_observed_at.0)
                .max(entry.record.accepted_at.0),
        );
        if entry.record.state == IdempotencyRecordState::Terminal {
            return Ok(IdempotencyReconcileOutcome::Unchanged);
        }
        let finished_at = Self::reconciliation_finished_at(entry, authority_observed_at);
        inner.last_timestamp = inner.last_timestamp.max(finished_at);
        let result = Self::reconciled_result(entry, finished_at);
        result
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        entry.record.terminal_result = Some(result.clone());
        entry.record.state = IdempotencyRecordState::Terminal;
        self.persist_snapshot(inner, next)?;
        Ok(IdempotencyReconcileOutcome::MarkedUnknown { result })
    }

    fn reconciliation_finished_at(
        entry: &LedgerEntry,
        authority_observed_at: TimestampMs,
    ) -> TimestampMs {
        let receipt_observed_at = entry
            .record
            .backend_receipt
            .as_ref()
            .map(|receipt| receipt.observed_at);
        let backend_accepted_at = entry
            .record
            .backend_receipt
            .as_ref()
            .and_then(|receipt| receipt.accepted_at);
        TimestampMs(
            authority_observed_at
                .0
                .max(entry.record.accepted_at.0)
                .max(receipt_observed_at.map_or(0, |at| at.0))
                .max(backend_accepted_at.map_or(0, |at| at.0)),
        )
    }

    fn reconciled_result(entry: &LedgerEntry, finished_at: TimestampMs) -> OperationResult {
        let receipt_observed_at = entry
            .record
            .backend_receipt
            .as_ref()
            .map(|receipt| receipt.observed_at);
        let backend_accepted_at = entry
            .record
            .backend_receipt
            .as_ref()
            .and_then(|receipt| receipt.accepted_at);
        let (state, outcome, was_dispatched, dispatched_at) = match entry.record.dispatch_intent {
            DispatchIntent::NotRecorded => (
                OperationState::Fenced,
                OperationOutcome::NotDispatched,
                WasDispatched::False,
                None,
            ),
            DispatchIntent::Recorded | DispatchIntent::Unknown => {
                match entry
                    .record
                    .backend_receipt
                    .as_ref()
                    .map(|receipt| receipt.acceptance)
                {
                    Some(DispatchAcceptance::Accepted) => (
                        OperationState::OutcomeUnknown,
                        OperationOutcome::Unknown,
                        WasDispatched::True,
                        backend_accepted_at.or(receipt_observed_at),
                    ),
                    Some(DispatchAcceptance::NotAccepted) => (
                        OperationState::Failed,
                        OperationOutcome::FailedNoEffect,
                        WasDispatched::False,
                        None,
                    ),
                    Some(DispatchAcceptance::Unknown) | None => (
                        OperationState::OutcomeUnknown,
                        OperationOutcome::Unknown,
                        WasDispatched::Unknown,
                        None,
                    ),
                }
            }
        };
        OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id: entry.record.operation_id.clone(),
            device_id: entry
                .record
                .device_id
                .clone()
                .expect("host claim ledger records require a device identity"),
            session_id: entry.session_id.clone(),
            claim_id: entry.claim_id.clone(),
            claim_epoch: entry.claim_epoch,
            fence_epoch: entry.fence_epoch,
            actor_id: entry.record.actor_id.clone(),
            state,
            outcome,
            was_dispatched,
            effect_confirmation: match was_dispatched {
                WasDispatched::False => EffectConfirmation::NotRequested,
                WasDispatched::True | WasDispatched::Unknown => EffectConfirmation::Unknown,
            },
            delivery_disposition: match was_dispatched {
                WasDispatched::False => DeliveryDisposition::NotDelivered,
                WasDispatched::True | WasDispatched::Unknown => DeliveryDisposition::Unknown,
            },
            lease_invalidated: true,
            error: match state {
                OperationState::OutcomeUnknown => Some(ErrorCode::OutcomeUnknown),
                OperationState::Fenced => Some(ErrorCode::StaleFence),
                OperationState::Failed => Some(ErrorCode::BackendError),
                _ => None,
            },
            evidence: entry
                .record
                .backend_receipt
                .as_ref()
                .and_then(|receipt| receipt.evidence.clone()),
            accepted_at: entry.record.accepted_at,
            dispatched_at,
            finished_at: Some(finished_at),
            reconciled_at: (state == OperationState::OutcomeUnknown).then_some(finished_at),
        }
    }
}

impl<S: ClaimLedgerStorage> ClaimScopedIdempotencyAuthority for HostClaimAuthority<S> {
    fn reserve(
        &self,
        handle: &AuthenticatedClaimHandle,
        request: &IdempotencyReservationRequest,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReserveOutcome, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        if request.device_id.as_ref() != Some(&handle.scope().device_id) {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        request
            .validate()
            .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        if authority_observed_at < request.requested_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        let active = request
            .device_id
            .as_ref()
            .and_then(|device_id| inner.claims.get(device_id))
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        let supplied_scope_is_current = request.original_scope.claim_scope.as_ref()
            == Some(handle.scope())
            && request.original_scope.session_id == active.session_id
            && request.original_scope.fence_epoch == active.fence_epoch;
        let key_scope = request
            .key_scope()
            .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        let key = LedgerKey::from_scope(key_scope);
        let mut next = inner
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        next.prune(authority_observed_at);
        inner.last_timestamp = inner
            .last_timestamp
            .max(request.requested_at)
            .max(authority_observed_at);
        if let Some(existing) = next.entries.get(&key) {
            // Lookup identity intentionally excludes session/claim/fence
            // generations. The supplied scope locates the key; the immutable
            // retained record remains the source of the original operation scope.
            if existing.record.canonical_hash != request.canonical_hash {
                return Ok(IdempotencyReserveOutcome::Conflict {
                    stored_hash: existing.record.canonical_hash,
                    supplied_hash: request.canonical_hash,
                });
            }
            if existing.record.state == IdempotencyRecordState::InProgress {
                let record = existing.record.clone();
                return Ok(IdempotencyReserveOutcome::DuplicateInProgress { record });
            }
            let result = existing
                .record
                .terminal_result
                .clone()
                .ok_or(IdempotencyAuthorityError::Corrupt)?;
            let validity = Self::current_validity(&inner, existing, authority_observed_at);
            return Ok(IdempotencyReserveOutcome::DuplicateTerminal { result, validity });
        }
        if !supplied_scope_is_current {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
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
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        let entry = LedgerEntry {
            record: record.clone(),
            session_id: request.original_scope.session_id.clone(),
            claim_id: request.original_scope.claim_id.clone(),
            claim_epoch: request.original_scope.claim_epoch,
            fence_epoch: request.original_scope.fence_epoch,
        };
        next.entries.insert(key, entry);
        self.persist_snapshot(&mut inner, next)?;
        Ok(IdempotencyReserveOutcome::Reserved { record })
    }

    fn record_dispatch_intent(
        &self,
        handle: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        op: &OperationId,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        let mut next = inner
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        let ledger_key = LedgerKey::from_scope(key_scope.clone());
        let entry = next
            .entries
            .get_mut(&ledger_key)
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        Self::check_entry_scope(handle, entry)?;
        if entry.record.operation_id != *op
            || entry.record.state != IdempotencyRecordState::InProgress
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        entry.record.dispatch_intent = DispatchIntent::Recorded;
        let result = entry.record.clone();
        self.persist_snapshot(&mut inner, next)?;
        Ok(result)
    }

    fn record_backend_receipt(
        &self,
        handle: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        op: &OperationId,
        receipt: DispatchReceipt,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        let mut next = inner
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        let ledger_key = LedgerKey::from_scope(key_scope.clone());
        let entry = next
            .entries
            .get_mut(&ledger_key)
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        Self::check_entry_scope(handle, entry)?;
        if entry.record.operation_id != *op
            || entry.record.state != IdempotencyRecordState::InProgress
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        if entry.record.dispatch_intent == DispatchIntent::NotRecorded {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        if entry
            .record
            .backend_receipt
            .as_ref()
            .is_some_and(|existing| existing != &receipt)
        {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        let observed_at = receipt.observed_at;
        entry.record.backend_receipt = Some(receipt);
        inner.last_timestamp = inner.last_timestamp.max(observed_at);
        let result = entry.record.clone();
        self.persist_snapshot(&mut inner, next)?;
        Ok(result)
    }

    fn complete(
        &self,
        handle: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        op: &OperationId,
        result: OperationResult,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        let mut next = inner
            .ledger
            .clone()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        let ledger_key = LedgerKey::from_scope(key_scope.clone());
        let entry = next
            .entries
            .get_mut(&ledger_key)
            .ok_or(IdempotencyAuthorityError::WrongClaimScope)?;
        Self::check_entry_scope(handle, entry)?;
        if entry.record.operation_id != *op
            || result.operation_id != *op
            || result.device_id != handle.scope().device_id
            || result.actor_id != *key_scope.actor_id()
            || result.session_id != entry.session_id
            || result.claim_id != entry.claim_id
            || result.claim_epoch != entry.claim_epoch
            || result.fence_epoch != entry.fence_epoch
            || entry.record.state != IdempotencyRecordState::InProgress
            || !result.state.is_terminal()
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        result
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        if let Some(finished_at) = result.finished_at {
            inner.last_timestamp = inner.last_timestamp.max(finished_at);
        }
        entry.record.terminal_result = Some(result);
        entry.record.state = IdempotencyRecordState::Terminal;
        let record = entry.record.clone();
        self.persist_snapshot(&mut inner, next)?;
        Ok(record)
    }

    fn lookup(
        &self,
        handle: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyLookupOutcome, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        if key_scope
            .authority_scope()
            .device_id
            .as_ref()
            .is_some_and(|device_id| device_id != &handle.scope().device_id)
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let ledger_key = LedgerKey::from_scope(key_scope.clone());
        let entry = inner
            .ledger
            .as_ref()
            .ok_or(IdempotencyAuthorityError::Unavailable)?
            .entries
            .get(&ledger_key)
            .cloned();
        let Some(entry) = entry else {
            inner.last_timestamp = inner.last_timestamp.max(authority_observed_at);
            return Ok(IdempotencyLookupOutcome::NotFound);
        };
        if authority_observed_at < entry.record.accepted_at {
            return Err(IdempotencyAuthorityError::Internal);
        }
        inner.last_timestamp = inner.last_timestamp.max(authority_observed_at);
        if entry.record.state == IdempotencyRecordState::InProgress {
            Ok(IdempotencyLookupOutcome::InProgress {
                record: entry.record.clone(),
            })
        } else {
            Ok(IdempotencyLookupOutcome::Terminal {
                result: entry
                    .record
                    .terminal_result
                    .clone()
                    .ok_or(IdempotencyAuthorityError::Corrupt)?,
                validity: Self::current_validity(&inner, &entry, authority_observed_at),
            })
        }
    }

    fn reconcile(
        &self,
        handle: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReconcileOutcome, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        if key_scope
            .authority_scope()
            .device_id
            .as_ref()
            .is_some_and(|device_id| device_id != &handle.scope().device_id)
        {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let ledger_key = LedgerKey::from_scope(key_scope.clone());
        self.reconcile_entry(&mut inner, &ledger_key, handle, authority_observed_at)
    }
}

impl<S: ClaimLedgerStorage> HostClaimAuthority<S> {
    /// Reconcile by operation identity for peer/runtime recovery paths that do
    /// not possess the original client idempotency key.
    pub fn reconcile_operation(
        &self,
        handle: &AuthenticatedClaimHandle,
        device_id: &DeviceId,
        operation_id: &OperationId,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReconcileOutcome, IdempotencyAuthorityError> {
        let mut inner = self.inner.lock().unwrap();
        Self::check_handle(&inner, handle)?;
        if device_id != &handle.scope().device_id {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        let ledger = inner
            .ledger
            .as_ref()
            .ok_or(IdempotencyAuthorityError::Unavailable)?;
        let matches = ledger
            .entries
            .iter()
            .filter(|(_, entry)| {
                entry.record.device_id.as_ref() == Some(device_id)
                    && entry.record.operation_id == *operation_id
            })
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(IdempotencyAuthorityError::WrongClaimScope);
        }
        self.reconcile_entry(&mut inner, &matches[0], handle, authority_observed_at)
    }

    pub fn recovery_claims(&self) -> Vec<(DeviceId, SessionId, FenceEpoch)> {
        self.recovery_bindings()
            .into_iter()
            .map(|binding| (binding.device_id, binding.session_id, binding.fence_epoch))
            .collect()
    }

    /// Durable recovery identity for backend cleanup only. Claim ID and epoch
    /// come from the retained lease; no session or authority is reconstructed.
    pub fn recovery_bindings(&self) -> Vec<super::runtime::RecoveryBinding> {
        let inner = self.inner.lock().unwrap();
        inner
            .claims
            .iter()
            .map(|(device_id, claim)| super::runtime::RecoveryBinding {
                device_id: device_id.clone(),
                session_id: claim.session_id.clone(),
                claim_id: claim.lease.scope.claim_id.clone(),
                claim_epoch: claim.lease.scope.claim_epoch,
                fence_epoch: claim.fence_epoch,
            })
            .collect()
    }

    pub fn operation_keys(
        &self,
        device_id: &DeviceId,
        operation_id: &OperationId,
    ) -> Vec<LedgerKey> {
        let inner = self.inner.lock().unwrap();
        inner
            .ledger
            .as_ref()
            .into_iter()
            .flat_map(|ledger| ledger.entries.iter())
            .filter(|(_, entry)| {
                entry.record.device_id.as_ref() == Some(device_id)
                    && entry.record.operation_id == *operation_id
            })
            .map(|(key, _)| key.clone())
            .collect()
    }
}

pub fn canonical_hash(envelope: &ActionEnvelope) -> Result<CanonicalRequestHash, ProtocolError> {
    let bytes = mgo_protocol::phase1::canonical::canonical_action_bytes(envelope)
        .map_err(|_| ProtocolError::new(ErrorCode::InvalidRequest))?;
    Ok(CanonicalRequestHash::from_bytes(sha256(&bytes)))
}

/// Human requests do not carry an `ActionEnvelope`, so project their canonical
/// action, actor, target scope, and caller-supplied idempotency key into the same
/// WP1 canonical byte format. Operation/session/claim/fence/routing identity and
/// absolute deadlines remain excluded by the canonical encoder.
pub fn canonical_human_hash(
    request: &HumanActionRequest,
    session: &DeviceSession,
    lease: &ClaimLease,
    authority_scope: &AuthorityScope,
    operation_id: &OperationId,
    idempotency_key: &IdempotencyKey,
) -> Result<CanonicalRequestHash, ProtocolError> {
    let envelope = ActionEnvelope {
        operation_id: operation_id.clone(),
        device_id: session.device_id.clone(),
        authority_scope: authority_scope.clone(),
        target_id: authority_scope.target_id.clone(),
        surface_id: authority_scope.surface_id.clone(),
        session_id: session.session_id.clone(),
        claim_id: lease.scope.claim_id.clone(),
        claim_epoch: lease.scope.claim_epoch,
        fence_epoch: session.fence_epoch,
        actor: request.actor.clone(),
        action: request.action.clone(),
        preconditions: Vec::new(),
        wait_predicate: None,
        postconditions: Vec::new(),
        held_inputs: Vec::new(),
        deadline: mgo_core::phase1::action::Deadline {
            clock_id: session.daemon_boot_id.clone(),
            millis: MonotonicMillis(1),
        },
        timeout_ms: 1,
        idempotency_key: Some(idempotency_key.clone()),
        request_id: RequestId::new("human-canonical-request")
            .map_err(|_| ProtocolError::new(ErrorCode::InvalidRequest))?,
        correlation_id: CorrelationId::new("human-canonical-correlation")
            .map_err(|_| ProtocolError::new(ErrorCode::InvalidRequest))?,
        cancellation_token: None,
    };
    canonical_hash(&envelope)
}

/// Small standard-library SHA-256 implementation. WP1 fixes the algorithm and
/// representation but does not select a daemon crypto dependency. Keeping the
/// primitive local avoids a root manifest/lockfile edit in WP3.
pub fn sha256(input: &[u8]) -> [u8; 32] {
    let mut state = SHA256_INITIAL;
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(input.len() + 72);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    let (chunks, remainder) = padded.as_chunks::<64>();
    debug_assert!(remainder.is_empty());
    for chunk in chunks {
        let mut schedule = [0u32; 64];
        let (words, remainder) = chunk.as_chunks::<4>();
        debug_assert!(remainder.is_empty());
        for (index, word) in words.iter().enumerate() {
            schedule[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = schedule[index - 15].rotate_right(7)
                ^ schedule[index - 15].rotate_right(18)
                ^ (schedule[index - 15] >> 3);
            let s1 = schedule[index - 2].rotate_right(17)
                ^ schedule[index - 2].rotate_right(19)
                ^ (schedule[index - 2] >> 10);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let sum1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choose = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(sum1)
                .wrapping_add(choose)
                .wrapping_add(SHA256_K[index])
                .wrapping_add(schedule[index]);
            let sum0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = sum0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut output = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        output[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn sha256_source_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
