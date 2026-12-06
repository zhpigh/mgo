use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::phase1::identity::{DeviceId, OperationId, SessionId};

/// Closed Phase 1 wire error taxonomy. Adding a variant is a protocol-major
/// compatibility change unless the variant is explicitly additive by policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ErrorCode {
    InvalidRequest,
    UnknownDevice,
    DeviceClaimed,
    OwnershipUncertain,
    StaleClaim,
    StaleSession,
    StaleFence,
    InvalidLease,
    LeaseExpired,
    ActorMismatch,
    HumanCredentialInvalid,
    HumanCredentialReplayed,
    HumanCredentialWrongScope,
    HumanActionNotAuthorized,
    BrokerUnavailable,
    IdempotencyConflict,
    IdempotencyUnavailable,
    LedgerUnavailable,
    LedgerCorrupt,
    AuditUnavailable,
    FenceJournalUnavailable,
    StaleReference,
    TreeInvalidated,
    UnsupportedCapability,
    CapabilityUnavailable,
    PermissionDenied,
    DeadlineExceeded,
    CancellationUnsupported,
    ProtocolVersionIncompatible,
    ProtocolVersionMismatch,
    BackendError,
    BackendDisconnected,
    BackendTimeout,
    OutcomeUnknown,
    TransferIncomplete,
    TransferRejected,
    AuthorityTransferred,
    InternalError,
}

impl ErrorCode {
    pub const ALL: [Self; 38] = [
        Self::InvalidRequest,
        Self::UnknownDevice,
        Self::DeviceClaimed,
        Self::OwnershipUncertain,
        Self::StaleClaim,
        Self::StaleSession,
        Self::StaleFence,
        Self::InvalidLease,
        Self::LeaseExpired,
        Self::ActorMismatch,
        Self::HumanCredentialInvalid,
        Self::HumanCredentialReplayed,
        Self::HumanCredentialWrongScope,
        Self::HumanActionNotAuthorized,
        Self::BrokerUnavailable,
        Self::IdempotencyConflict,
        Self::IdempotencyUnavailable,
        Self::LedgerUnavailable,
        Self::LedgerCorrupt,
        Self::AuditUnavailable,
        Self::FenceJournalUnavailable,
        Self::StaleReference,
        Self::TreeInvalidated,
        Self::UnsupportedCapability,
        Self::CapabilityUnavailable,
        Self::PermissionDenied,
        Self::DeadlineExceeded,
        Self::CancellationUnsupported,
        Self::ProtocolVersionIncompatible,
        Self::ProtocolVersionMismatch,
        Self::BackendError,
        Self::BackendDisconnected,
        Self::BackendTimeout,
        Self::OutcomeUnknown,
        Self::TransferIncomplete,
        Self::TransferRejected,
        Self::AuthorityTransferred,
        Self::InternalError,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::UnknownDevice => "unknown_device",
            Self::DeviceClaimed => "device_claimed",
            Self::OwnershipUncertain => "ownership_uncertain",
            Self::StaleClaim => "stale_claim",
            Self::StaleSession => "stale_session",
            Self::StaleFence => "stale_fence",
            Self::InvalidLease => "invalid_lease",
            Self::LeaseExpired => "lease_expired",
            Self::ActorMismatch => "actor_mismatch",
            Self::HumanCredentialInvalid => "human_credential_invalid",
            Self::HumanCredentialReplayed => "human_credential_replayed",
            Self::HumanCredentialWrongScope => "human_credential_wrong_scope",
            Self::HumanActionNotAuthorized => "human_action_not_authorized",
            Self::BrokerUnavailable => "broker_unavailable",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::IdempotencyUnavailable => "idempotency_unavailable",
            Self::LedgerUnavailable => "ledger_unavailable",
            Self::LedgerCorrupt => "ledger_corrupt",
            Self::AuditUnavailable => "audit_unavailable",
            Self::FenceJournalUnavailable => "fence_journal_unavailable",
            Self::StaleReference => "stale_reference",
            Self::TreeInvalidated => "tree_invalidated",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::CapabilityUnavailable => "capability_unavailable",
            Self::PermissionDenied => "permission_denied",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::CancellationUnsupported => "cancellation_unsupported",
            Self::ProtocolVersionIncompatible => "protocol_version_incompatible",
            Self::ProtocolVersionMismatch => "protocol_version_mismatch",
            Self::BackendError => "backend_error",
            Self::BackendDisconnected => "backend_disconnected",
            Self::BackendTimeout => "backend_timeout",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::TransferIncomplete => "transfer_incomplete",
            Self::TransferRejected => "transfer_rejected",
            Self::AuthorityTransferred => "authority_transferred",
            Self::InternalError => "internal_error",
        }
    }

    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidRequest => "The request does not satisfy the closed wire schema.",
            Self::UnknownDevice => "The device is unknown to this daemon.",
            Self::DeviceClaimed => "Another live claim owns the device.",
            Self::OwnershipUncertain => "Device ownership is uncertain; control is fenced.",
            Self::StaleClaim => "The claim or claim epoch is stale.",
            Self::StaleSession => "The session or session generation is stale.",
            Self::StaleFence => "The fence epoch is stale.",
            Self::InvalidLease => "The lease is missing, expired, or fenced.",
            Self::LeaseExpired => "The lease expiry has passed.",
            Self::ActorMismatch => "The authenticated actor does not match the lease.",
            Self::HumanCredentialInvalid => "The human takeover credential is invalid.",
            Self::HumanCredentialReplayed => "The human takeover credential was already consumed.",
            Self::HumanCredentialWrongScope => {
                "The human takeover credential is bound to another scope."
            }
            Self::HumanActionNotAuthorized => "Human action authority was not granted.",
            Self::BrokerUnavailable => "The Human Control Broker is unavailable.",
            Self::IdempotencyConflict => {
                "The idempotency key was reused with a different canonical request."
            }
            Self::IdempotencyUnavailable => "The idempotency authority is unavailable.",
            Self::LedgerUnavailable => "The durable idempotency ledger is unavailable.",
            Self::LedgerCorrupt => "The durable idempotency ledger is corrupt.",
            Self::AuditUnavailable => "The authoritative audit sink is unavailable.",
            Self::FenceJournalUnavailable => "The crash-durable fence journal is unavailable.",
            Self::StaleReference => "The UI-node reference is stale or out of scope.",
            Self::TreeInvalidated => "The UI-tree cache was invalidated.",
            Self::UnsupportedCapability => "The capability is not supported.",
            Self::CapabilityUnavailable => "The capability is currently unavailable.",
            Self::PermissionDenied => "A required permission is denied or revoked.",
            Self::DeadlineExceeded => "The admission or dispatch deadline has passed.",
            Self::CancellationUnsupported => {
                "The backend does not support the requested cancellation."
            }
            Self::ProtocolVersionIncompatible => "No compatible protocol version exists.",
            Self::ProtocolVersionMismatch => {
                "The envelope version does not match the negotiated version."
            }
            Self::BackendError => "The backend rejected or failed the operation.",
            Self::BackendDisconnected => "The backend disconnected.",
            Self::BackendTimeout => "The backend timed out.",
            Self::OutcomeUnknown => "The side-effect outcome cannot be proven.",
            Self::TransferIncomplete => "The authority transfer is incomplete or unverifiable.",
            Self::TransferRejected => "The authority transfer was rejected.",
            Self::AuthorityTransferred => "Authority for this target lineage has transferred.",
            Self::InternalError => "An internal contract violation occurred.",
        }
    }

    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::OwnershipUncertain
                | Self::BrokerUnavailable
                | Self::IdempotencyUnavailable
                | Self::LedgerUnavailable
                | Self::AuditUnavailable
                | Self::FenceJournalUnavailable
                | Self::CapabilityUnavailable
                | Self::BackendDisconnected
                | Self::BackendTimeout
        )
    }
}

/// Non-sensitive owner class disclosed with claim conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OwnerClass {
    SameUser,
    OtherUser,
    Unknown,
}

/// Stable redacted protocol error. `message` is always a static taxonomy
/// message; private platform diagnostics must never be placed here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    pub owner_class: Option<OwnerClass>,
    pub device_id: Option<DeviceId>,
    pub session_id: Option<SessionId>,
    pub operation_id: Option<OperationId>,
}

impl ProtocolError {
    pub fn new(code: ErrorCode) -> Self {
        Self {
            code,
            message: code.message().to_string(),
            retryable: code.is_retryable(),
            owner_class: None,
            device_id: None,
            session_id: None,
            operation_id: None,
        }
    }

    pub fn with_device(mut self, device_id: DeviceId) -> Self {
        self.device_id = Some(device_id);
        self
    }

    /// Reject non-canonical or diagnostic-bearing error messages at a trust
    /// boundary. Platform details belong in redacted evidence, never `message`.
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.message != self.code.message() || self.retryable != self.code.is_retryable() {
            Err(ContractError::InvalidRequest)
        } else {
            Ok(())
        }
    }
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ContractError {
    #[error("invalid contract request")]
    InvalidRequest,
    #[error("invalid opaque identifier")]
    InvalidId,
    #[error("monotonic generation overflow")]
    MonotonicOverflow,
    #[error("invalid operation result transition")]
    InvalidResultTransition,
    #[error("invalid deadline")]
    InvalidDeadline,
    #[error("invalid scope")]
    InvalidScope,
    #[error("stale claim")]
    StaleClaim,
    #[error("stale session")]
    StaleSession,
    #[error("stale fence")]
    StaleFence,
    #[error("expired lease")]
    ExpiredLease,
    #[error("actor mismatch")]
    ActorMismatch,
    #[error("invalid frame credit")]
    InvalidFrameCredit,
    #[error("stale UI-tree reference")]
    StaleReference,
    #[error("protocol versions are incompatible")]
    IncompatibleVersion,
    #[error("protocol envelope version does not match the negotiated version")]
    VersionMismatch,
}

impl From<ContractError> for ErrorCode {
    fn from(error: ContractError) -> Self {
        match error {
            ContractError::InvalidRequest
            | ContractError::InvalidId
            | ContractError::InvalidDeadline
            | ContractError::InvalidScope
            | ContractError::MonotonicOverflow => Self::InvalidRequest,
            ContractError::InvalidResultTransition => Self::InvalidRequest,
            ContractError::StaleClaim => Self::StaleClaim,
            ContractError::StaleSession => Self::StaleSession,
            ContractError::StaleFence => Self::StaleFence,
            ContractError::ExpiredLease => Self::LeaseExpired,
            ContractError::ActorMismatch => Self::ActorMismatch,
            ContractError::InvalidFrameCredit => Self::InvalidRequest,
            ContractError::StaleReference => Self::StaleReference,
            ContractError::IncompatibleVersion => Self::ProtocolVersionIncompatible,
            ContractError::VersionMismatch => Self::ProtocolVersionMismatch,
        }
    }
}

impl From<ContractError> for ProtocolError {
    fn from(error: ContractError) -> Self {
        Self::new(error.into())
    }
}
