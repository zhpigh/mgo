//! WP10 observation integration for HarmonyOS frame ports.
//!
//! Frame bytes remain outside audit and authority records. A real backend must
//! supply device-domain transform metadata; no host mirror geometry is inferred.

use mgo_core::phase1::{
    ContractError, EvidenceKind, EvidenceLevel, EvidenceReference, FrameMetadata, MonotonicMillis,
    ScreenRotation, Sha256, TransformGeneration,
};
use sha2::{Digest, Sha256 as Sha2};

use crate::ObservationFrame;

/// Device/backend evidence required to publish a WP10 frame metadata record.
/// The mock context must never be labeled as real-device evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMetadataContext {
    pub capture_clock_id: mgo_core::phase1::BootId,
    pub captured_at: MonotonicMillis,
    /// Wall-clock observation time for evidence correlation. This is deliberately
    /// separate from the monotonic capture clock and must be supplied by the
    /// observation owner rather than inferred from `captured_at`.
    pub observed_at: mgo_core::phase1::TimestampMs,
    pub width: u32,
    pub height: u32,
    pub pixel_format: String,
    pub codec_format: String,
    pub orientation: ScreenRotation,
    pub transform_generation: TransformGeneration,
    pub device_width: u32,
    pub device_height: u32,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub keyframe: bool,
    pub discontinuity: bool,
    pub evidence_kind: EvidenceKind,
}

impl ObservationFrame {
    /// Preserve WP1 observation semantics while producing the existing WP10
    /// metadata vocabulary. The frame payload itself is never copied into audit.
    pub fn to_wp10_metadata(
        &self,
        context: &FrameMetadataContext,
    ) -> Result<FrameMetadata, ContractError> {
        if self.bytes.is_empty()
            || context.width == 0
            || context.height == 0
            || context.device_width == 0
            || context.device_height == 0
            || context.viewport_width == 0
            || context.viewport_height == 0
            || context.pixel_format.is_empty()
            || context.codec_format.is_empty()
        {
            return Err(ContractError::InvalidRequest);
        }
        let digest = Sha2::digest(&self.bytes);
        Ok(FrameMetadata {
            sequence: self.sequence,
            capture_clock_id: context.capture_clock_id.clone(),
            captured_at: context.captured_at,
            width: context.width,
            height: context.height,
            pixel_format: context.pixel_format.clone(),
            codec_format: context.codec_format.clone(),
            orientation: context.orientation,
            display_transform: mgo_core::phase1::DisplayTransform {
                generation: context.transform_generation,
                rotation: context.orientation,
                device_width: context.device_width,
                device_height: context.device_height,
                viewport_width: context.viewport_width,
                viewport_height: context.viewport_height,
                offset_x: context.offset_x,
                offset_y: context.offset_y,
            },
            keyframe: context.keyframe,
            discontinuity: context.discontinuity,
            byte_len: self.bytes.len() as u64,
            evidence: EvidenceReference {
                evidence_id: mgo_core::phase1::EvidenceId::new(format!(
                    "harmony-frame-{}-{}",
                    self.generation, self.sequence
                ))
                .map_err(|_| ContractError::InvalidRequest)?,
                kind: context.evidence_kind,
                source: "harmonyos-device-observation-port".into(),
                source_version: "mock-contract-v1".into(),
                observed_at: context.observed_at,
                hash: Sha256::from_bytes(digest.into()),
                interpretation: "Observation metadata only; not a real-device capability claim."
                    .into(),
            },
        })
    }
}

/// Explicit evidence level for all frames produced by the in-process mock.
pub const MOCK_FRAME_EVIDENCE_LEVEL: EvidenceLevel = EvidenceLevel::L0;

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        BootId, EvidenceId, EvidenceKind, EvidenceLevel, FrameMetadata, MonotonicMillis,
        ScreenRotation, Sha256, TimestampMs, TransformGeneration,
    };

    #[test]
    fn mock_frame_metadata_preserves_sequence_and_redacts_bytes() {
        let frame = ObservationFrame {
            generation: 3,
            sequence: 9,
            media_type: "application/octet-stream".into(),
            bytes: b"private-frame-bytes".to_vec(),
        };
        let context = FrameMetadataContext {
            capture_clock_id: BootId::new("boot-1").unwrap(),
            captured_at: MonotonicMillis(123),
            observed_at: TimestampMs(1_700_000_000_123),
            width: 2,
            height: 2,
            pixel_format: "rgba8888".into(),
            codec_format: "mock".into(),
            orientation: ScreenRotation::Degrees0,
            transform_generation: TransformGeneration::new(1),
            device_width: 1080,
            device_height: 1920,
            viewport_width: 1080,
            viewport_height: 1920,
            offset_x: 0,
            offset_y: 0,
            keyframe: true,
            discontinuity: false,
            evidence_kind: EvidenceKind::MockContract,
        };
        let metadata = frame.to_wp10_metadata(&context).unwrap();
        assert_eq!(metadata.sequence, 9);
        assert_eq!(metadata.captured_at, context.captured_at);
        assert_eq!(metadata.evidence.observed_at, context.observed_at);
        assert_ne!(metadata.captured_at.0, metadata.evidence.observed_at.0);
        assert_eq!(metadata.byte_len, frame.bytes.len() as u64);
        assert_eq!(metadata.evidence.kind, EvidenceKind::MockContract);
        assert!(!format!("{metadata:?}").contains("private-frame-bytes"));
        assert_eq!(MOCK_FRAME_EVIDENCE_LEVEL, EvidenceLevel::L0);
        // Compile-time smoke references for the public WP10 types used above.
        let _: Option<EvidenceId> = None;
        let _: Option<Sha256> = None;
        let _: Option<FrameMetadata> = None;
    }
}
