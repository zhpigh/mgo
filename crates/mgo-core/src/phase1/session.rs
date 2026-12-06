use serde::{Deserialize, Serialize};

use crate::phase1::{
    capability::CapabilitySnapshot,
    claim::{ClaimLease, validate_claim},
    error::{ContractError, ErrorCode, ProtocolError},
    identity::{
        ActorId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, LeaseId,
        MonotonicMillis, SessionGeneration, SessionId, TimestampMs,
    },
    version::ProtocolVersion,
};

pub const MAX_LEASE_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceSessionState {
    Starting,
    Ready,
    Degraded,
    Fenced,
    Recovering,
    Closed,
}

/// Authoritative per-device control epoch. It exists only while its exact host
/// claim and backend-exclusive handle remain current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSession {
    pub session_id: SessionId,
    pub device_id: DeviceId,
    pub daemon_boot_id: BootId,
    pub backend_instance_id: BackendInstanceId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub session_generation: SessionGeneration,
    pub protocol_version: ProtocolVersion,
    pub capabilities: CapabilitySnapshot,
    pub fence_epoch: FenceEpoch,
    pub created_at: TimestampMs,
    pub last_seen_at: TimestampMs,
    pub state: DeviceSessionState,
}

impl DeviceSession {
    /// Validate the complete wire snapshot without live claim state. Runtime
    /// claim/session/fence checks still use [`validate_session`] at admission.
    pub fn validate(&self) -> Result<(), ContractError> {
        self.capabilities.validate()?;
        if self.session_generation.get() == 0
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || self.protocol_version != ProtocolVersion::CURRENT
            || self.capabilities.device_id != self.device_id
            || self.capabilities.session_id != self.session_id
            || self.created_at > self.last_seen_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionValidationError {
    StaleClaim,
    StaleSession,
    ClaimUncertain,
    SessionClosed,
}

impl From<SessionValidationError> for ErrorCode {
    fn from(error: SessionValidationError) -> Self {
        match error {
            SessionValidationError::StaleClaim => Self::StaleClaim,
            SessionValidationError::StaleSession => Self::StaleSession,
            SessionValidationError::ClaimUncertain => Self::OwnershipUncertain,
            SessionValidationError::SessionClosed => Self::StaleSession,
        }
    }
}

impl From<SessionValidationError> for ProtocolError {
    fn from(error: SessionValidationError) -> Self {
        Self::new(error.into())
    }
}

pub fn validate_session(
    session: &DeviceSession,
    claim: &ClaimLease,
    now: MonotonicMillis,
) -> Result<(), SessionValidationError> {
    if session.device_id != claim.scope.device_id
        || session.claim_id != claim.scope.claim_id
        || session.claim_epoch != claim.scope.claim_epoch
    {
        return Err(SessionValidationError::StaleClaim);
    }
    if session.capabilities.device_id != session.device_id
        || session.capabilities.session_id != session.session_id
    {
        return Err(SessionValidationError::StaleSession);
    }
    validate_claim(claim, &claim.scope, now).map_err(|error| match error {
        crate::phase1::claim::ClaimValidationError::StaleScope => {
            SessionValidationError::StaleClaim
        }
        crate::phase1::claim::ClaimValidationError::OwnershipUncertain
        | crate::phase1::claim::ClaimValidationError::SafetyMarginReached
        | crate::phase1::claim::ClaimValidationError::BackendExclusivityMissing => {
            SessionValidationError::ClaimUncertain
        }
        crate::phase1::claim::ClaimValidationError::NotGranted
        | crate::phase1::claim::ClaimValidationError::Expired => SessionValidationError::StaleClaim,
    })?;
    match session.state {
        DeviceSessionState::Ready | DeviceSessionState::Degraded => Ok(()),
        DeviceSessionState::Starting
        | DeviceSessionState::Fenced
        | DeviceSessionState::Recovering
        | DeviceSessionState::Closed => Err(SessionValidationError::SessionClosed),
    }
}

/// Lease key = (device_id, session_id, lease_id, actor_id, fence_epoch).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseKey {
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub lease_id: LeaseId,
    pub actor_id: ActorId,
    pub fence_epoch: FenceEpoch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LeaseState {
    Active,
    Released,
    Expired,
    Fenced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lease {
    pub key: LeaseKey,
    pub issued_at: MonotonicMillis,
    pub expires_at: MonotonicMillis,
    pub state: LeaseState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeasePolicy {
    pub maximum_ttl_ms: u64,
}

impl Default for LeasePolicy {
    fn default() -> Self {
        Self {
            maximum_ttl_ms: MAX_LEASE_TTL_MS,
        }
    }
}

impl LeaseKey {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.fence_epoch.get() == 0 {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

impl Lease {
    /// Validate a self-contained wire snapshot. Live actor/session/fence and
    /// expiry checks still use [`validate_lease`] at daemon admission.
    pub fn validate(&self) -> Result<(), ContractError> {
        self.key.validate()?;
        if self.expires_at <= self.issued_at
            || self.expires_at.0 - self.issued_at.0 > MAX_LEASE_TTL_MS
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseValidationError {
    StaleSession,
    StaleFence,
    Expired,
    Inactive,
    ActorMismatch,
}

impl From<LeaseValidationError> for ErrorCode {
    fn from(error: LeaseValidationError) -> Self {
        match error {
            LeaseValidationError::StaleSession => Self::StaleSession,
            LeaseValidationError::StaleFence => Self::StaleFence,
            LeaseValidationError::Expired => Self::LeaseExpired,
            LeaseValidationError::Inactive => Self::InvalidLease,
            LeaseValidationError::ActorMismatch => Self::ActorMismatch,
        }
    }
}

impl From<LeaseValidationError> for ProtocolError {
    fn from(error: LeaseValidationError) -> Self {
        Self::new(error.into())
    }
}

pub fn validate_lease(
    lease: &Lease,
    session: &DeviceSession,
    actor_id: &ActorId,
    now: MonotonicMillis,
) -> Result<(), LeaseValidationError> {
    if lease.key.device_id != session.device_id || lease.key.session_id != session.session_id {
        return Err(LeaseValidationError::StaleSession);
    }
    if lease.key.fence_epoch != session.fence_epoch {
        return Err(LeaseValidationError::StaleFence);
    }
    if lease.key.actor_id != *actor_id {
        return Err(LeaseValidationError::ActorMismatch);
    }
    if lease.state != LeaseState::Active {
        return Err(LeaseValidationError::Inactive);
    }
    if lease.expires_at <= lease.issued_at
        || lease.expires_at.0 - lease.issued_at.0 > MAX_LEASE_TTL_MS
        || now < lease.issued_at
    {
        return Err(LeaseValidationError::Inactive);
    }
    if now >= lease.expires_at {
        return Err(LeaseValidationError::Expired);
    }
    Ok(())
}

/// Checked helper used by the daemon when it advances a fence. The caller must
/// durably record the fence transition before acknowledging it.
pub fn advance_fence(current: FenceEpoch) -> Result<FenceEpoch, ContractError> {
    current.next()
}
