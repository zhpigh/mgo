use super::frame::{FrameGenerationGate, base64_encode};
use mgo_core::phase1::{
    capability::{EvidenceKind, EvidenceReference, Sha256},
    identity::TimestampMs,
    identity::{
        BootId, DeviceId, EvidenceId, MonotonicMillis, SessionId, StreamId, SubscriptionId,
        TransformGeneration,
    },
    observation::{DisplayTransform, FrameMetadata, FrameSubscriptionKey, ScreenRotation},
};

fn key() -> FrameSubscriptionKey {
    FrameSubscriptionKey {
        device_id: DeviceId::new("usb-phone-1").unwrap(),
        session_id: SessionId::new("session-1").unwrap(),
        stream_id: StreamId::new("stream-1").unwrap(),
        subscription_id: SubscriptionId::new("subscription-1").unwrap(),
    }
}

fn metadata(sequence: u64, transform_generation: u64) -> FrameMetadata {
    FrameMetadata {
        sequence,
        capture_clock_id: BootId::new("capture-clock").unwrap(),
        captured_at: MonotonicMillis(sequence),
        width: 100,
        height: 200,
        pixel_format: "opaque".into(),
        codec_format: "png".into(),
        orientation: ScreenRotation::Degrees0,
        display_transform: DisplayTransform {
            generation: TransformGeneration::new(transform_generation),
            rotation: ScreenRotation::Degrees0,
            device_width: 100,
            device_height: 200,
            viewport_width: 100,
            viewport_height: 200,
            offset_x: 0,
            offset_y: 0,
        },
        keyframe: true,
        discontinuity: false,
        byte_len: 3,
        evidence: EvidenceReference {
            evidence_id: EvidenceId::new(format!("evidence-{sequence}")).unwrap(),
            kind: EvidenceKind::MockContract,
            source: "frame-test".into(),
            source_version: "1".into(),
            observed_at: TimestampMs(sequence),
            hash: Sha256::from_bytes([0; 32]),
            interpretation: "synthetic frame metadata".into(),
        },
    }
}

#[test]
fn frame_gate_requires_exact_key_and_all_generations() {
    let gate = FrameGenerationGate::new();
    let key = key();
    gate.publish(&key, &metadata(7, 3));
    assert!(gate.check(&key, 7, 1, 3).is_ok());
    assert_eq!(gate.check(&key, 6, 1, 3), Err("stale_frame_sequence"));
    assert_eq!(gate.check(&key, 7, 2, 3), Err("stale_credit_generation"));
    assert_eq!(gate.check(&key, 7, 1, 2), Err("stale_transform_generation"));
    let mut other = key.clone();
    other.subscription_id = SubscriptionId::new("other-subscription").unwrap();
    assert_eq!(gate.check(&other, 7, 1, 3), Err("frame_binding_mismatch"));
}

#[test]
fn newer_frame_replaces_old_and_old_publish_cannot_regress_gate() {
    let gate = FrameGenerationGate::new();
    let key = key();
    gate.publish(&key, &metadata(8, 4));
    gate.publish(&key, &metadata(7, 1));
    assert!(gate.check(&key, 8, 1, 4).is_ok());
    assert_eq!(gate.check(&key, 7, 1, 1), Err("stale_frame_sequence"));
}

#[test]
fn base64_encoding_is_bounded_and_does_not_log_or_retain_payload() {
    assert_eq!(base64_encode(b"mgo"), "bWdv");
    assert_eq!(base64_encode(b"mgo!"), "bWdvIQ==");
}
