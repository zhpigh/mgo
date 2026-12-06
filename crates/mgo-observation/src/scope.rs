use mgo_core::phase1::identity::{
    BootId, DeviceId, FenceEpoch, MonotonicMillis, SessionId, TimestampMs, TransformGeneration,
};
use serde::{Deserialize, Serialize};

use crate::error::{ObservationError, ObservationResult};

/// Exact authority/target/session/fence scope attached to every observation.
/// `authority_scope` and `target_id` are opaque names; they carry no authority.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationScope {
    pub authority_scope: String,
    pub target_id: String,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub fence_epoch: FenceEpoch,
}

impl ObservationScope {
    pub fn validate(&self) -> ObservationResult<()> {
        if self.authority_scope.is_empty()
            || self.target_id.is_empty()
            || self.authority_scope.len() > 128
            || self.target_id.len() > 128
        {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(())
    }

    pub fn require_same(&self, other: &Self) -> ObservationResult<()> {
        if self == other {
            Ok(())
        } else {
            Err(ObservationError::ScopeMismatch)
        }
    }
}

/// Clock-qualified observation time. Wall time is for freshness policy and
/// monotonic time is comparable only when `capture_clock_id` also matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationStamp {
    pub capture_clock_id: BootId,
    pub captured_at: MonotonicMillis,
    pub observed_at: TimestampMs,
    pub generation: u64,
    pub transform_generation: Option<TransformGeneration>,
    pub discontinuity: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationSource {
    NativeAccessibility,
    AppOwnedSemantic,
    FrameDerived,
    OcrDerived,
    Mock,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-scope".into(),
            target_id: "target-1".into(),
            device_id: DeviceId::new("device-1").unwrap(),
            session_id: SessionId::new("session-1").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    #[test]
    fn scope_validation_rejects_empty_and_oversized_names() {
        scope().validate().unwrap();

        let mut invalid = scope();
        invalid.authority_scope = String::new();
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = scope();
        invalid.target_id = String::new();
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = scope();
        invalid.authority_scope = "a".repeat(129);
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = scope();
        invalid.target_id = "a".repeat(129);
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut boundary = scope();
        boundary.authority_scope = "a".repeat(128);
        boundary.target_id = "a".repeat(128);
        boundary.validate().unwrap();
    }

    #[test]
    fn scope_equality_is_the_full_authority_target_device_session_fence_tuple() {
        let reference = scope();
        assert_eq!(reference.require_same(&scope()), Ok(()));

        let mut other_fence = scope();
        other_fence.fence_epoch = FenceEpoch::new(2);
        assert_eq!(
            reference.require_same(&other_fence).unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut other_device = scope();
        other_device.device_id = DeviceId::new("device-2").unwrap();
        assert_eq!(
            reference.require_same(&other_device).unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut other_session = scope();
        other_session.session_id = SessionId::new("session-2").unwrap();
        assert_eq!(
            reference.require_same(&other_session).unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut other_target = scope();
        other_target.target_id = "target-2".into();
        assert_eq!(
            reference.require_same(&other_target).unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut other_authority = scope();
        other_authority.authority_scope = "authority-other".into();
        assert_eq!(
            reference.require_same(&other_authority).unwrap_err(),
            ObservationError::ScopeMismatch
        );
    }

    #[test]
    fn scope_and_stamp_serde_roundtrip_and_reject_unknown_fields() {
        let scope = scope();
        let json = serde_json::to_string(&scope).unwrap();
        assert_eq!(
            serde_json::from_str::<ObservationScope>(&json).unwrap(),
            scope
        );
        let body = json.trim_end_matches('}');
        let unknown = format!("{body},\"extra\":1}}");
        assert!(serde_json::from_str::<ObservationScope>(&unknown).is_err());

        let stamp = ObservationStamp {
            capture_clock_id: BootId::new("boot-1").unwrap(),
            captured_at: MonotonicMillis(10),
            observed_at: TimestampMs(20),
            generation: 3,
            transform_generation: Some(TransformGeneration::new(4)),
            discontinuity: true,
        };
        let json = serde_json::to_string(&stamp).unwrap();
        assert_eq!(
            serde_json::from_str::<ObservationStamp>(&json).unwrap(),
            stamp
        );
        let body = json.trim_end_matches('}');
        let unknown = format!("{body},\"extra\":1}}");
        assert!(serde_json::from_str::<ObservationStamp>(&unknown).is_err());
    }

    #[test]
    fn observation_source_uses_a_closed_snake_case_taxonomy() {
        assert_eq!(
            serde_json::to_string(&ObservationSource::NativeAccessibility).unwrap(),
            "\"native_accessibility\""
        );
        assert_eq!(
            serde_json::to_string(&ObservationSource::Mock).unwrap(),
            "\"mock\""
        );
        assert_eq!(
            serde_json::from_str::<ObservationSource>("\"ocr_derived\"").unwrap(),
            ObservationSource::OcrDerived
        );
        assert!(serde_json::from_str::<ObservationSource>("\"not_a_source\"").is_err());
    }
}
