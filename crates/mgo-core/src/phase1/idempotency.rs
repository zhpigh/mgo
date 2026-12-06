use serde::{Deserialize, Deserializer, Serialize};

use crate::phase1::{
    action::{DispatchAcceptance, DispatchReceipt},
    capability::Sha256,
    claim::{AuthenticatedClaimHandle, ClaimScope},
    domain::AuthorityScope,
    error::{ContractError, ErrorCode, ProtocolError},
    identity::{
        ActorId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, IdempotencyKey, OperationId,
        SessionGeneration, SessionId, TargetId, TimestampMs,
    },
    result::OperationResult,
    target::TargetOperationResult,
};

pub const DEFAULT_MINIMUM_RETENTION_MS: u64 = 86_400_000;

/// Bounded retention policy owned and enforced by the Device Claim Authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IdempotencyRetention {
    pub policy_version: u32,
    pub minimum_retention_ms: u64,
    pub maximum_retention_ms: u64,
}

impl<'de> Deserialize<'de> for IdempotencyRetention {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Representation {
            policy_version: u32,
            minimum_retention_ms: u64,
            maximum_retention_ms: u64,
        }
        let representation = Representation::deserialize(deserializer)?;
        Self::new(
            representation.policy_version,
            representation.minimum_retention_ms,
            representation.maximum_retention_ms,
        )
        .map_err(|error| serde::de::Error::custom(error.to_string()))
    }
}

impl IdempotencyRetention {
    pub fn new(
        policy_version: u32,
        minimum_retention_ms: u64,
        maximum_retention_ms: u64,
    ) -> Result<Self, ProtocolError> {
        if policy_version == 0
            || minimum_retention_ms < DEFAULT_MINIMUM_RETENTION_MS
            || maximum_retention_ms < minimum_retention_ms
        {
            return Err(ProtocolError::new(ErrorCode::InvalidRequest));
        }
        Ok(Self {
            policy_version,
            minimum_retention_ms,
            maximum_retention_ms,
        })
    }

    pub const DEFAULT: Self = Self {
        policy_version: 1,
        minimum_retention_ms: DEFAULT_MINIMUM_RETENTION_MS,
        maximum_retention_ms: DEFAULT_MINIMUM_RETENTION_MS,
    };
}

/// SHA-256 of the canonical action request bytes defined by mgo-protocol.
/// Wire representation is the same 64-character lowercase hex as [`Sha256`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CanonicalRequestHash(Sha256);

impl From<Sha256> for CanonicalRequestHash {
    fn from(hash: Sha256) -> Self {
        Self(hash)
    }
}

impl CanonicalRequestHash {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Sha256::from_bytes(bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }

    pub fn from_hex(value: &str) -> Result<Self, String> {
        Sha256::from_hex(value).map(Self)
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DispatchIntent {
    NotRecorded,
    Recorded,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum IdempotencyRecordState {
    InProgress,
    Terminal,
}

/// Immutable authenticated scope captured at first admission and retained with
/// the durable key for crash recovery and successor-authority reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalOperationScope {
    pub authority: AuthorityScope,
    pub actor_id: ActorId,
    /// Required only for connected-phone targets; never invented for app surfaces.
    pub claim_scope: Option<ClaimScope>,
    pub claim_id: ClaimId,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
}

impl OriginalOperationScope {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority.validate()?;
        if self.session_generation.get() == 0
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || (self.authority.device_id.is_none() && self.claim_scope.is_some())
            || self.authority.origin_peer_id.is_some()
                != self.authority.remote_session_generation.is_some()
            || self
                .authority
                .remote_session_generation
                .is_some_and(|generation| generation != self.session_generation)
            || self.claim_scope.is_some() != self.authority.device_id.is_some()
            || self.claim_scope.as_ref().is_some_and(|claim| {
                self.authority.device_id.as_ref() != Some(&claim.device_id)
                    || claim.claim_id != self.claim_id
                    || claim.claim_epoch != self.claim_epoch
            })
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Durable idempotency identity `(authority_scope, target_id, actor_id, key)`.
///
/// The complete original authority scope, including remote session generation,
/// remains immutable in [`OriginalOperationScope`]. Remote session generation is
/// normalized out of this lookup identity because reconnect must resolve the same
/// retained operation; pairing and authenticated principal context remain scoped.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IdempotencyKeyScope {
    authority_scope: AuthorityScope,
    target_id: TargetId,
    actor_id: ActorId,
    idempotency_key: IdempotencyKey,
}

impl<'de> Deserialize<'de> for IdempotencyKeyScope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Representation {
            authority_scope: AuthorityScope,
            target_id: TargetId,
            actor_id: ActorId,
            idempotency_key: IdempotencyKey,
        }
        let value = Representation::deserialize(deserializer)?;
        Self::new(
            value.authority_scope,
            value.target_id,
            value.actor_id,
            value.idempotency_key,
        )
        .map_err(|error| serde::de::Error::custom(error.to_string()))
    }
}

impl IdempotencyKeyScope {
    pub fn new(
        authority_scope: AuthorityScope,
        target_id: TargetId,
        actor_id: ActorId,
        idempotency_key: IdempotencyKey,
    ) -> Result<Self, ContractError> {
        authority_scope.validate()?;
        if authority_scope.target_id != target_id {
            return Err(ContractError::InvalidScope);
        }
        let mut authority_scope = authority_scope;
        authority_scope.remote_session_generation = None;
        Ok(Self {
            authority_scope,
            target_id,
            actor_id,
            idempotency_key,
        })
    }

    pub const fn authority_scope(&self) -> &AuthorityScope {
        &self.authority_scope
    }

    pub const fn target_id(&self) -> &TargetId {
        &self.target_id
    }

    pub const fn actor_id(&self) -> &ActorId {
        &self.actor_id
    }

    pub const fn idempotency_key(&self) -> &IdempotencyKey {
        &self.idempotency_key
    }
}

/// Redacted authority-side operation record returned to the claim holder.
/// Raw action parameters and sensitive payloads are never returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdempotencyRecord {
    /// Present only when the target kind is a connected phone.
    pub device_id: Option<DeviceId>,
    pub actor_id: ActorId,
    pub original_scope: OriginalOperationScope,
    pub idempotency_key: IdempotencyKey,
    pub canonical_hash: CanonicalRequestHash,
    pub operation_id: OperationId,
    pub state: IdempotencyRecordState,
    pub accepted_at: TimestampMs,
    pub dispatch_intent: DispatchIntent,
    pub backend_receipt: Option<DispatchReceipt>,
    /// Legacy connected-phone result projection.
    pub terminal_result: Option<OperationResult>,
    /// Target-general result projection, with no synthetic device identity.
    pub target_terminal_result: Option<TargetOperationResult>,
}

impl IdempotencyRecord {
    pub fn key_scope(&self) -> Result<IdempotencyKeyScope, ContractError> {
        IdempotencyKeyScope::new(
            self.original_scope.authority.clone(),
            self.original_scope.authority.target_id.clone(),
            self.actor_id.clone(),
            self.idempotency_key.clone(),
        )
    }

    /// Reject internally inconsistent authority records before they can be
    /// returned to a claim holder or used to suppress a retry.
    pub fn validate(&self) -> Result<(), ContractError> {
        self.key_scope()?;
        self.original_scope.validate()?;
        if self.device_id != self.original_scope.authority.device_id
            || self.original_scope.actor_id != self.actor_id
        {
            return Err(ContractError::InvalidScope);
        }
        match (
            &self.state,
            &self.terminal_result,
            &self.target_terminal_result,
        ) {
            (IdempotencyRecordState::InProgress, None, None) => {}
            (IdempotencyRecordState::Terminal, Some(result), None) => {
                result.validate()?;
                if self.device_id.is_none()
                    || result.device_id != self.device_id.clone().unwrap()
                    || result.operation_id != self.operation_id
                    || result.actor_id != self.actor_id
                    || result.session_id != self.original_scope.session_id
                    || result.claim_id != self.original_scope.claim_id
                    || result.claim_epoch != self.original_scope.claim_epoch
                    || result.fence_epoch != self.original_scope.fence_epoch
                    || result.accepted_at != self.accepted_at
                {
                    return Err(ContractError::InvalidRequest);
                }
            }
            (IdempotencyRecordState::Terminal, None, Some(result)) => {
                result.validate()?;
                if result.operation_id != self.operation_id
                    || result.authority_scope != self.original_scope.authority
                    || result.actor_id != self.actor_id
                    || result.session_id != self.original_scope.session_id
                    || result.claim_id != self.original_scope.claim_id
                    || result.claim_epoch != self.original_scope.claim_epoch
                    || result.fence_epoch != self.original_scope.fence_epoch
                    || result.accepted_at != self.accepted_at
                {
                    return Err(ContractError::InvalidRequest);
                }
            }
            _ => return Err(ContractError::InvalidRequest),
        }
        if self.backend_receipt.is_some() && self.dispatch_intent != DispatchIntent::Recorded {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(receipt) = &self.backend_receipt {
            if receipt
                .accepted_at
                .is_some_and(|accepted| accepted < self.accepted_at)
                || receipt.observed_at < self.accepted_at
            {
                return Err(ContractError::InvalidRequest);
            }
            if let Some(result) = &self.terminal_result {
                receipt.validate_against_result(result)?;
            }
            if let Some(result) = &self.target_terminal_result {
                let consistent = match receipt.acceptance {
                    DispatchAcceptance::Accepted => {
                        result.was_dispatched == crate::phase1::result::WasDispatched::True
                    }
                    DispatchAcceptance::NotAccepted => {
                        result.was_dispatched != crate::phase1::result::WasDispatched::True
                    }
                    DispatchAcceptance::Unknown => true,
                };
                if !consistent {
                    return Err(ContractError::InvalidResultTransition);
                }
            }
        }
        Ok(())
    }
}

/// Current validity is independent of the retained result. A terminal result can
/// remain true while every lease/session/fence from its original dispatch is stale.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentValidity {
    pub claim_current: bool,
    pub session_current: bool,
    pub lease_valid: bool,
    pub reconciled_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdempotencyReservationRequest {
    pub device_id: Option<DeviceId>,
    pub actor_id: ActorId,
    pub original_scope: OriginalOperationScope,
    pub idempotency_key: IdempotencyKey,
    pub canonical_hash: CanonicalRequestHash,
    pub operation_id: OperationId,
    pub requested_at: TimestampMs,
}

impl IdempotencyReservationRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.original_scope.validate()?;
        if self.original_scope.actor_id != self.actor_id
            || self.device_id != self.original_scope.authority.device_id
        {
            return Err(ContractError::InvalidScope);
        }
        self.key_scope().map(|_| ())
    }

    pub fn key_scope(&self) -> Result<IdempotencyKeyScope, ContractError> {
        IdempotencyKeyScope::new(
            self.original_scope.authority.clone(),
            self.original_scope.authority.target_id.clone(),
            self.actor_id.clone(),
            self.idempotency_key.clone(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum IdempotencyReserveOutcome {
    Reserved {
        record: IdempotencyRecord,
    },
    DuplicateInProgress {
        record: IdempotencyRecord,
    },
    DuplicateTerminal {
        result: OperationResult,
        validity: CurrentValidity,
    },
    Conflict {
        stored_hash: CanonicalRequestHash,
        supplied_hash: CanonicalRequestHash,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "retained authority records are returned by value as the public contract; boxing would add indirection without a wire benefit"
)]
pub enum IdempotencyLookupOutcome {
    NotFound,
    InProgress {
        record: IdempotencyRecord,
    },
    Terminal {
        result: OperationResult,
        validity: CurrentValidity,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the reconciled result is returned by value as the public contract; boxing would add indirection without a wire benefit"
)]
pub enum IdempotencyReconcileOutcome {
    Unchanged,
    MarkedUnknown { result: OperationResult },
    Conflict,
}

/// Target-general reserve outcome. Terminal duplicates return the durable record
/// rather than forcing a connected-phone `OperationResult` projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetIdempotencyReserveOutcome {
    Reserved {
        record: IdempotencyRecord,
    },
    DuplicateInProgress {
        record: IdempotencyRecord,
    },
    DuplicateTerminal {
        record: IdempotencyRecord,
        validity: CurrentValidity,
    },
    Conflict {
        stored_hash: CanonicalRequestHash,
        supplied_hash: CanonicalRequestHash,
    },
}

/// Target-general lookup outcome for desktop-app and phone-app-surface targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "retained authority records are returned by value as the public contract"
)]
pub enum TargetIdempotencyLookupOutcome {
    NotFound,
    InProgress {
        record: IdempotencyRecord,
    },
    Terminal {
        record: IdempotencyRecord,
        validity: CurrentValidity,
    },
}

/// Target-general reconciliation outcome. A record is returned so callers retain
/// both target-general and legacy result evidence without inventing device IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the reconciled record is returned by value as the public contract"
)]
pub enum TargetIdempotencyReconcileOutcome {
    Unchanged,
    MarkedUnknown { record: IdempotencyRecord },
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum IdempotencyAuthorityError {
    Unauthenticated,
    WrongClaimScope,
    Unavailable,
    Corrupt,
    Full,
    Timeout,
    Internal,
}

impl From<IdempotencyAuthorityError> for ErrorCode {
    fn from(error: IdempotencyAuthorityError) -> Self {
        match error {
            IdempotencyAuthorityError::Unauthenticated
            | IdempotencyAuthorityError::WrongClaimScope => Self::PermissionDenied,
            IdempotencyAuthorityError::Unavailable | IdempotencyAuthorityError::Timeout => {
                Self::LedgerUnavailable
            }
            IdempotencyAuthorityError::Corrupt => Self::LedgerCorrupt,
            IdempotencyAuthorityError::Full => Self::LedgerUnavailable,
            IdempotencyAuthorityError::Internal => Self::InternalError,
        }
    }
}

impl From<IdempotencyAuthorityError> for ProtocolError {
    fn from(error: IdempotencyAuthorityError) -> Self {
        Self::new(error.into())
    }
}

/// Authenticated claim-scoped interface used by `mgo-core`.
///
/// The Host Claim Authority is the sole durable ledger/retention owner for
/// host-mediated targets; the Phone Resident Authority is the analogous owner for
/// phone-resident targets. Keys use the generalized durable tuple and are
/// independent of session, claim, boot, reconnect, and lease generations. This
/// trait intentionally exposes no filesystem path, raw action payload, eviction,
/// cross-actor lookup, or in-memory fallback operation.
pub trait ClaimScopedIdempotencyAuthority: Send + Sync {
    fn reserve(
        &self,
        claim: &AuthenticatedClaimHandle,
        request: &IdempotencyReservationRequest,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReserveOutcome, IdempotencyAuthorityError>;

    fn record_dispatch_intent(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn record_backend_receipt(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        receipt: DispatchReceipt,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn complete(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        result: OperationResult,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn lookup(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyLookupOutcome, IdempotencyAuthorityError>;

    fn reconcile(
        &self,
        claim: &AuthenticatedClaimHandle,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<IdempotencyReconcileOutcome, IdempotencyAuthorityError>;
}

/// Target/authority-scoped durable ledger port. Implementations must partition
/// storage by the complete normalized key scope; a phone claim is not a universal
/// identity and is not required for desktop-app or phone-app-surface targets.
/// Authentication is supplied by the owning runtime before entering this port.
pub trait AuthorityScopedIdempotencyAuthority: Send + Sync {
    fn reserve(
        &self,
        request: &IdempotencyReservationRequest,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyReserveOutcome, IdempotencyAuthorityError>;

    fn record_dispatch_intent(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn record_backend_receipt(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        receipt: DispatchReceipt,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn complete(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        result: crate::phase1::target::TargetOperationResult,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError>;

    fn lookup(
        &self,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyLookupOutcome, IdempotencyAuthorityError>;

    fn reconcile(
        &self,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyReconcileOutcome, IdempotencyAuthorityError>;
}

/// Validate that an authenticated handle is for the exact claim scope before
/// issuing any ledger operation.
pub fn validate_claim_handle(
    handle: &AuthenticatedClaimHandle,
    expected: &ClaimScope,
) -> Result<(), IdempotencyAuthorityError> {
    if handle.scope() == expected {
        Ok(())
    } else {
        Err(IdempotencyAuthorityError::WrongClaimScope)
    }
}
