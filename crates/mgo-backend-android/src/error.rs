use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidError {
    InvalidData,
    InvalidRequest,
    Unsupported,
    TransportDisconnected,
    PairingRequired,
    TrustRevoked,
    VersionMismatch,
    Timeout,
    AdbUnavailable,
    BackendFailed,
    FrameTooLarge,
    UiTreeTooLarge,
    HumanCredentialInvalid,
    HumanCredentialExpired,
    HumanCredentialReplayed,
    HumanCredentialWrongScope,
    HumanActionNotAuthorized,
    BrokerUnavailable,
    IdempotencyConflict,
    RequestInProgress,
    JournalFailed,
    AuditUnavailable,
}

impl fmt::Display for AndroidError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidData => "invalid Android backend data",
            Self::InvalidRequest => "invalid Android backend request",
            Self::Unsupported => "Android capability is unsupported",
            Self::TransportDisconnected => "Android transport is disconnected",
            Self::PairingRequired => "Android device pairing or trust is required",
            Self::TrustRevoked => "Android device trust was revoked",
            Self::VersionMismatch => "Android protocol version mismatch",
            Self::Timeout => "Android backend operation timed out",
            Self::AdbUnavailable => "adb executable is unavailable or could not be started",
            Self::BackendFailed => "Android backend operation failed",
            Self::FrameTooLarge => "Android frame exceeds the bounded read limit",
            Self::UiTreeTooLarge => "Android UI tree exceeds the bounded read limit",
            Self::HumanCredentialInvalid => "human takeover credential is invalid",
            Self::HumanCredentialExpired => "human takeover credential is expired",
            Self::HumanCredentialReplayed => "human takeover credential was already consumed",
            Self::HumanCredentialWrongScope => "human takeover credential has the wrong scope",
            Self::HumanActionNotAuthorized => "human action grant is not active",
            Self::BrokerUnavailable => "human takeover broker is unavailable",
            Self::IdempotencyConflict => "request idempotency key conflicts with prior content",
            Self::RequestInProgress => "request with this idempotency key is in progress",
            Self::JournalFailed => "Android request journal operation failed",
            Self::AuditUnavailable => "audit sink is unavailable",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for AndroidError {}

impl From<AndroidError> for mgo_core::ControlError {
    fn from(value: AndroidError) -> Self {
        match value {
            AndroidError::Timeout => Self::Timeout,
            AndroidError::TransportDisconnected => Self::Disconnected,
            AndroidError::InvalidRequest
            | AndroidError::InvalidData
            | AndroidError::FrameTooLarge
            | AndroidError::UiTreeTooLarge
            | AndroidError::HumanCredentialInvalid
            | AndroidError::HumanCredentialExpired
            | AndroidError::HumanCredentialReplayed
            | AndroidError::HumanCredentialWrongScope
            | AndroidError::HumanActionNotAuthorized
            | AndroidError::BrokerUnavailable
            | AndroidError::IdempotencyConflict
            | AndroidError::RequestInProgress
            | AndroidError::JournalFailed => Self::InvalidAction,
            AndroidError::AuditUnavailable => Self::BackendFailed,
            AndroidError::Unsupported
            | AndroidError::PairingRequired
            | AndroidError::TrustRevoked
            | AndroidError::VersionMismatch
            | AndroidError::AdbUnavailable
            | AndroidError::BackendFailed => Self::BackendUnavailable,
        }
    }
}
