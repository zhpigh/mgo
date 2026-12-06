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
