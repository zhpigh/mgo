use std::collections::BTreeSet;
use std::str::FromStr;

use mgo_core::phase1::{
    audit::{AuditActor, AuditEvent, AuditRecord, UiTreeAccessAudit, UiTreeAuditOperation},
    capability::{EvidenceKind, EvidenceReference, Sha256},
    human::ActorClass,
    identity::{
        ActorId, AuditEventId, BootId, ClaimEpoch, ClaimId, EventSequence, FenceEpoch,
        MonotonicMillis, OperationId, SurfaceTokenId, TimestampMs, TransformGeneration,
        UiGeneration, UiRevision,
    },
    observation::{
        BackpressurePolicy, DeviceBounds, DisplayTransform, FrameCreditGrant, FrameDropReason,
        FrameMetadata, FrameSubscriptionKey, FrameSubscriptionRequest, ScreenRotation,
        TreeInvalidated, UiNodeSummary, UiTreeSnapshot,
    },
    result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
    version::SchemaVersion,
};
use mgo_observation::{
    ArtifactDescriptor, ArtifactGrant, ArtifactKind, ArtifactTemporalMetadata, CodecPort,
    ControlClass, ControlLane, ControlLaneConfig, ControlSignal, DecodedFrameHandle,
    EffectConfirmation, EnqueueOutcome, FrameIngestOutcome, FrameSubscription, GpuPort,
    GpuSurfaceLease, ObservationError, ObservationScope, ObservationSource, ObservationStamp,
    PredicateEvaluation, QueuedFrame, RemoteObservationClass, RemoteObservationGrant,
    RemoteObservationGuard, RemoteObservationPolicy, ScopedUiTree, SensitiveArtifactRegistry,
    StableElementId, StableUiElement, StateObservation, StateObservationBuffer,
    StateObservationBufferConfig, SurfaceOwnershipPort, UiTreeCache, UiTreeCacheConfig,
    WaitPredicate,
};
use serde_json::{Value, json};

fn vector(name: &str) -> Value {
    let path = format!("{}/tests/vectors/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn id<T: FromStr>(value: &str) -> T
where
    T::Err: std::fmt::Debug,
{
    T::from_str(value).unwrap()
}

fn scope() -> ObservationScope {
    ObservationScope {
        authority_scope: "authority-a".into(),
        target_id: "target-a".into(),
        device_id: id("device-a"),
        session_id: id("session-a"),
        fence_epoch: FenceEpoch::new(3),
    }
}

fn evidence(at: u64) -> EvidenceReference {
    EvidenceReference {
        evidence_id: id("evidence-a"),
        kind: EvidenceKind::MockContract,
        source: "wp10-deterministic-vector".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(at),
        hash: Sha256::from_bytes([7; 32]),
        interpretation: "mock-only observation evidence".into(),
    }
}

fn frame_key() -> FrameSubscriptionKey {
    FrameSubscriptionKey {
        device_id: id("device-a"),
        session_id: id("session-a"),
        stream_id: id("stream-a"),
        subscription_id: id("subscription-a"),
    }
}

#[derive(Default)]
struct RequestVector {
    policy: Option<BackpressurePolicy>,
    initial_credits: Option<u32>,
    max_queued_frames: Option<u32>,
    max_queued_bytes: Option<u64>,
    max_frame_age_ms: Option<u64>,
}

impl RequestVector {
    fn from_value(value: &Value) -> Self {
        Self {
            policy: value
                .get("policy")
                .map(|policy| serde_json::from_value(policy.clone()).unwrap()),
            initial_credits: value
                .get("initial_credits")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            max_queued_frames: value
                .get("max_queued_frames")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            max_queued_bytes: value.get("max_queued_bytes").and_then(Value::as_u64),
            max_frame_age_ms: value.get("max_frame_age_ms").and_then(Value::as_u64),
        }
    }

    fn request(&self) -> FrameSubscriptionRequest {
        FrameSubscriptionRequest {
            key: frame_key(),
            policy: self
                .policy
                .unwrap_or(BackpressurePolicy::NewestFramePreferred),
            initial_credits: self.initial_credits.unwrap_or(8),
            max_queued_frames: self.max_queued_frames.unwrap_or(2),
            max_queued_bytes: self.max_queued_bytes.unwrap_or(1000),
            max_frame_age_ms: self.max_frame_age_ms.unwrap_or(1000),
            surface_token_id: id("surface-a"),
        }
    }
}

fn frame_metadata(
    sequence: u64,
    observed_at: u64,
    byte_len: u64,
    discontinuity: bool,
) -> FrameMetadata {
    FrameMetadata {
        sequence,
        capture_clock_id: BootId::new("boot-a").expect("static boot id is valid"),
        captured_at: MonotonicMillis(sequence * 10),
        width: 2,
        height: 2,
        pixel_format: "rgba8".into(),
        codec_format: "mock-codec".into(),
        orientation: ScreenRotation::Degrees0,
        display_transform: DisplayTransform {
            generation: TransformGeneration::new(1),
            rotation: ScreenRotation::Degrees0,
            device_width: 2,
            device_height: 2,
            viewport_width: 2,
            viewport_height: 2,
            offset_x: 0,
            offset_y: 0,
        },
        keyframe: sequence == 1 || discontinuity,
        discontinuity,
        byte_len,
        evidence: evidence(observed_at),
    }
}

fn scoped_tree(
    tree_id: &str,
    snapshot: (u64, u64, u64),
    node_id: &str,
    stable_id: &str,
    role: &str,
    bounds: DeviceBounds,
) -> ScopedUiTree {
    let (generation, revision, captured_at) = snapshot;
    let node = UiNodeSummary {
        node_id: id(node_id),
        parent_id: None,
        bounds: Some(bounds),
        role: role.into(),
        enabled: true,
        visible: true,
        focused: false,
        text_redacted: true,
    };
    let snapshot = UiTreeSnapshot {
        schema_version: SchemaVersion::UI_TREE_V1,
        tree_id: id(tree_id),
        device_id: id("device-a"),
        session_id: id("session-a"),
        ui_generation: UiGeneration::new(generation),
        revision: UiRevision::new(revision),
        captured_at: TimestampMs(captured_at),
        transform_generation: TransformGeneration::new(1),
        nodes: vec![node.clone()],
    };
    let element = StableUiElement {
        stable_id: StableElementId::new(stable_id).unwrap(),
        node_id: node.node_id,
        parent_stable_id: None,
        role: role.into(),
        bounds: node.bounds,
        provenance: mgo_observation::ElementProvenance {
            source: ObservationSource::Mock,
            evidence: evidence(captured_at),
            identity_confidence: mgo_core::phase1::identity::IdentityConfidence::Verified,
        },
    };
    ScopedUiTree::new(scope(), snapshot, vec![element]).unwrap()
}

fn operation_result() -> OperationResult {
    OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id: OperationId::new("00000000-0000-0000-0000-000000000001").unwrap(),
        device_id: id("device-a"),
        session_id: id("session-a"),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(1),
        fence_epoch: FenceEpoch::new(3),
        actor_id: ActorId::new("actor-a").unwrap(),
        state: OperationState::Completed,
        outcome: OperationOutcome::Completed,
        was_dispatched: WasDispatched::True,
        effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::NotRequested,
        delivery_disposition: mgo_core::phase1::delivery::DeliveryDisposition::DeliveredUnverified,
        lease_invalidated: false,
        error: None,
        evidence: Some(evidence(110)),
        accepted_at: TimestampMs(100),
        dispatched_at: Some(TimestampMs(105)),
        finished_at: Some(TimestampMs(110)),
        reconciled_at: None,
    }
}

fn state_observation(
    generation: u64,
    observed_at: u64,
    fresh_until: u64,
    state: bool,
) -> StateObservation<bool> {
    StateObservation {
        scope: scope(),
        stream_id: "focused".into(),
        generation,
        stamp: ObservationStamp {
            capture_clock_id: BootId::new("boot-a").expect("static boot id is valid"),
            captured_at: MonotonicMillis(observed_at * 10),
            observed_at: TimestampMs(observed_at),
            generation,
            transform_generation: None,
            discontinuity: false,
        },
        fresh_until: TimestampMs(fresh_until),
        state,
        evidence: evidence(observed_at),
    }
}

struct TruePredicate;

impl WaitPredicate<bool> for TruePredicate {
    fn id(&self) -> &str {
        "focused-true"
    }

    fn evaluate(&self, state: &bool) -> PredicateEvaluation {
        if *state {
            PredicateEvaluation::Satisfied
        } else {
            PredicateEvaluation::Contradicted
        }
    }
}

fn audit_record(sequence: u64) -> AuditRecord {
    AuditRecord {
        schema_version: SchemaVersion::AUDIT_V1,
        event_id: AuditEventId::new(format!("audit-{sequence}")).unwrap(),
        sequence: EventSequence::new(sequence),
        occurred_at: TimestampMs(100 + sequence),
        actor: AuditActor {
            actor_id: None,
            actor_class: ActorClass::AiOrUntrustedSameUser,
        },
        device_id: Some(id("device-a")),
        session_id: Some(id("session-a")),
        claim_id: None,
        claim_epoch: None,
        fence_epoch: Some(FenceEpoch::new(3)),
        operation_id: None,
        target_id: None,
        target_lineage_id: None,
        authority_scope: None,
        pairing_id: None,
        origin_peer_id: None,
        remote_principal_id: None,
        phone_app_id: None,
        paired_computer_peer_id: None,
        phone_app_runtime_evidence: None,
        human_confirmation: None,
        request_id: None,
        correlation_id: None,
        event: AuditEvent::UiTreeAccess {
            event: UiTreeAccessAudit {
                tree_id: id("tree-a"),
                operation: UiTreeAuditOperation::Snapshot,
                node_count: 1,
                cache_hit: false,
            },
        },
    }
}

fn artifact_descriptor(
    artifact_id: &str,
    kind: ArtifactKind,
    observed_at: u64,
    captured_at: u64,
    generation: u64,
    byte_len: u64,
) -> ArtifactDescriptor {
    ArtifactDescriptor {
        artifact_id: mgo_observation::ArtifactId::new(artifact_id).unwrap(),
        kind,
        scope: scope(),
        temporal: ArtifactTemporalMetadata {
            stamp: ObservationStamp {
                capture_clock_id: BootId::new("boot-a").expect("static boot id is valid"),
                captured_at: MonotonicMillis(captured_at),
                observed_at: TimestampMs(observed_at),
                generation,
                transform_generation: Some(TransformGeneration::new(1)),
                discontinuity: false,
            },
            frame_sequence: None,
            tree_revision: None,
        },
        content_sha256: Sha256::from_bytes([9; 32]),
        byte_len,
    }
}

fn artifact_grant(kind: ArtifactKind, allow_remote: bool, expires_at: u64) -> ArtifactGrant {
    ArtifactGrant {
        grant_id: format!("artifact-grant-{kind:?}"),
        scope: scope(),
        kind,
        expires_at: TimestampMs(expires_at),
        maximum_bytes: 8192,
        maximum_age_ms: 500,
        allow_remote,
    }
}

fn error_name(error: ObservationError) -> &'static str {
    match error {
        ObservationError::RemoteObservationDenied => "remote_observation_denied",
        ObservationError::Stale => "stale",
        ObservationError::TreeInvalidated => "tree_invalidated",
        ObservationError::QueueFull => "queue_full",
        ObservationError::PolicyLimitExceeded => "policy_limit_exceeded",
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn newest_frame_backpressure_vector() {
    let value = vector("frame-backpressure");
    let request = RequestVector::from_value(&value["request"]).request();
    let expected = &value["expected"];
    let mut subscription = FrameSubscription::subscribe(request, TimestampMs(90)).unwrap();
    for frame in value["frames"].as_array().unwrap() {
        let metadata = frame_metadata(
            frame["sequence"].as_u64().unwrap(),
            frame["observed_at"].as_u64().unwrap(),
            frame["byte_len"].as_u64().unwrap(),
            false,
        );
        subscription
            .ingest(
                &frame_key(),
                metadata,
                TimestampMs(frame["observed_at"].as_u64().unwrap()),
            )
            .unwrap();
    }
    let preview = subscription.newest_preview(TimestampMs(110)).unwrap();
    assert_eq!(
        preview.token.sequence,
        expected["preview_sequence"].as_u64().unwrap()
    );
    let snapshot = subscription.snapshot();
    assert_eq!(
        snapshot.queued_frames,
        expected["queued_frames"].as_u64().unwrap() as u32
    );
    assert_eq!(
        snapshot.queued_bytes,
        expected["queued_bytes"].as_u64().unwrap()
    );
    assert_eq!(
        snapshot.stats.accepted_frames,
        expected["accepted_frames"].as_u64().unwrap()
    );
    assert_eq!(
        snapshot.stats.dropped_frames,
        expected["dropped_frames"].as_u64().unwrap()
    );
    let dropped: Vec<_> = snapshot
        .stats
        .last_drops
        .iter()
        .filter(|drop| drop.reason == FrameDropReason::SlowConsumer)
        .map(|drop| drop.first_sequence)
        .collect();
    let expected_dropped: Vec<_> = expected["dropped_sequences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sequence| sequence.as_u64().unwrap())
        .collect();
    assert_eq!(dropped, expected_dropped);
    let expected_reason: FrameDropReason =
        serde_json::from_value(expected["drop_reason"].clone()).unwrap();
    assert!(
        snapshot
            .stats
            .last_drops
            .iter()
            .all(|drop| drop.reason == expected_reason)
    );
    assert!(snapshot.stats.last_drops.iter().all(|drop| {
        drop.count > 0
            && drop.first_sequence.checked_add(drop.count - 1) == Some(drop.last_sequence)
    }));
}

#[test]
fn credit_generation_and_drop_vector() {
    let value = vector("frame-credit-generation");
    let request = RequestVector::from_value(&value["request"]).request();
    let expected = &value["expected"];
    let mut subscription = FrameSubscription::subscribe(request, TimestampMs(90)).unwrap();
    let first = value["frames"][0].clone();
    subscription
        .ingest(
            &frame_key(),
            frame_metadata(
                first["sequence"].as_u64().unwrap(),
                first["observed_at"].as_u64().unwrap(),
                first["byte_len"].as_u64().unwrap(),
                false,
            ),
            TimestampMs(first["observed_at"].as_u64().unwrap()),
        )
        .unwrap();
    let old_token = subscription
        .newest_preview(TimestampMs(100))
        .unwrap()
        .token
        .clone();
    let grant = FrameCreditGrant {
        key: frame_key(),
        credit_generation: value["grant"]["credit_generation"].as_u64().unwrap(),
        credits: value["grant"]["credits"].as_u64().unwrap() as u32,
        expires_at: TimestampMs(value["grant"]["expires_at"].as_u64().unwrap()),
    };
    subscription
        .grant_credits(&grant, TimestampMs(105))
        .unwrap();
    assert_eq!(
        subscription.validate_token(&old_token, TimestampMs(105)),
        Err(ObservationError::Stale)
    );
    let second = value["frames"][1].clone();
    subscription
        .ingest(
            &frame_key(),
            frame_metadata(
                second["sequence"].as_u64().unwrap(),
                second["observed_at"].as_u64().unwrap(),
                second["byte_len"].as_u64().unwrap(),
                false,
            ),
            TimestampMs(second["observed_at"].as_u64().unwrap()),
        )
        .unwrap();
    let delivered = subscription.take_next(TimestampMs(115)).unwrap();
    assert_eq!(
        delivered.token.sequence,
        expected["delivered_sequence"].as_u64().unwrap()
    );
    let third = value["frames"][2].clone();
    let outcome = subscription
        .ingest(
            &frame_key(),
            frame_metadata(
                third["sequence"].as_u64().unwrap(),
                third["observed_at"].as_u64().unwrap(),
                third["byte_len"].as_u64().unwrap(),
                false,
            ),
            TimestampMs(third["observed_at"].as_u64().unwrap()),
        )
        .unwrap();
    assert_eq!(
        outcome,
        FrameIngestOutcome::Dropped {
            sequence: 3,
            reason: FrameDropReason::CreditExhausted,
        }
    );
    let snapshot = subscription.snapshot();
    assert_eq!(snapshot.queued_frames, 0);
    assert_eq!(snapshot.available_credits, 0);
    assert_eq!(
        snapshot.stats.dropped_frames,
        expected["dropped_frames"].as_u64().unwrap()
    );
}

#[test]
fn discontinuity_and_teardown_vector() {
    let value = vector("frame-discontinuity-teardown");
    let request = RequestVector::from_value(&value["request"]).request();
    let expected = &value["expected"];
    let mut subscription = FrameSubscription::subscribe(request, TimestampMs(90)).unwrap();
    for frame in value["frames"].as_array().unwrap().iter().take(3) {
        subscription
            .ingest(
                &frame_key(),
                frame_metadata(
                    frame["sequence"].as_u64().unwrap(),
                    frame["observed_at"].as_u64().unwrap(),
                    frame["byte_len"].as_u64().unwrap(),
                    frame["discontinuity"].as_bool().unwrap(),
                ),
                TimestampMs(frame["observed_at"].as_u64().unwrap()),
            )
            .unwrap();
    }
    let token = subscription
        .newest_preview(TimestampMs(103))
        .unwrap()
        .token
        .clone();
    assert_eq!(
        token.sequence,
        expected["preview_before_close"].as_u64().unwrap()
    );
    assert_eq!(
        subscription.stats().discontinuities,
        expected["discontinuities"].as_u64().unwrap()
    );
    assert_eq!(
        subscription.stats().stale_frames_cleared,
        expected["stale_frames_cleared"].as_u64().unwrap()
    );
    let reason: FrameDropReason = serde_json::from_value(value["close"]["reason"].clone()).unwrap();
    assert!(subscription.close(reason, TimestampMs(104)));
    assert!(!subscription.close(reason, TimestampMs(104)));
    assert_eq!(
        subscription.validate_token(&token, TimestampMs(104)),
        Err(ObservationError::Stale)
    );
    let late = value["frames"][3].clone();
    assert_eq!(
        subscription
            .ingest(
                &frame_key(),
                frame_metadata(
                    late["sequence"].as_u64().unwrap(),
                    late["observed_at"].as_u64().unwrap(),
                    late["byte_len"].as_u64().unwrap(),
                    false,
                ),
                TimestampMs(late["observed_at"].as_u64().unwrap()),
            )
            .unwrap(),
        FrameIngestOutcome::Closed
    );
    let snapshot = subscription.snapshot();
    assert_eq!(
        snapshot.stats.teardown_count,
        expected["teardown_count"].as_u64().unwrap()
    );
    assert_eq!(
        snapshot.queued_frames,
        expected["queued_after_close"].as_u64().unwrap() as u32
    );
}

#[test]
fn ui_stale_reference_and_stable_identity_vector() {
    let value = vector("ui-stale-ref-identity");
    let expected = &value["expected"];
    let first = &value["snapshots"][0];
    let second = &value["snapshots"][1];
    let bounds = |input: &Value| DeviceBounds {
        x: input["x"].as_i64().unwrap() as i32,
        y: input["y"].as_i64().unwrap() as i32,
        width: input["width"].as_u64().unwrap() as u32,
        height: input["height"].as_u64().unwrap() as u32,
    };
    let tree4 = scoped_tree(
        first["tree_id"].as_str().unwrap(),
        (
            first["ui_generation"].as_u64().unwrap(),
            first["revision"].as_u64().unwrap(),
            first["captured_at"].as_u64().unwrap(),
        ),
        first["node_id"].as_str().unwrap(),
        first["stable_id"].as_str().unwrap(),
        first["role"].as_str().unwrap(),
        bounds(&first["bounds"]),
    );
    let tree5 = scoped_tree(
        second["tree_id"].as_str().unwrap(),
        (
            second["ui_generation"].as_u64().unwrap(),
            second["revision"].as_u64().unwrap(),
            second["captured_at"].as_u64().unwrap(),
        ),
        second["node_id"].as_str().unwrap(),
        second["stable_id"].as_str().unwrap(),
        second["role"].as_str().unwrap(),
        bounds(&second["bounds"]),
    );
    let mut cache = UiTreeCache::default();
    cache.insert(tree4, TimestampMs(10)).unwrap();
    let old_reference = cache
        .latest(&scope(), &id("tree-a"), TimestampMs(10))
        .unwrap()
        .reference(&id("node-r4"), TimestampMs(100))
        .unwrap();
    cache.insert(tree5.clone(), TimestampMs(20)).unwrap();
    assert!(matches!(
        cache.resolve(&old_reference, UiRevision::new(4), TimestampMs(20)),
        Err(ObservationError::Stale)
    ));
    let new_reference = cache
        .latest(&scope(), &id("tree-a"), TimestampMs(20))
        .unwrap()
        .reference(&id("node-r5"), TimestampMs(100))
        .unwrap();
    assert_eq!(
        new_reference.stable_element_id.as_str(),
        expected["stable_id_after_geometry_change"]
            .as_str()
            .unwrap()
    );
    assert!(
        cache
            .resolve(&new_reference, UiRevision::new(5), TimestampMs(20))
            .is_ok()
    );
    let invalidation = TreeInvalidated {
        tree_id: id("tree-a"),
        device_id: id("device-a"),
        session_id: id("session-a"),
        invalidated_revision: UiRevision::new(
            value["invalidation"]["invalidated_revision"]
                .as_u64()
                .unwrap(),
        ),
        reason: serde_json::from_value(value["invalidation"]["reason"].clone()).unwrap(),
        invalidated_at: TimestampMs(value["invalidation"]["invalidated_at"].as_u64().unwrap()),
        replacement_revision: Some(UiRevision::new(
            value["invalidation"]["replacement_revision"]
                .as_u64()
                .unwrap(),
        )),
    };
    assert_eq!(cache.invalidate(&invalidation, TimestampMs(30)).unwrap(), 1);
    assert!(matches!(
        cache.resolve(&new_reference, UiRevision::new(5), TimestampMs(30)),
        Err(ObservationError::Stale)
    ));
    assert_eq!(
        error_name(cache.insert(tree5, TimestampMs(30)).unwrap_err()),
        expected["same_revision_reinsert_after_invalidation"]
            .as_str()
            .unwrap()
    );
}

#[test]
fn freshness_and_effect_confirmation_vector() {
    let value = vector("freshness-effect-confirmation");
    let mut buffer = StateObservationBuffer::default();
    let first = &value["observations"][0];
    buffer
        .record(
            state_observation(
                first["generation"].as_u64().unwrap(),
                first["observed_at"].as_u64().unwrap(),
                first["fresh_until"].as_u64().unwrap(),
                first["state"].as_bool().unwrap(),
            ),
            TimestampMs(100),
        )
        .unwrap();
    let result = operation_result();
    let confirm = |now: u64, deadline: u64, buffer: &StateObservationBuffer<bool>| {
        mgo_observation::confirm_effect(
            &result,
            scope(),
            buffer,
            &TruePredicate,
            mgo_observation::EffectConfirmationOptions {
                stream_id: "focused",
                requested: true,
                deadline: TimestampMs(deadline),
            },
            TimestampMs(now),
        )
        .unwrap()
    };
    let checks = value["checks"].as_array().unwrap();
    let fresh = confirm(
        checks[0]["now"].as_u64().unwrap(),
        checks[0]["deadline"].as_u64().unwrap(),
        &buffer,
    );
    assert_eq!(fresh.confirmation, EffectConfirmation::Confirmed);
    assert_eq!(
        fresh.observation.unwrap().generation,
        value["expected_confirmed_generation"].as_u64().unwrap()
    );
    let expired = confirm(
        checks[1]["now"].as_u64().unwrap(),
        checks[1]["deadline"].as_u64().unwrap(),
        &buffer,
    );
    assert_eq!(expired.confirmation, EffectConfirmation::NotObserved);
    let second = &value["observations"][1];
    buffer
        .record(
            state_observation(
                second["generation"].as_u64().unwrap(),
                second["observed_at"].as_u64().unwrap(),
                second["fresh_until"].as_u64().unwrap(),
                second["state"].as_bool().unwrap(),
            ),
            TimestampMs(150),
        )
        .unwrap();
    let contradicted = confirm(
        checks[2]["now"].as_u64().unwrap(),
        checks[2]["deadline"].as_u64().unwrap(),
        &buffer,
    );
    assert_eq!(contradicted.confirmation, EffectConfirmation::Contradicted);
    assert_eq!(
        contradicted.observation.unwrap().generation,
        value["expected_contradicted_generation"].as_u64().unwrap()
    );
    let deadline = confirm(
        checks[3]["now"].as_u64().unwrap(),
        checks[3]["deadline"].as_u64().unwrap(),
        &buffer,
    );
    assert_eq!(deadline.confirmation, EffectConfirmation::Unknown);
}

#[test]
fn bounded_control_lanes_under_observer_backpressure_vector() {
    let value = vector("bounded-control-lanes");
    let frame_request = RequestVector::from_value(&value["frame_request"]).request();
    let mut subscription = FrameSubscription::subscribe(frame_request, TimestampMs(90)).unwrap();
    for sequence in value["frame_sequences"].as_array().unwrap() {
        let sequence = sequence.as_u64().unwrap();
        subscription
            .ingest(
                &frame_key(),
                frame_metadata(sequence, 100 + sequence, 100, false),
                TimestampMs(100 + sequence),
            )
            .unwrap();
    }
    // The observer deliberately does not drain this queue.
    assert_eq!(subscription.snapshot().queued_frames, 1);
    let config_json = &value["control_config"];
    let config = ControlLaneConfig {
        maximum_control: config_json["maximum_control"].as_u64().unwrap() as usize,
        maximum_heartbeat: config_json["maximum_heartbeat"].as_u64().unwrap() as usize,
        maximum_audit: config_json["maximum_audit"].as_u64().unwrap() as usize,
        maximum_fence: config_json["maximum_fence"].as_u64().unwrap() as usize,
    };
    let mut lane = ControlLane::with_config(config);
    let operation = || OperationId::new("00000000-0000-0000-0000-000000000002").unwrap();
    let outcomes = [
        lane.enqueue(ControlSignal::Control {
            operation_id: operation(),
            at: TimestampMs(110),
        }),
        lane.enqueue(ControlSignal::Heartbeat {
            at: TimestampMs(111),
        }),
        lane.enqueue(ControlSignal::Audit {
            record: Box::new(audit_record(1)),
        }),
        lane.enqueue(ControlSignal::Fence {
            fence_epoch: FenceEpoch::new(4),
            at: TimestampMs(112),
        }),
    ];
    assert!(
        outcomes
            .iter()
            .all(|outcome| *outcome == Ok(EnqueueOutcome::Accepted))
    );
    assert_eq!(
        lane.enqueue(ControlSignal::Control {
            operation_id: operation(),
            at: TimestampMs(113),
        }),
        Ok(EnqueueOutcome::QueueFull)
    );
    assert_eq!(
        lane.enqueue(ControlSignal::Fence {
            fence_epoch: FenceEpoch::new(5),
            at: TimestampMs(114),
        }),
        Ok(EnqueueOutcome::QueueFull)
    );
    assert_eq!(
        lane.enqueue(ControlSignal::Heartbeat {
            at: TimestampMs(115),
        }),
        Ok(EnqueueOutcome::Coalesced)
    );
    let snapshot = lane.snapshot();
    assert_eq!(snapshot.queued_heartbeat, 1);
    assert_eq!(snapshot.coalesced_heartbeats, 1);
    let order: Vec<_> =
        std::iter::from_fn(|| lane.pop_next().map(|signal| signal.class())).collect();
    assert_eq!(
        order,
        vec![
            ControlClass::Fence,
            ControlClass::Control,
            ControlClass::Heartbeat,
            ControlClass::Audit,
        ]
    );
    assert_eq!(subscription.snapshot().queued_frames, 1);
}

#[test]
fn sensitive_artifact_temporal_vector() {
    let value = vector("sensitive-artifacts-temporal");
    let mut registry = SensitiveArtifactRegistry::default();
    let screenshot = &value["screenshot"];
    let ocr = &value["ocr"];
    registry
        .admit(
            &artifact_grant(
                ArtifactKind::Screenshot,
                screenshot["allow_remote"].as_bool().unwrap(),
                1000,
            ),
            artifact_descriptor(
                screenshot["artifact_id"].as_str().unwrap(),
                ArtifactKind::Screenshot,
                screenshot["observed_at"].as_u64().unwrap(),
                screenshot["captured_at"].as_u64().unwrap(),
                screenshot["generation"].as_u64().unwrap(),
                screenshot["byte_len"].as_u64().unwrap(),
            ),
            TimestampMs(100),
        )
        .unwrap();
    registry
        .admit(
            &artifact_grant(
                ArtifactKind::OcrText,
                ocr["allow_remote"].as_bool().unwrap(),
                1000,
            ),
            artifact_descriptor(
                ocr["artifact_id"].as_str().unwrap(),
                ArtifactKind::OcrText,
                ocr["observed_at"].as_u64().unwrap(),
                ocr["captured_at"].as_u64().unwrap(),
                ocr["generation"].as_u64().unwrap(),
                ocr["byte_len"].as_u64().unwrap(),
            ),
            TimestampMs(105),
        )
        .unwrap();
    assert!(
        registry
            .link_temporally(
                &mgo_observation::ArtifactId::new("shot-a").unwrap(),
                &mgo_observation::ArtifactId::new("ocr-a").unwrap(),
                10,
                TimestampMs(110),
            )
            .is_ok()
    );
    assert_eq!(
        error_name(
            registry
                .authorize_read(
                    &mgo_observation::ArtifactId::new("shot-a").unwrap(),
                    &scope(),
                    true,
                    TimestampMs(110),
                )
                .unwrap_err()
        ),
        value["expected"]["remote_read_without_explicit_grant"]
            .as_str()
            .unwrap()
    );
    let mismatched = &value["mismatched_ocr"];
    registry
        .admit(
            &artifact_grant(ArtifactKind::OcrText, false, 1000),
            artifact_descriptor(
                mismatched["artifact_id"].as_str().unwrap(),
                ArtifactKind::OcrText,
                mismatched["observed_at"].as_u64().unwrap(),
                mismatched["captured_at"].as_u64().unwrap(),
                mismatched["generation"].as_u64().unwrap(),
                mismatched["byte_len"].as_u64().unwrap(),
            ),
            TimestampMs(105),
        )
        .unwrap();
    assert_eq!(
        error_name(
            registry
                .link_temporally(
                    &mgo_observation::ArtifactId::new("shot-a").unwrap(),
                    &mgo_observation::ArtifactId::new("ocr-b").unwrap(),
                    10,
                    TimestampMs(110),
                )
                .unwrap_err()
        ),
        value["expected"]["mismatched_generation_link"]
            .as_str()
            .unwrap()
    );
    assert_eq!(
        error_name(
            registry
                .authorize_read(
                    &mgo_observation::ArtifactId::new("shot-a").unwrap(),
                    &scope(),
                    false,
                    TimestampMs(1000),
                )
                .unwrap_err()
        ),
        value["expected"]["expired_read"].as_str().unwrap()
    );
}

#[test]
fn remote_observation_default_deny_vector() {
    let value = vector("remote-observation-default-deny");
    let classes: BTreeSet<_> = value["grant"]["classes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|class| serde_json::from_value(class.clone()).unwrap())
        .collect();
    let grant = RemoteObservationGrant {
        grant_id: value["grant"]["grant_id"].as_str().unwrap().into(),
        scope: scope(),
        classes,
        granted_by: ActorId::new("actor-a").unwrap(),
        policy_revision: 1,
        expires_at: TimestampMs(value["grant"]["expires_at"].as_u64().unwrap()),
        evidence: evidence(100),
    };
    assert_eq!(
        error_name(
            RemoteObservationGuard::new(grant.clone(), RemoteObservationPolicy::default())
                .unwrap_err()
        ),
        value["expected"]["default_policy_grant_construction"]
            .as_str()
            .unwrap()
    );
    let policy = RemoteObservationPolicy {
        allowed_classes: [
            RemoteObservationClass::Frame,
            RemoteObservationClass::Screenshot,
        ]
        .into_iter()
        .collect(),
        ..RemoteObservationPolicy::default()
    };
    let mut guard = RemoteObservationGuard::new(grant, policy).unwrap();
    assert!(
        guard
            .authorize(RemoteObservationClass::Frame, &scope(), TimestampMs(110))
            .is_ok()
    );
    assert_eq!(
        error_name(
            guard
                .authorize(RemoteObservationClass::UiTree, &scope(), TimestampMs(110))
                .unwrap_err()
        ),
        value["expected"]["ui_tree_without_class_grant"]
            .as_str()
            .unwrap()
    );
    let mut artifacts = SensitiveArtifactRegistry::default();
    artifacts
        .admit(
            &artifact_grant(ArtifactKind::Screenshot, false, 1000),
            artifact_descriptor("shot-local", ArtifactKind::Screenshot, 100, 1000, 1, 4096),
            TimestampMs(100),
        )
        .unwrap();
    assert_eq!(
        error_name(
            guard
                .authorize_artifact(
                    RemoteObservationClass::Screenshot,
                    &mgo_observation::ArtifactId::new("shot-local").unwrap(),
                    &scope(),
                    &mut artifacts,
                    TimestampMs(110),
                )
                .unwrap_err()
        ),
        value["expected"]["screenshot_without_artifact_remote_grant"]
            .as_str()
            .unwrap()
    );
    artifacts
        .admit(
            &artifact_grant(ArtifactKind::Screenshot, true, 1000),
            artifact_descriptor("shot-remote", ArtifactKind::Screenshot, 100, 1000, 1, 4096),
            TimestampMs(100),
        )
        .unwrap();
    assert!(
        guard
            .authorize_artifact(
                RemoteObservationClass::Screenshot,
                &mgo_observation::ArtifactId::new("shot-remote").unwrap(),
                &scope(),
                &mut artifacts,
                TimestampMs(110),
            )
            .is_ok()
    );
    guard.revoke();
    assert_eq!(
        error_name(
            guard
                .authorize(RemoteObservationClass::Frame, &scope(), TimestampMs(110))
                .unwrap_err()
        ),
        value["expected"]["revoked_grant"].as_str().unwrap()
    );
}

#[test]
fn ui_cache_and_invalidation_history_are_bounded() {
    let config = UiTreeCacheConfig {
        maximum_ttl_ms: 100,
        maximum_snapshots: 1,
        maximum_invalidations: 1,
        maximum_scopes: 2,
        maximum_history_bytes: 4096,
    };
    let mut cache = UiTreeCache::with_config(config);
    let first = scoped_tree(
        "tree-a",
        (1, 1, 10),
        "node-a",
        "stable-a",
        "button",
        DeviceBounds {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        },
    );
    cache.insert(first, TimestampMs(10)).unwrap();
    let reference = cache
        .latest(&scope(), &id("tree-a"), TimestampMs(10))
        .unwrap()
        .reference(&id("node-a"), TimestampMs(100))
        .unwrap();
    let mut other_scope = scope();
    other_scope.target_id = "target-b".into();
    let mut second = scoped_tree(
        "tree-b",
        (1, 1, 11),
        "node-b",
        "stable-b",
        "button",
        DeviceBounds {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        },
    );
    second.scope = other_scope.clone();
    cache.insert(second, TimestampMs(11)).unwrap();
    assert!(matches!(
        cache.resolve(&reference, UiRevision::new(1), TimestampMs(11)),
        Err(ObservationError::Stale)
    ));
    for revision in [1, 2] {
        let event = TreeInvalidated {
            tree_id: id("tree-b"),
            device_id: id("device-a"),
            session_id: id("session-a"),
            invalidated_revision: UiRevision::new(revision),
            reason: mgo_core::phase1::observation::TreeInvalidationReason::ExplicitRefresh,
            invalidated_at: TimestampMs(20 + revision),
            replacement_revision: None,
        };
        cache
            .invalidate(&event, TimestampMs(20 + revision))
            .unwrap();
    }
    assert_eq!(cache.invalidations().count(), 1);
}

#[test]
fn state_artifact_and_surface_stores_are_bounded_and_scoped() {
    let mut states =
        StateObservationBuffer::with_config(StateObservationBufferConfig { maximum_streams: 1 });
    states
        .record(state_observation(1, 100, 200, true), TimestampMs(100))
        .unwrap();
    let mut other = state_observation(1, 101, 201, false);
    other.stream_id = "other".into();
    states.record(other, TimestampMs(101)).unwrap();
    assert!(matches!(
        states.get(&scope(), "focused", TimestampMs(101)),
        Err(ObservationError::Stale)
    ));

    let mut artifacts = SensitiveArtifactRegistry::new(1, 8192);
    artifacts
        .admit(
            &artifact_grant(ArtifactKind::Screenshot, false, 1000),
            artifact_descriptor("shot-1", ArtifactKind::Screenshot, 100, 1000, 1, 4096),
            TimestampMs(100),
        )
        .unwrap();
    assert_eq!(
        artifacts
            .admit(
                &artifact_grant(ArtifactKind::Screenshot, false, 1000),
                artifact_descriptor("shot-2", ArtifactKind::Screenshot, 100, 1000, 1, 4096),
                TimestampMs(100),
            )
            .unwrap_err(),
        ObservationError::PolicyLimitExceeded
    );
    assert_eq!(artifacts.revoke_scope(&scope()), 1);
    assert!(artifacts.is_empty());

    let mut surfaces = mgo_observation::SurfaceRegistry::new(1);
    surfaces.register(id("surface-a"), scope(), 1).unwrap();
    surfaces
        .validate(&id("surface-a"), &scope(), Some(1))
        .unwrap();
    let mut wrong_scope = scope();
    wrong_scope.fence_epoch = FenceEpoch::new(4);
    assert_eq!(
        surfaces.validate(&id("surface-a"), &wrong_scope, None),
        Err(ObservationError::ScopeMismatch)
    );
    assert_eq!(surfaces.revoke_scope(&scope()), 1);
    assert!(matches!(
        surfaces.validate(&id("surface-a"), &scope(), None),
        Err(ObservationError::Stale)
    ));
}

#[test]
fn invalidation_floor_survives_eviction_and_scope_eviction_is_bounded() {
    let config = UiTreeCacheConfig {
        maximum_ttl_ms: 100,
        maximum_snapshots: 1,
        maximum_invalidations: 4,
        maximum_scopes: 1,
        maximum_history_bytes: 4096,
    };
    let mut cache = UiTreeCache::with_config(config);
    cache
        .insert(
            scoped_tree(
                "tree-a",
                (1, 1, 10),
                "node-a",
                "stable-a",
                "button",
                DeviceBounds {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 10,
                },
            ),
            TimestampMs(10),
        )
        .unwrap();
    let event = TreeInvalidated {
        tree_id: id("tree-a"),
        device_id: id("device-a"),
        session_id: id("session-a"),
        invalidated_revision: UiRevision::new(1),
        reason: mgo_core::phase1::observation::TreeInvalidationReason::ExplicitRefresh,
        invalidated_at: TimestampMs(11),
        replacement_revision: None,
    };
    cache.invalidate(&event, TimestampMs(11)).unwrap();
    assert_eq!(
        cache
            .insert(
                scoped_tree(
                    "tree-a",
                    (1, 1, 12),
                    "node-a",
                    "stable-a",
                    "button",
                    DeviceBounds {
                        x: 0,
                        y: 0,
                        width: 10,
                        height: 10,
                    },
                ),
                TimestampMs(12),
            )
            .unwrap_err(),
        ObservationError::TreeInvalidated
    );
    cache
        .insert(
            scoped_tree(
                "tree-a",
                (1, 2, 13),
                "node-a",
                "stable-a",
                "button",
                DeviceBounds {
                    x: 0,
                    y: 0,
                    width: 10,
                    height: 10,
                },
            ),
            TimestampMs(13),
        )
        .unwrap();
    let mut other_scope = scope();
    other_scope.target_id = "target-b".into();
    let mut other = scoped_tree(
        "tree-b",
        (1, 1, 14),
        "node-b",
        "stable-b",
        "button",
        DeviceBounds {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        },
    );
    other.scope = other_scope;
    cache.insert(other, TimestampMs(14)).unwrap();
    assert!(matches!(
        cache.latest(&scope(), &id("tree-a"), TimestampMs(14)),
        Err(ObservationError::Stale)
    ));
}

#[test]
fn invalidated_tree_values_are_revalidated_at_cache_boundary() {
    let mut cache = UiTreeCache::default();
    let mut tree = scoped_tree(
        "tree-a",
        (1, 1, 10),
        "node-a",
        "stable-a",
        "button",
        DeviceBounds {
            x: 0,
            y: 0,
            width: 10,
            height: 10,
        },
    );
    tree.elements[0].role = "link".into();
    assert_eq!(
        cache.insert(tree, TimestampMs(10)).unwrap_err(),
        ObservationError::InvalidRequest
    );
}

#[test]
fn codec_gpu_and_surface_seams_use_only_opaque_handles() {
    struct MockCodec;

    impl mgo_observation::CodecPort for MockCodec {
        fn describe(&self, _format_id: &str) -> Option<mgo_observation::CodecDescriptor> {
            Some(mgo_observation::CodecDescriptor {
                format_id: "mock-codec".into(),
                maximum_width: 2,
                maximum_height: 2,
                maximum_frame_bytes: 1024,
                gpu: mgo_observation::GpuCapabilities {
                    available: false,
                    hardware_decode: false,
                    zero_copy_surface: false,
                },
            })
        }

        fn decode(
            &self,
            lease: &QueuedFrame,
            sink: &mut dyn mgo_observation::DecodedFrameSink,
        ) -> mgo_observation::ObservationResult<()> {
            sink.present(
                DecodedFrameHandle::new(format!("decoded-{}", lease.token.sequence))?,
                lease.metadata.clone(),
            );
            Ok(())
        }
    }

    struct Sink(Vec<DecodedFrameHandle>);

    impl mgo_observation::DecodedFrameSink for Sink {
        fn present(
            &mut self,
            handle: DecodedFrameHandle,
            _metadata: mgo_core::phase1::observation::FrameMetadata,
        ) {
            self.0.push(handle);
        }
    }

    struct MockGpu;

    impl GpuPort for MockGpu {
        fn capabilities(&self) -> mgo_observation::GpuCapabilities {
            mgo_observation::GpuCapabilities {
                available: false,
                hardware_decode: false,
                zero_copy_surface: false,
            }
        }

        fn acquire_surface(
            &mut self,
            token: SurfaceTokenId,
            generation: u64,
        ) -> mgo_observation::ObservationResult<GpuSurfaceLease> {
            Ok(GpuSurfaceLease {
                surface_token_id: token,
                surface_generation: generation,
                decoded_handle: None,
            })
        }

        fn release(&mut self, _lease: &GpuSurfaceLease) -> mgo_observation::ObservationResult<()> {
            Ok(())
        }
    }

    let mut subscription =
        FrameSubscription::subscribe(RequestVector::default().request(), TimestampMs(90)).unwrap();
    subscription
        .ingest(
            &frame_key(),
            frame_metadata(1, 100, 100, false),
            TimestampMs(100),
        )
        .unwrap();
    let lease = subscription.take_next(TimestampMs(100)).unwrap();
    let codec = MockCodec;
    assert_eq!(
        codec.describe("mock-codec").unwrap().format_id,
        "mock-codec"
    );
    let mut sink = Sink(Vec::new());
    codec.decode(&lease, &mut sink).unwrap();
    assert_eq!(sink.0, vec![DecodedFrameHandle::new("decoded-1").unwrap()]);
    let mut gpu = MockGpu;
    let surface = gpu.acquire_surface(id("surface-a"), 1).unwrap();
    assert_eq!(surface.surface_generation, 1);
    gpu.release(&surface).unwrap();
    assert!(!gpu.capabilities().available);
}

#[test]
fn manifest_lists_all_source_vectors() {
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(format!(
            "{}/tests/vectors/manifest.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap();
    let files: BTreeSet<_> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap().to_string())
        .collect();
    assert_eq!(files.len(), 8);
    assert!(files.contains("frame-backpressure.json"));
    assert!(files.contains("remote-observation-default-deny.json"));
    assert_eq!(manifest["schema"], "mgo.observation.vector-manifest.v1");
    assert_eq!(manifest["evidence_level"], "L0/L1 mock-only");
    assert_eq!(json!(manifest["item_97_done"]), json!(false));
}
