use crate::model::{DeliveryDisposition, EffectConfirmation, ErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackpressurePolicy {
    NewestFramePreferred,
    CreditBased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameDropReason {
    SlowConsumer,
    CreditExhausted,
    QueueFull,
    StaleFrame,
    StreamClosed,
    SessionFenced,
    BackendGenerationChanged,
    PolicyLimitExceeded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDrop {
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub count: u64,
    pub reason: FrameDropReason,
    pub observed_at: u64,
}

impl FrameDrop {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.count == 0
            || self.first_sequence.checked_add(self.count - 1) != Some(self.last_sequence)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDeliveryToken {
    pub sequence: u64,
    pub credit_generation: u64,
    pub byte_len: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameOfferResult {
    pub delivered: Option<FrameDeliveryToken>,
    pub drops: Vec<FrameDrop>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameStream {
    pub policy: BackpressurePolicy,
    pub initial_credits: u32,
    pub credits: u32,
    pub credit_generation: u64,
    pub max_queued_frames: u32,
    pub queue: VecDeque<FrameDeliveryToken>,
    pub closed: bool,
}

impl FrameStream {
    pub fn new(
        policy: BackpressurePolicy,
        initial_credits: u32,
        max_queued_frames: u32,
    ) -> Result<Self, ErrorCode> {
        if initial_credits == 0 || max_queued_frames == 0 {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(Self {
            policy,
            initial_credits,
            credits: initial_credits,
            credit_generation: 1,
            max_queued_frames,
            queue: VecDeque::new(),
            closed: false,
        })
    }

    pub fn grant_credits(
        &mut self,
        credit_generation: u64,
        credits: u32,
        now: u64,
    ) -> Result<(), ErrorCode> {
        if credits == 0 || credit_generation < self.credit_generation || self.closed {
            return Err(ErrorCode::InvalidRequest);
        }
        self.credit_generation = credit_generation;
        self.credits = self.credits.saturating_add(credits);
        let _ = now;
        Ok(())
    }

    pub fn offer(
        &mut self,
        sequence: u64,
        byte_len: u64,
        now: u64,
    ) -> Result<FrameOfferResult, ErrorCode> {
        if self.closed || byte_len == 0 {
            return Err(ErrorCode::InvalidRequest);
        }
        let expires_at = now.checked_add(1_000).ok_or(ErrorCode::InvalidRequest)?;
        let mut drops = Vec::new();
        match self.policy {
            BackpressurePolicy::NewestFramePreferred => {
                if self.queue.len() as u32 >= self.max_queued_frames {
                    let oldest = self.queue.pop_front().ok_or(ErrorCode::InvalidRequest)?;
                    drops.push(FrameDrop {
                        first_sequence: oldest.sequence,
                        last_sequence: oldest.sequence,
                        count: 1,
                        reason: FrameDropReason::QueueFull,
                        observed_at: now,
                    });
                }
                let token = FrameDeliveryToken {
                    sequence,
                    credit_generation: self.credit_generation,
                    byte_len,
                    expires_at,
                };
                self.queue.push_back(token.clone());
                Ok(FrameOfferResult {
                    delivered: Some(token),
                    drops,
                })
            }
            BackpressurePolicy::CreditBased => {
                if self.credits == 0 {
                    drops.push(FrameDrop {
                        first_sequence: sequence,
                        last_sequence: sequence,
                        count: 1,
                        reason: FrameDropReason::CreditExhausted,
                        observed_at: now,
                    });
                    return Ok(FrameOfferResult {
                        delivered: None,
                        drops,
                    });
                }
                if self.queue.len() as u32 >= self.max_queued_frames {
                    drops.push(FrameDrop {
                        first_sequence: sequence,
                        last_sequence: sequence,
                        count: 1,
                        reason: FrameDropReason::QueueFull,
                        observed_at: now,
                    });
                    return Ok(FrameOfferResult {
                        delivered: None,
                        drops,
                    });
                }
                self.credits -= 1;
                let token = FrameDeliveryToken {
                    sequence,
                    credit_generation: self.credit_generation,
                    byte_len,
                    expires_at,
                };
                self.queue.push_back(token.clone());
                Ok(FrameOfferResult {
                    delivered: Some(token),
                    drops,
                })
            }
        }
    }

    pub fn drain(&mut self) -> Vec<FrameDeliveryToken> {
        self.queue.drain(..).collect()
    }

    pub fn validate_drops(drops: &[FrameDrop]) -> Result<(), ErrorCode> {
        if drops.is_empty() {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut previous_last = None;
        for drop in drops {
            drop.validate()?;
            if previous_last.is_some_and(|last| drop.first_sequence <= last) {
                return Err(ErrorCode::InvalidRequest);
            }
            previous_last = Some(drop.last_sequence);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTreeSnapshot {
    pub tree_id: String,
    pub target_id: String,
    pub session_id: String,
    pub revision: u64,
    pub captured_at: u64,
    pub node_ids: Vec<String>,
    pub invalidated: bool,
}

impl UiTreeSnapshot {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let mut seen = std::collections::BTreeSet::new();
        if self.tree_id.is_empty() || self.target_id.is_empty() || self.session_id.is_empty() {
            return Err(ErrorCode::InvalidRequest);
        }
        for node in &self.node_ids {
            if !seen.insert(node) {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNodeReference {
    pub target_id: String,
    pub session_id: String,
    pub tree_id: String,
    pub revision: u64,
    pub node_id: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiTreeCache {
    pub current: UiTreeSnapshot,
    pub history: Vec<UiTreeSnapshot>,
}

impl UiTreeCache {
    pub fn new(snapshot: UiTreeSnapshot) -> Self {
        Self {
            current: snapshot,
            history: Vec::new(),
        }
    }

    pub fn snapshot(&mut self, snapshot: UiTreeSnapshot) -> Result<(), ErrorCode> {
        snapshot.validate()?;
        if snapshot.revision <= self.current.revision
            || snapshot.target_id != self.current.target_id
            || snapshot.session_id != self.current.session_id
            || snapshot.tree_id != self.current.tree_id
            || snapshot.captured_at < self.current.captured_at
        {
            return Err(ErrorCode::StaleReference);
        }
        let mut old = self.current.clone();
        old.invalidated = true;
        self.history.push(old);
        self.current = snapshot;
        Ok(())
    }

    pub fn invalidate(&mut self, now: u64) {
        self.current.invalidated = true;
        let _ = now;
    }

    pub fn resolve(
        &self,
        reference: &UiNodeReference,
        expected_revision: u64,
        now: u64,
    ) -> Result<(), ErrorCode> {
        self.current.validate()?;
        if self.current.invalidated
            || expected_revision != self.current.revision
            || reference.target_id != self.current.target_id
            || reference.session_id != self.current.session_id
            || reference.tree_id != self.current.tree_id
            || reference.revision != self.current.revision
            || now >= reference.expires_at
            || now < self.current.captured_at
            || !self.current.node_ids.contains(&reference.node_id)
        {
            return Err(ErrorCode::StaleReference);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionWaitResult {
    Pending,
    Ready,
    Timeout,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConditionWait {
    pub deadline_at: u64,
    pub cancelled: bool,
    pub wake_sequence: u64,
}

impl ConditionWait {
    pub fn wait(&self, predicate: bool, now: u64) -> ConditionWaitResult {
        if self.cancelled {
            ConditionWaitResult::Cancelled
        } else if predicate {
            ConditionWaitResult::Ready
        } else if now >= self.deadline_at {
            ConditionWaitResult::Timeout
        } else {
            ConditionWaitResult::Pending
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectObserver {
    pub confirmation: EffectConfirmation,
    pub observed_at: Option<u64>,
    pub evidence_id: Option<String>,
}

impl Default for EffectObserver {
    fn default() -> Self {
        Self {
            confirmation: EffectConfirmation::NotRequested,
            observed_at: None,
            evidence_id: None,
        }
    }
}

impl EffectObserver {
    pub fn request(&mut self) {
        self.confirmation = EffectConfirmation::Pending;
    }

    pub fn observe(
        &mut self,
        confirmation: EffectConfirmation,
        observed_at: u64,
        evidence_id: &str,
    ) -> Result<(), ErrorCode> {
        if evidence_id.is_empty() {
            return Err(ErrorCode::InvalidRequest);
        }
        self.confirmation = confirmation;
        self.observed_at = Some(observed_at);
        self.evidence_id = Some(evidence_id.to_string());
        Ok(())
    }

    pub fn observe_delivery(&mut self, disposition: DeliveryDisposition) {
        match disposition {
            DeliveryDisposition::NotDelivered => {
                if !matches!(
                    self.confirmation,
                    EffectConfirmation::Confirmed | EffectConfirmation::Contradicted
                ) {
                    self.confirmation = EffectConfirmation::NotObserved;
                }
            }
            DeliveryDisposition::DeliveryUncertain | DeliveryDisposition::Unknown => {
                if matches!(
                    self.confirmation,
                    EffectConfirmation::NotRequested
                        | EffectConfirmation::Pending
                        | EffectConfirmation::NotObserved
                ) {
                    self.confirmation = EffectConfirmation::Unknown;
                }
            }
            DeliveryDisposition::DeliveredUnverified | DeliveryDisposition::DeliveredVerified => {
                if matches!(
                    self.confirmation,
                    EffectConfirmation::NotRequested | EffectConfirmation::NotObserved
                ) {
                    self.confirmation = EffectConfirmation::Pending;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_frame_policy_drops_oldest() {
        let mut stream = FrameStream::new(BackpressurePolicy::NewestFramePreferred, 2, 1).unwrap();
        stream.offer(1, 10, 0).unwrap();
        let result = stream.offer(2, 10, 1).unwrap();
        assert_eq!(result.drops.len(), 1);
        assert_eq!(result.drops[0].first_sequence, 1);
        assert_eq!(stream.drain()[0].sequence, 2);
    }

    #[test]
    fn stale_credit_generation_is_rejected() {
        let mut stream = FrameStream::new(BackpressurePolicy::CreditBased, 1, 2).unwrap();
        stream.grant_credits(2, 1, 0).unwrap();
        assert_eq!(
            stream.grant_credits(1, 1, 1),
            Err(ErrorCode::InvalidRequest)
        );
    }

    #[test]
    fn credit_policy_also_enforces_queue_bound_without_consuming_credit() {
        let mut stream = FrameStream::new(BackpressurePolicy::CreditBased, 2, 1).unwrap();
        stream.offer(1, 10, 0).unwrap();
        let result = stream.offer(2, 10, 1).unwrap();
        assert!(result.delivered.is_none());
        assert_eq!(result.drops[0].reason, FrameDropReason::QueueFull);
        assert_eq!(stream.credits, 1);
    }

    #[test]
    fn tree_snapshot_cannot_cross_session_or_tree_scope() {
        let first = UiTreeSnapshot {
            tree_id: "tree:1".into(),
            target_id: "target:1".into(),
            session_id: "session:1".into(),
            revision: 1,
            captured_at: 0,
            node_ids: vec!["node:1".into()],
            invalidated: false,
        };
        let mut cache = UiTreeCache::new(first.clone());
        let mut crossed = first;
        crossed.revision = 2;
        crossed.session_id = "session:2".into();
        assert_eq!(cache.snapshot(crossed), Err(ErrorCode::StaleReference));
        assert_eq!(cache.current.revision, 1);
    }

    #[test]
    fn token_expiry_overflow_is_rejected_before_queue_mutation() {
        let mut stream = FrameStream::new(BackpressurePolicy::NewestFramePreferred, 1, 1).unwrap();
        stream.offer(1, 10, 0).unwrap();
        assert_eq!(
            stream.offer(2, 10, u64::MAX),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(stream.queue.len(), 1);
    }

    #[test]
    fn delivery_observation_does_not_erase_confirmed_effect() {
        let mut observer = EffectObserver::default();
        observer
            .observe(EffectConfirmation::Confirmed, 10, "mock:evidence:1")
            .unwrap();
        observer.observe_delivery(DeliveryDisposition::DeliveryUncertain);
        assert_eq!(observer.confirmation, EffectConfirmation::Confirmed);
        assert_eq!(observer.observed_at, Some(10));
    }
}
