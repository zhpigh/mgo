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
