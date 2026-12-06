use thiserror::Error;

pub type ObservationResult<T> = Result<T, ObservationError>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ObservationError {
    #[error("invalid observation request")]
    InvalidRequest,
    #[error("observation scope mismatch")]
    ScopeMismatch,
    #[error("observation is stale or expired")]
    Stale,
    #[error("UI tree or reference was invalidated")]
    TreeInvalidated,
    #[error("frame subscription is closed")]
    StreamClosed,
    #[error("frame credit is invalid or exhausted")]
    InvalidCredit,
    #[error("bounded observation queue is full")]
    QueueFull,
    #[error("observation exceeds configured policy limits")]
    PolicyLimitExceeded,
    #[error("stable element identity has conflicting provenance")]
    IdentityConflict,
    #[error("sensitive artifact access is not explicitly granted")]
    SensitiveArtifactDenied,
    #[error("remote observation is not explicitly granted")]
    RemoteObservationDenied,
    #[error("observation operation is unsupported")]
    Unsupported,
    #[error("wait deadline has passed")]
    DeadlineExceeded,
    #[error("monotonic value overflow")]
    Overflow,
}
