use std::fmt;

use mgo_core::ControlError;
use mgo_core::phase1::error::ErrorCode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IosError {
    InvalidRequest,
    InvalidData,
    Unsupported,
    CapabilityUnavailable,
    PermissionDenied,
    PairingRequired,
    PairingFailed,
    TrustRevoked,
    VersionIncompatible,
    VersionMismatch,
    TransportDisconnected,
    Timeout,
    BackendFailed,
    InvalidLease,
    StaleSession,
    HumanCredentialInvalid,
    HumanCredentialReplayed,
    HumanActionNotAuthorized,
    BrokerUnavailable,
    IdempotencyConflict,
    LedgerUnavailable,
    LedgerCorrupt,
    AuditUnavailable,
    OutcomeUnknown,
    Closed,
    Cancelled,
    Recorded(ErrorCode),
}

impl IosError {
    pub fn code(self) -> ErrorCode {
        match self {
            Self::InvalidRequest | Self::InvalidData => ErrorCode::InvalidRequest,
            Self::Unsupported => ErrorCode::UnsupportedCapability,
            Self::CapabilityUnavailable => ErrorCode::CapabilityUnavailable,
            Self::PermissionDenied => ErrorCode::PermissionDenied,
            Self::PairingRequired => ErrorCode::InvalidLease,
            Self::PairingFailed | Self::TrustRevoked => ErrorCode::PermissionDenied,
            Self::VersionIncompatible => ErrorCode::ProtocolVersionIncompatible,
            Self::VersionMismatch => ErrorCode::ProtocolVersionMismatch,
            Self::TransportDisconnected => ErrorCode::BackendDisconnected,
            Self::Timeout => ErrorCode::BackendTimeout,
            Self::BackendFailed | Self::Cancelled => ErrorCode::BackendError,
            Self::InvalidLease => ErrorCode::InvalidLease,
            Self::StaleSession => ErrorCode::StaleSession,
            Self::HumanCredentialInvalid => ErrorCode::HumanCredentialInvalid,
            Self::HumanCredentialReplayed => ErrorCode::HumanCredentialReplayed,
            Self::HumanActionNotAuthorized => ErrorCode::HumanActionNotAuthorized,
            Self::BrokerUnavailable => ErrorCode::BrokerUnavailable,
            Self::IdempotencyConflict => ErrorCode::IdempotencyConflict,
            Self::LedgerUnavailable => ErrorCode::LedgerUnavailable,
            Self::LedgerCorrupt => ErrorCode::LedgerCorrupt,
            Self::AuditUnavailable => ErrorCode::AuditUnavailable,
            Self::OutcomeUnknown => ErrorCode::OutcomeUnknown,
            // Shutdown is terminal for this runtime instance. Do not classify it
            // as the retryable `CapabilityUnavailable` transient.
            Self::Closed => ErrorCode::BackendError,
            Self::Recorded(code) => code,
        }
    }

    pub fn from_code(code: ErrorCode) -> Self {
        Self::Recorded(code)
    }
}

impl fmt::Display for IosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code().message())
    }
}

impl std::error::Error for IosError {}

impl From<IosError> for ControlError {
    fn from(value: IosError) -> Self {
        match value {
            IosError::InvalidRequest | IosError::InvalidData => Self::InvalidAction,
            IosError::Timeout => Self::Timeout,
            IosError::TransportDisconnected => Self::Disconnected,
            IosError::InvalidLease => Self::InvalidLease,
            IosError::HumanActionNotAuthorized => Self::HumanOwnsControl,
            IosError::Unsupported
            | IosError::CapabilityUnavailable
            | IosError::PermissionDenied
            | IosError::PairingRequired
            | IosError::PairingFailed
            | IosError::TrustRevoked
            | IosError::VersionIncompatible
            | IosError::VersionMismatch
            | IosError::BackendFailed
            | IosError::StaleSession
            | IosError::HumanCredentialInvalid
            | IosError::HumanCredentialReplayed
            | IosError::BrokerUnavailable
            | IosError::IdempotencyConflict
            | IosError::LedgerUnavailable
            | IosError::LedgerCorrupt
            | IosError::AuditUnavailable
            | IosError::OutcomeUnknown
            | IosError::Closed
            | IosError::Cancelled
            | IosError::Recorded(_) => Self::BackendUnavailable,
        }
    }
}

impl From<ControlError> for IosError {
    fn from(value: ControlError) -> Self {
        match value {
            ControlError::InvalidLease | ControlError::ActorMismatch => Self::InvalidLease,
            ControlError::HumanOwnsControl => Self::HumanActionNotAuthorized,
            ControlError::BackendUnavailable => Self::CapabilityUnavailable,
            ControlError::Timeout => Self::Timeout,
            ControlError::DeadlineExceeded => Self::Timeout,
            ControlError::BackendFailed => Self::BackendFailed,
            ControlError::Disconnected => Self::TransportDisconnected,
            ControlError::Paused => Self::CapabilityUnavailable,
            ControlError::InvalidAction => Self::InvalidRequest,
        }
    }
}
