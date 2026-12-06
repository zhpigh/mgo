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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_has_a_stable_public_message() {
        let cases: [(ObservationError, &str); 14] = [
            (
                ObservationError::InvalidRequest,
                "invalid observation request",
            ),
            (
                ObservationError::ScopeMismatch,
                "observation scope mismatch",
            ),
            (ObservationError::Stale, "observation is stale or expired"),
            (
                ObservationError::TreeInvalidated,
                "UI tree or reference was invalidated",
            ),
            (
                ObservationError::StreamClosed,
                "frame subscription is closed",
            ),
            (
                ObservationError::InvalidCredit,
                "frame credit is invalid or exhausted",
            ),
            (
                ObservationError::QueueFull,
                "bounded observation queue is full",
            ),
            (
                ObservationError::PolicyLimitExceeded,
                "observation exceeds configured policy limits",
            ),
            (
                ObservationError::IdentityConflict,
                "stable element identity has conflicting provenance",
            ),
            (
                ObservationError::SensitiveArtifactDenied,
                "sensitive artifact access is not explicitly granted",
            ),
            (
                ObservationError::RemoteObservationDenied,
                "remote observation is not explicitly granted",
            ),
            (
                ObservationError::Unsupported,
                "observation operation is unsupported",
            ),
            (
                ObservationError::DeadlineExceeded,
                "wait deadline has passed",
            ),
            (ObservationError::Overflow, "monotonic value overflow"),
        ];

        assert_eq!(cases.len(), 14);
        for (error, message) in cases {
            assert_eq!(error.to_string(), message);
            assert!(!format!("{error:?}").is_empty());
        }
    }

    #[test]
    fn observation_error_is_a_std_error_and_the_result_alias_carries_it() {
        fn assert_std_error<T: std::error::Error>() {}
        assert_std_error::<ObservationError>();

        let result: ObservationResult<u8> = Err(ObservationError::Unsupported);
        assert_eq!(result, Err(ObservationError::Unsupported));
    }
}
