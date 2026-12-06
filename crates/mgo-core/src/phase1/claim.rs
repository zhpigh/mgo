use serde::{Deserialize, Serialize};

use crate::phase1::{
    capability::EvidenceReference,
    error::{ContractError, ErrorCode, OwnerClass, ProtocolError},
    identity::{
        ClaimEpoch, ClaimId, DaemonInstanceId, DeviceId, MonotonicMillis, OsSessionId, OsUserId,
        TransportGeneration,
    },
};

pub const DEFAULT_CLAIM_HEARTBEAT_MS: u64 = 5_000;
pub const DEFAULT_CLAIM_EXPIRY_MS: u64 = 15_000;
pub const DEFAULT_CLAIM_SAFETY_MARGIN_MS: u64 = 2_000;

/// Exact host-scoped claim scope. A claim epoch change always creates a new
/// authority epoch even when the claim ID is retained for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimScope {
    pub device_id: DeviceId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub daemon_instance_id: DaemonInstanceId,
    pub os_user_id: OsUserId,
    pub os_session_id: OsSessionId,
    pub transport_generation: TransportGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ClaimState {
    Reserved,
    Granted,
    Revoked,
    Expired,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimLease {
    pub scope: ClaimScope,
    pub state: ClaimState,
    pub issued_at: MonotonicMillis,
    pub expires_at: MonotonicMillis,
    pub heartbeat_interval_ms: u64,
    pub safety_margin_ms: u64,
    pub backend_exclusivity: Option<EvidenceReference>,
}

impl ClaimLease {
    pub fn dispatch_safe_until(&self) -> Result<MonotonicMillis, ContractError> {
        self.expires_at
            .0
            .checked_sub(self.safety_margin_ms)
            .map(MonotonicMillis)
            .ok_or(ContractError::InvalidScope)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the granted claim is the authoritative payload; boxing would change the public domain API without changing wire semantics"
)]
pub enum ClaimDecision {
    Granted { claim: ClaimLease },
    Denied { owner_class: OwnerClass },
    Uncertain { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ClaimLostReason {
    Revoked,
    Expired,
    HeartbeatLost,
    AuthorityUnavailable,
    IdentityMismatch,
    BackendExclusivityLost,
    UncertainOwner,
    TransportGenerationChanged,
}

/// Capability-like handle created only by an authenticated local transport.
///
/// The claim authority verifies the out-of-band authentication proof. Possessing
/// this Rust value is not itself proof; no constructor accepts caller-supplied
/// credentials or raw filesystem paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedClaimHandle {
    scope: ClaimScope,
}

impl AuthenticatedClaimHandle {
    pub fn from_authenticated_transport(scope: ClaimScope) -> Self {
        Self { scope }
    }

    pub const fn scope(&self) -> &ClaimScope {
        &self.scope
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimValidationError {
    StaleScope,
    NotGranted,
    Expired,
    SafetyMarginReached,
    BackendExclusivityMissing,
    OwnershipUncertain,
}

impl From<ClaimValidationError> for ErrorCode {
    fn from(error: ClaimValidationError) -> Self {
        match error {
            ClaimValidationError::StaleScope => Self::StaleClaim,
            ClaimValidationError::NotGranted => Self::StaleClaim,
            ClaimValidationError::Expired => Self::StaleClaim,
            ClaimValidationError::SafetyMarginReached
            | ClaimValidationError::OwnershipUncertain => Self::OwnershipUncertain,
            ClaimValidationError::BackendExclusivityMissing => Self::OwnershipUncertain,
        }
    }
}

impl From<ClaimValidationError> for ProtocolError {
    fn from(error: ClaimValidationError) -> Self {
        Self::new(error.into())
    }
}

/// Validate the exact current claim before any session, queue, or dispatch use.
pub fn validate_claim(
    claim: &ClaimLease,
    expected_scope: &ClaimScope,
    now: MonotonicMillis,
) -> Result<(), ClaimValidationError> {
    if &claim.scope != expected_scope {
        return Err(ClaimValidationError::StaleScope);
    }
    match claim.state {
        ClaimState::Granted => {}
        ClaimState::Uncertain => return Err(ClaimValidationError::OwnershipUncertain),
        ClaimState::Reserved => return Err(ClaimValidationError::NotGranted),
        ClaimState::Revoked | ClaimState::Expired => return Err(ClaimValidationError::NotGranted),
    }
    if claim.heartbeat_interval_ms == 0
        || claim.safety_margin_ms == 0
        || claim.expires_at <= claim.issued_at
        || now < claim.issued_at
    {
        return Err(ClaimValidationError::NotGranted);
    }
    let dispatch_safe_until = claim
        .dispatch_safe_until()
        .map_err(|_| ClaimValidationError::NotGranted)?;
    if now >= claim.expires_at {
        return Err(ClaimValidationError::Expired);
    }
    if now >= dispatch_safe_until {
        return Err(ClaimValidationError::SafetyMarginReached);
    }
    if claim.backend_exclusivity.is_none() {
        return Err(ClaimValidationError::BackendExclusivityMissing);
    }
    Ok(())
}
