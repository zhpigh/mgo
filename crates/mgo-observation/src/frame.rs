use std::collections::VecDeque;

use mgo_core::phase1::{
    error::ContractError,
    identity::{BootId, TimestampMs},
    observation::{
        BackpressurePolicy, FrameCreditGrant, FrameDeliveryToken, FrameDrop, FrameDropReason,
        FrameMetadata, FrameSubscriptionKey, FrameSubscriptionRequest, validate_frame_metadata,
        validate_frame_subscription,
    },
};
use serde::{Deserialize, Serialize};

use crate::error::{ObservationError, ObservationResult};

const MAX_FRAME_DROPS_RETAINED: usize = 32;
const MAX_CREDIT_BALANCE: u32 = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueuedFrame {
    pub token: FrameDeliveryToken,
    pub metadata: FrameMetadata,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameSubscriptionStats {
    pub accepted_frames: u64,
    pub dropped_frames: u64,
    pub dropped_bytes: u64,
    pub discontinuities: u64,
    pub stale_frames_cleared: u64,
    pub teardown_count: u64,
    pub last_drops: Vec<FrameDrop>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameIngestOutcome {
    Queued {
        sequence: u64,
        evicted: u64,
    },
    Dropped {
        sequence: u64,
        reason: FrameDropReason,
    },
    Discontinuity {
        sequence: u64,
        cleared: u64,
        queued: bool,
    },
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameQueueSnapshot {
    pub key: FrameSubscriptionKey,
    pub policy: BackpressurePolicy,
    pub queued_frames: u32,
    pub queued_bytes: u64,
    pub available_credits: u32,
    pub credit_generation: u64,
    pub closed: bool,
    pub stats: FrameSubscriptionStats,
}

/// Deterministic bounded frame queue. It stores metadata and opaque delivery
/// tokens only; encoded bytes remain owned by the media pipeline.
#[derive(Debug, Clone)]
pub struct FrameSubscription {
    request: FrameSubscriptionRequest,
    credit_generation: u64,
    credits: u32,
    credits_expires_at: TimestampMs,
    last_sequence: Option<u64>,
    capture_clock_id: Option<BootId>,
    queue: VecDeque<QueuedFrame>,
    queued_bytes: u64,
    closed: Option<FrameDropReason>,
    stats: FrameSubscriptionStats,
}

impl FrameSubscription {
    pub fn subscribe(
        request: FrameSubscriptionRequest,
        now: TimestampMs,
    ) -> ObservationResult<Self> {
        validate_frame_subscription(&request).map_err(map_contract_error)?;
        if request.max_queued_frames > 4_096
            || request.max_queued_bytes > 512 * 1024 * 1024
            || request.max_frame_age_ms > 24 * 60 * 60 * 1_000
        {
            return Err(ObservationError::PolicyLimitExceeded);
        }
        let credits_expires_at = TimestampMs(
            now.0
                .checked_add(request.max_frame_age_ms)
                .ok_or(ObservationError::Overflow)?,
        );
        let credits = request.initial_credits.min(MAX_CREDIT_BALANCE);
        if credits != request.initial_credits {
            return Err(ObservationError::PolicyLimitExceeded);
        }
        Ok(Self {
            request,
            credit_generation: 1,
            credits,
            credits_expires_at,
            last_sequence: None,
            capture_clock_id: None,
            queue: VecDeque::new(),
            queued_bytes: 0,
            closed: None,
            stats: FrameSubscriptionStats::default(),
        })
    }

    pub fn key(&self) -> &FrameSubscriptionKey {
        &self.request.key
    }

    pub fn stats(&self) -> &FrameSubscriptionStats {
        &self.stats
    }

    pub fn snapshot(&self) -> FrameQueueSnapshot {
        FrameQueueSnapshot {
            key: self.request.key.clone(),
            policy: self.request.policy,
            queued_frames: self.queue.len() as u32,
            queued_bytes: self.queued_bytes,
            available_credits: self.credits,
            credit_generation: self.credit_generation,
            closed: self.closed.is_some(),
            stats: self.stats.clone(),
        }
    }

    pub fn grant_credits(
        &mut self,
        grant: &FrameCreditGrant,
        now: TimestampMs,
    ) -> ObservationResult<()> {
        if self.closed.is_some() {
            return Err(ObservationError::StreamClosed);
        }
        if grant.key != self.request.key
            || grant.credits == 0
            || grant.credit_generation <= self.credit_generation
            || grant.expires_at <= now
        {
            return Err(ObservationError::InvalidCredit);
        }
        let new_balance = self
            .credits
            .checked_add(grant.credits)
            .filter(|balance| *balance <= MAX_CREDIT_BALANCE)
            .ok_or(ObservationError::PolicyLimitExceeded)?;
        // A new generation authorizes only future deliveries. Previously
        // queued tokens must not become usable merely because credits arrived.
        self.clear_queue(FrameDropReason::CreditExhausted, now);
        self.credits = new_balance;
        self.credit_generation = grant.credit_generation;
        self.credits_expires_at = grant.expires_at;
        Ok(())
    }

    pub fn ingest(
        &mut self,
        key: &FrameSubscriptionKey,
        metadata: FrameMetadata,
        now: TimestampMs,
    ) -> ObservationResult<FrameIngestOutcome> {
        let sequence = metadata.sequence;
        if self.closed.is_some() {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::StreamClosed,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Closed);
        }
        if key != &self.request.key {
            return Err(ObservationError::ScopeMismatch);
        }
        validate_frame_metadata(&metadata).map_err(map_contract_error)?;
        if now < metadata.evidence.observed_at
            || now.0.saturating_sub(metadata.evidence.observed_at.0) > self.request.max_frame_age_ms
        {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::StaleFrame,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Dropped {
                sequence,
                reason: FrameDropReason::StaleFrame,
            });
        }
        if let Some(clock) = &self.capture_clock_id
            && clock != &metadata.capture_clock_id
        {
            self.close(FrameDropReason::BackendGenerationChanged, now);
            return Ok(FrameIngestOutcome::Closed);
        }
        if self
            .last_sequence
            .is_some_and(|previous| sequence <= previous)
        {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::StaleFrame,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Dropped {
                sequence,
                reason: FrameDropReason::StaleFrame,
            });
        }

        let mut cleared = 0;
        if metadata.discontinuity {
            self.stats.discontinuities = self.stats.discontinuities.saturating_add(1);
            cleared = self.clear_queue(FrameDropReason::StaleFrame, now);
            self.stats.stale_frames_cleared =
                self.stats.stale_frames_cleared.saturating_add(cleared);
        } else if let Some(previous) = self.last_sequence
            && sequence > previous.saturating_add(1)
        {
            let first_missing = previous.saturating_add(1);
            let last_missing = sequence - 1;
            let missing = last_missing - first_missing + 1;
            self.record_drop(
                first_missing,
                last_missing,
                missing,
                FrameDropReason::StaleFrame,
                now,
                0,
            );
            self.stats.discontinuities = self.stats.discontinuities.saturating_add(1);
        }
        self.last_sequence = Some(sequence);
        self.capture_clock_id = Some(metadata.capture_clock_id.clone());

        if metadata.byte_len > self.request.max_queued_bytes {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::PolicyLimitExceeded,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Dropped {
                sequence,
                reason: FrameDropReason::PolicyLimitExceeded,
            });
        }
        if self.credits == 0 || now >= self.credits_expires_at {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::CreditExhausted,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Dropped {
                sequence,
                reason: FrameDropReason::CreditExhausted,
            });
        }

        let mut evicted = 0;
        while self.queue.len() >= self.request.max_queued_frames as usize
            || self.queued_bytes.saturating_add(metadata.byte_len) > self.request.max_queued_bytes
        {
            if self.request.policy == BackpressurePolicy::CreditBased || self.queue.is_empty() {
                self.record_drop(
                    sequence,
                    sequence,
                    1,
                    FrameDropReason::QueueFull,
                    now,
                    metadata.byte_len,
                );
                return Ok(FrameIngestOutcome::Dropped {
                    sequence,
                    reason: FrameDropReason::QueueFull,
                });
            }
            let removed = self.queue.pop_front().expect("queue checked non-empty");
            self.queued_bytes = self.queued_bytes.saturating_sub(removed.token.byte_len);
            self.record_drop(
                removed.token.sequence,
                removed.token.sequence,
                1,
                FrameDropReason::SlowConsumer,
                now,
                removed.token.byte_len,
            );
            evicted += 1;
        }

        let freshness_expiry = TimestampMs(
            metadata
                .evidence
                .observed_at
                .0
                .checked_add(self.request.max_frame_age_ms)
                .ok_or(ObservationError::Overflow)?,
        );
        // A later credit grant may extend credit validity, but it cannot make
        // an individual frame fresh beyond the subscription's age policy.
        let expires_at = freshness_expiry;
        if expires_at <= now {
            self.record_drop(
                sequence,
                sequence,
                1,
                FrameDropReason::StaleFrame,
                now,
                metadata.byte_len,
            );
            return Ok(FrameIngestOutcome::Dropped {
                sequence,
                reason: FrameDropReason::StaleFrame,
            });
        }
        let token = FrameDeliveryToken {
            key: self.request.key.clone(),
            sequence,
            credit_generation: self.credit_generation,
            byte_len: metadata.byte_len,
            surface_token_id: self.request.surface_token_id.clone(),
            expires_at,
        };
        self.credits -= 1;
        self.queued_bytes = self.queued_bytes.saturating_add(metadata.byte_len);
        self.queue.push_back(QueuedFrame { token, metadata });
        self.stats.accepted_frames = self.stats.accepted_frames.saturating_add(1);
        if self
            .queue
            .back()
            .is_some_and(|frame| frame.metadata.discontinuity)
        {
            Ok(FrameIngestOutcome::Discontinuity {
                sequence,
                cleared,
                queued: true,
            })
        } else {
            Ok(FrameIngestOutcome::Queued { sequence, evicted })
        }
    }

    pub fn newest_preview(&mut self, now: TimestampMs) -> Option<&QueuedFrame> {
        self.prune_expired(now);
        self.queue.back()
    }

    pub fn take_next(&mut self, now: TimestampMs) -> Option<QueuedFrame> {
        self.prune_expired(now);
        let frame = self.queue.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(frame.token.byte_len);
        Some(frame)
    }

    pub fn validate_token(
        &mut self,
        token: &FrameDeliveryToken,
        now: TimestampMs,
    ) -> ObservationResult<()> {
        self.prune_expired(now);
        if token.key != self.request.key || self.closed.is_some() {
            return Err(ObservationError::Stale);
        }
        if self.queue.iter().any(|frame| frame.token == *token) {
            Ok(())
        } else {
            Err(ObservationError::Stale)
        }
    }

    /// Teardown invalidates all outstanding delivery tokens and is idempotent.
    pub fn close(&mut self, reason: FrameDropReason, now: TimestampMs) -> bool {
        if self.closed.is_some() {
            return false;
        }
        self.clear_queue(reason, now);
        self.closed = Some(reason);
        self.credits = 0;
        self.stats.teardown_count = self.stats.teardown_count.saturating_add(1);
        true
    }

    pub fn closed_reason(&self) -> Option<FrameDropReason> {
        self.closed
    }

    fn prune_expired(&mut self, now: TimestampMs) {
        while self.queue.front().is_some_and(|frame| {
            frame.token.expires_at <= now
                || now < frame.metadata.evidence.observed_at
                || now.0.saturating_sub(frame.metadata.evidence.observed_at.0)
                    > self.request.max_frame_age_ms
        }) {
            if let Some(frame) = self.queue.pop_front() {
                self.queued_bytes = self.queued_bytes.saturating_sub(frame.token.byte_len);
                self.record_drop(
                    frame.token.sequence,
                    frame.token.sequence,
                    1,
                    FrameDropReason::StaleFrame,
                    now,
                    frame.token.byte_len,
                );
            }
        }
    }

    fn clear_queue(&mut self, reason: FrameDropReason, now: TimestampMs) -> u64 {
        let mut cleared = 0;
        while let Some(frame) = self.queue.pop_front() {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.token.byte_len);
            self.record_drop(
                frame.token.sequence,
                frame.token.sequence,
                1,
                reason,
                now,
                frame.token.byte_len,
            );
            cleared += 1;
        }
        self.queued_bytes = 0;
        cleared
    }

    fn record_drop(
        &mut self,
        first_sequence: u64,
        last_sequence: u64,
        count: u64,
        reason: FrameDropReason,
        now: TimestampMs,
        byte_len: u64,
    ) {
        self.stats.dropped_frames = self.stats.dropped_frames.saturating_add(count);
        self.stats.dropped_bytes = self.stats.dropped_bytes.saturating_add(byte_len);
        if self.stats.last_drops.len() == MAX_FRAME_DROPS_RETAINED {
            self.stats.last_drops.remove(0);
        }
        self.stats.last_drops.push(FrameDrop {
            first_sequence,
            last_sequence,
            count,
            reason,
            observed_at: now,
        });
    }
}

fn map_contract_error(error: ContractError) -> ObservationError {
    match error {
        ContractError::InvalidFrameCredit => ObservationError::InvalidCredit,
        ContractError::InvalidRequest | ContractError::InvalidId => {
            ObservationError::InvalidRequest
        }
        _ => ObservationError::InvalidRequest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        capability::{EvidenceKind, EvidenceReference, Sha256},
        identity::{
            DeviceId, EvidenceId, MonotonicMillis, SessionId, StreamId, SubscriptionId,
            SurfaceTokenId, TransformGeneration,
        },
        observation::{DisplayTransform, ScreenRotation},
    };

    const NOW: TimestampMs = TimestampMs(10_000);
    const AGE_MS: u64 = 5_000;

    fn key() -> FrameSubscriptionKey {
        FrameSubscriptionKey {
            device_id: DeviceId::new("frame-device").unwrap(),
            session_id: SessionId::new("frame-session").unwrap(),
            stream_id: StreamId::new("frame-stream").unwrap(),
            subscription_id: SubscriptionId::new("subscription-1").unwrap(),
        }
    }

    fn other_key() -> FrameSubscriptionKey {
        FrameSubscriptionKey {
            subscription_id: SubscriptionId::new("subscription-2").unwrap(),
            ..key()
        }
    }

    fn request(
        policy: BackpressurePolicy,
        credits: u32,
        max_frames: u32,
        max_bytes: u64,
        max_age_ms: u64,
    ) -> FrameSubscriptionRequest {
        FrameSubscriptionRequest {
            key: key(),
            policy,
            initial_credits: credits,
            max_queued_frames: max_frames,
            max_queued_bytes: max_bytes,
            max_frame_age_ms: max_age_ms,
            surface_token_id: SurfaceTokenId::new("surface-1").unwrap(),
        }
    }

    fn subscribe(
        credits: u32,
        max_frames: u32,
        max_bytes: u64,
        max_age_ms: u64,
    ) -> FrameSubscription {
        FrameSubscription::subscribe(
            request(
                BackpressurePolicy::NewestFramePreferred,
                credits,
                max_frames,
                max_bytes,
                max_age_ms,
            ),
            NOW,
        )
        .unwrap()
    }

    fn evidence(observed_at: TimestampMs) -> EvidenceReference {
        EvidenceReference {
            evidence_id: EvidenceId::new("evidence-frame").unwrap(),
            kind: EvidenceKind::MockContract,
            source: "mgo-observation-frame-tests".into(),
            source_version: "1".into(),
            observed_at,
            hash: Sha256::from_bytes([7; 32]),
            interpretation: "deterministic mock frame metadata".into(),
        }
    }

    fn metadata(
        sequence: u64,
        observed_at: TimestampMs,
        byte_len: u64,
        discontinuity: bool,
    ) -> FrameMetadata {
        FrameMetadata {
            sequence,
            capture_clock_id: BootId::new("boot-frame").unwrap(),
            captured_at: MonotonicMillis(observed_at.0),
            width: 8,
            height: 8,
            pixel_format: "rgba8888".into(),
            codec_format: "mock".into(),
            orientation: ScreenRotation::Degrees0,
            display_transform: DisplayTransform {
                generation: TransformGeneration::new(1),
                rotation: ScreenRotation::Degrees0,
                device_width: 1_080,
                device_height: 1_920,
                viewport_width: 1_080,
                viewport_height: 1_920,
                offset_x: 0,
                offset_y: 0,
            },
            keyframe: true,
            discontinuity,
            byte_len,
            evidence: evidence(observed_at),
        }
    }

    #[test]
    fn frame_metadata_preserves_sequence_and_redacts_bytes() {
        let mut subscription = subscribe(8, 8, 4_096, AGE_MS);
        for sequence in 1..=3u64 {
            assert_eq!(
                subscription
                    .ingest(&key(), metadata(sequence, NOW, 16, false), NOW)
                    .unwrap(),
                FrameIngestOutcome::Queued {
                    sequence,
                    evicted: 0,
                }
            );
        }

        let snapshot = subscription.snapshot();
        assert_eq!(snapshot.queued_frames, 3);
        assert_eq!(snapshot.queued_bytes, 48);
        assert_eq!(snapshot.stats.accepted_frames, 3);
        assert!(!snapshot.closed);

        let marker = "recognisable-frame-payload";
        let first = subscription.take_next(NOW).unwrap();
        assert_eq!(first.token.sequence, 1);
        assert_eq!(first.metadata.sequence, 1);
        assert_eq!(first.token.byte_len, 16);
        assert_eq!(first.token.expires_at, TimestampMs(NOW.0 + AGE_MS));
        assert_eq!(first.metadata.evidence.observed_at, NOW);

        let debug = format!("{first:?}");
        assert!(!debug.contains(marker));
        let serialized = serde_json::to_string(&first).unwrap();
        assert!(!serialized.contains(marker));
        assert!(!serialized.contains("\"bytes\""));
        assert!(!serialized.contains("\"payload\""));
        assert!(serialized.contains("\"sequence\":1"));

        assert_eq!(subscription.take_next(NOW).unwrap().token.sequence, 2);
        assert_eq!(subscription.take_next(NOW).unwrap().token.sequence, 3);
        assert!(subscription.take_next(NOW).is_none());
    }

    #[test]
    fn frame_sequence_rejects_future_duplicate_and_gapped_metadata() {
        let mut subscription = subscribe(8, 8, 4_096, AGE_MS);

        assert_eq!(
            subscription
                .ingest(&key(), metadata(1, TimestampMs(NOW.0 + 1), 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 1,
                reason: FrameDropReason::StaleFrame,
            }
        );
        assert_eq!(
            subscription
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );
        assert_eq!(
            subscription
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 1,
                reason: FrameDropReason::StaleFrame,
            }
        );
        assert_eq!(
            subscription
                .ingest(&key(), metadata(3, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 3,
                evicted: 0,
            }
        );
        assert_eq!(
            subscription
                .ingest(&key(), metadata(3, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 3,
                reason: FrameDropReason::StaleFrame,
            }
        );

        let stats = subscription.stats();
        assert_eq!(stats.accepted_frames, 2);
        assert_eq!(stats.discontinuities, 1);
        assert_eq!(stats.dropped_frames, 4);
        assert_eq!(stats.last_drops.len(), 4);
        assert_eq!(stats.last_drops[2].first_sequence, 2);
        assert_eq!(stats.last_drops[2].last_sequence, 2);
        assert_eq!(stats.last_drops[2].reason, FrameDropReason::StaleFrame);

        assert_eq!(
            subscription
                .ingest(&other_key(), metadata(4, NOW, 16, false), NOW)
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut invalid_metadata = metadata(4, NOW, 16, false);
        invalid_metadata.width = 0;
        assert_eq!(
            subscription
                .ingest(&key(), invalid_metadata, NOW)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut aged = subscribe(8, 8, 4_096, AGE_MS);
        assert_eq!(
            aged.ingest(&key(), metadata(1, TimestampMs(2_000), 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 1,
                reason: FrameDropReason::StaleFrame,
            }
        );
    }

    #[test]
    fn frame_capture_clock_change_closes_the_subscription() {
        let mut subscription = subscribe(8, 8, 4_096, AGE_MS);
        assert_eq!(
            subscription
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );

        let mut changed_clock = metadata(2, NOW, 16, false);
        changed_clock.capture_clock_id = BootId::new("boot-other").unwrap();
        assert_eq!(
            subscription.ingest(&key(), changed_clock, NOW).unwrap(),
            FrameIngestOutcome::Closed
        );
        assert_eq!(
            subscription.closed_reason(),
            Some(FrameDropReason::BackendGenerationChanged)
        );
        assert_eq!(subscription.stats().teardown_count, 1);

        assert_eq!(
            subscription
                .ingest(&key(), metadata(3, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Closed
        );
        assert_eq!(
            subscription.closed_reason(),
            Some(FrameDropReason::BackendGenerationChanged)
        );
        assert!(subscription.snapshot().closed);
    }

    #[test]
    fn frame_queue_enforces_bounds_backpressure_and_credits() {
        let mut newest = subscribe(8, 2, 1_000, AGE_MS);
        assert_eq!(
            newest
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );
        assert_eq!(
            newest
                .ingest(&key(), metadata(2, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 2,
                evicted: 0,
            }
        );
        assert_eq!(
            newest
                .ingest(&key(), metadata(3, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 3,
                evicted: 1,
            }
        );
        assert_eq!(
            newest.stats().last_drops.last().unwrap().reason,
            FrameDropReason::SlowConsumer
        );
        assert_eq!(newest.take_next(NOW).unwrap().token.sequence, 2);
        assert_eq!(newest.take_next(NOW).unwrap().token.sequence, 3);

        let mut credit = FrameSubscription::subscribe(
            request(BackpressurePolicy::CreditBased, 2, 1, 1_000, AGE_MS),
            NOW,
        )
        .unwrap();
        assert_eq!(
            credit
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );
        assert_eq!(
            credit
                .ingest(&key(), metadata(2, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 2,
                reason: FrameDropReason::QueueFull,
            }
        );
        assert_eq!(credit.snapshot().available_credits, 1);

        let mut bytes = subscribe(2, 2, 32, AGE_MS);
        assert_eq!(
            bytes
                .ingest(&key(), metadata(1, NOW, 64, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 1,
                reason: FrameDropReason::PolicyLimitExceeded,
            }
        );

        let mut exhausted = subscribe(1, 4, 1_000, AGE_MS);
        assert_eq!(
            exhausted
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );
        assert_eq!(
            exhausted
                .ingest(&key(), metadata(2, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 2,
                reason: FrameDropReason::CreditExhausted,
            }
        );

        let mut expired_credits = subscribe(2, 4, 1_000, 100);
        assert_eq!(
            expired_credits
                .ingest(
                    &key(),
                    metadata(1, TimestampMs(NOW.0 + 50), 16, false),
                    TimestampMs(NOW.0 + 100),
                )
                .unwrap(),
            FrameIngestOutcome::Dropped {
                sequence: 1,
                reason: FrameDropReason::CreditExhausted,
            }
        );
    }

    #[test]
    fn frame_subscription_policy_limits_fail_closed() {
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    0,
                    4,
                    1_000,
                    AGE_MS
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::InvalidCredit
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4_097,
                    4,
                    1_000,
                    AGE_MS
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4,
                    4_097,
                    1_000,
                    AGE_MS
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4,
                    4,
                    512 * 1024 * 1024 + 1,
                    AGE_MS,
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4,
                    4,
                    1_000,
                    24 * 60 * 60 * 1_000 + 1,
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4,
                    0,
                    1_000,
                    AGE_MS
                ),
                NOW,
            )
            .unwrap_err(),
            ObservationError::InvalidCredit
        );
        assert_eq!(
            FrameSubscription::subscribe(
                request(
                    BackpressurePolicy::NewestFramePreferred,
                    4,
                    4,
                    1_000,
                    AGE_MS
                ),
                TimestampMs(u64::MAX),
            )
            .unwrap_err(),
            ObservationError::Overflow
        );
    }

    #[test]
    fn frame_credit_grants_are_generation_fenced_and_clear_old_tokens() {
        let mut subscription = FrameSubscription::subscribe(
            request(
                BackpressurePolicy::NewestFramePreferred,
                4,
                8,
                4_096,
                AGE_MS,
            ),
            NOW,
        )
        .unwrap();
        assert_eq!(
            subscription
                .ingest(&key(), metadata(1, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 1,
                evicted: 0,
            }
        );
        let token = subscription.newest_preview(NOW).unwrap().token.clone();
        subscription.validate_token(&token, NOW).unwrap();

        let wrong_key = FrameCreditGrant {
            key: other_key(),
            credit_generation: 2,
            credits: 2,
            expires_at: TimestampMs(NOW.0 + AGE_MS),
        };
        assert_eq!(
            subscription.grant_credits(&wrong_key, NOW).unwrap_err(),
            ObservationError::InvalidCredit
        );
        let stale_generation = FrameCreditGrant {
            key: key(),
            credit_generation: 1,
            credits: 2,
            expires_at: TimestampMs(NOW.0 + AGE_MS),
        };
        assert_eq!(
            subscription
                .grant_credits(&stale_generation, NOW)
                .unwrap_err(),
            ObservationError::InvalidCredit
        );
        let expired = FrameCreditGrant {
            key: key(),
            credit_generation: 2,
            credits: 2,
            expires_at: NOW,
        };
        assert_eq!(
            subscription.grant_credits(&expired, NOW).unwrap_err(),
            ObservationError::InvalidCredit
        );
        let zero_credits = FrameCreditGrant {
            key: key(),
            credit_generation: 2,
            credits: 0,
            expires_at: TimestampMs(NOW.0 + AGE_MS),
        };
        assert_eq!(
            subscription.grant_credits(&zero_credits, NOW).unwrap_err(),
            ObservationError::InvalidCredit
        );

        let grant = FrameCreditGrant {
            key: key(),
            credit_generation: 2,
            credits: 2,
            expires_at: TimestampMs(NOW.0 + AGE_MS),
        };
        subscription.grant_credits(&grant, NOW).unwrap();
        let after_grant = subscription.snapshot();
        assert_eq!(after_grant.credit_generation, 2);
        assert_eq!(after_grant.available_credits, 5);
        assert_eq!(after_grant.queued_frames, 0);
        assert_eq!(after_grant.stats.dropped_frames, 1);
        assert_eq!(
            after_grant.stats.last_drops.last().unwrap().reason,
            FrameDropReason::CreditExhausted
        );
        assert_eq!(
            subscription.validate_token(&token, NOW).unwrap_err(),
            ObservationError::Stale
        );

        assert_eq!(
            subscription
                .ingest(&key(), metadata(2, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 2,
                evicted: 0,
            }
        );
        let next_token = subscription.newest_preview(NOW).unwrap().token.clone();
        assert_eq!(next_token.credit_generation, 2);

        let oversized = FrameCreditGrant {
            key: key(),
            credit_generation: 3,
            credits: 4_096,
            expires_at: TimestampMs(NOW.0 + AGE_MS),
        };
        assert_eq!(
            subscription.grant_credits(&oversized, NOW).unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
        assert_eq!(subscription.snapshot().credit_generation, 2);
        assert_eq!(subscription.snapshot().available_credits, 4);
    }

    #[test]
    fn frame_token_lifecycle_closes_and_overflow_is_rejected_before_queue_mutation() {
        let mut subscription = subscribe(4, 8, 4_096, AGE_MS);
        let overflow_grant = FrameCreditGrant {
            key: key(),
            credit_generation: 2,
            credits: 1,
            expires_at: TimestampMs(u64::MAX),
        };
        subscription.grant_credits(&overflow_grant, NOW).unwrap();
        assert_eq!(
            subscription
                .ingest(
                    &key(),
                    metadata(1, TimestampMs(u64::MAX - 100), 16, false),
                    TimestampMs(u64::MAX - 50),
                )
                .unwrap_err(),
            ObservationError::Overflow
        );
        assert_eq!(subscription.snapshot().queued_frames, 0);

        assert_eq!(
            subscription
                .ingest(&key(), metadata(2, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Queued {
                sequence: 2,
                evicted: 0,
            }
        );
        let token = subscription.newest_preview(NOW).unwrap().token.clone();
        subscription.validate_token(&token, NOW).unwrap();

        assert!(subscription.close(FrameDropReason::StreamClosed, NOW));
        assert!(!subscription.close(FrameDropReason::SessionFenced, NOW));
        assert_eq!(
            subscription.closed_reason(),
            Some(FrameDropReason::StreamClosed)
        );
        assert_eq!(subscription.stats().teardown_count, 1);
        assert_eq!(
            subscription.validate_token(&token, NOW).unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            subscription
                .ingest(&key(), metadata(3, NOW, 16, false), NOW)
                .unwrap(),
            FrameIngestOutcome::Closed
        );
    }
}
