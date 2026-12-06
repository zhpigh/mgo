use std::collections::BTreeMap;

use mgo_core::phase1::{capability::EvidenceReference, identity::TimestampMs};
use serde::{Deserialize, Serialize};

use crate::{
    error::{ObservationError, ObservationResult},
    scope::{ObservationScope, ObservationStamp},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    pub generation: u64,
    pub observed_at: TimestampMs,
    pub fresh_until: TimestampMs,
}

impl Freshness {
    pub fn is_fresh(&self, now: TimestampMs) -> bool {
        now >= self.observed_at && now < self.fresh_until
    }
}

/// A typed, redacted state observation. `T` must contain only the application
/// state needed by a predicate; raw screen/OCR/node text does not belong here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateObservation<T> {
    pub scope: ObservationScope,
    pub stream_id: String,
    pub generation: u64,
    pub stamp: ObservationStamp,
    pub fresh_until: TimestampMs,
    pub state: T,
    pub evidence: EvidenceReference,
}

impl<T> StateObservation<T> {
    pub fn validate(&self) -> ObservationResult<()> {
        self.scope.validate()?;
        if self.stream_id.is_empty()
            || self.stream_id.len() > 128
            || self.fresh_until <= self.stamp.observed_at
            || self.evidence.observed_at != self.stamp.observed_at
            || self.stamp.discontinuity
        {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(())
    }

    pub fn freshness(&self) -> Freshness {
        Freshness {
            generation: self.generation,
            observed_at: self.stamp.observed_at,
            fresh_until: self.fresh_until,
        }
    }

    pub fn is_fresh(&self, now: TimestampMs) -> bool {
        now >= self.stamp.observed_at && now < self.fresh_until && !self.stamp.discontinuity
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateObservationRecord<T> {
    pub observation: StateObservation<T>,
    pub received_at: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateObservationBufferConfig {
    pub maximum_streams: u32,
}

impl Default for StateObservationBufferConfig {
    fn default() -> Self {
        Self {
            maximum_streams: 64,
        }
    }
}

impl StateObservationBufferConfig {
    pub fn validate(&self) -> ObservationResult<()> {
        if self.maximum_streams == 0 {
            Err(ObservationError::InvalidRequest)
        } else {
            Ok(())
        }
    }
}

/// Bounded latest-state buffer. A newer generation replaces the old state;
/// older or equal generations can never overwrite it.
#[derive(Debug, Clone)]
pub struct StateObservationBuffer<T> {
    config: StateObservationBufferConfig,
    streams: BTreeMap<(ObservationScope, String), StateObservationRecord<T>>,
}

impl<T> Default for StateObservationBuffer<T> {
    fn default() -> Self {
        Self::with_config(StateObservationBufferConfig::default())
    }
}

impl<T> StateObservationBuffer<T> {
    pub fn with_config(config: StateObservationBufferConfig) -> Self {
        Self {
            config,
            streams: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.streams.len()
    }

    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    pub fn record(
        &mut self,
        observation: StateObservation<T>,
        now: TimestampMs,
    ) -> ObservationResult<()> {
        self.config.validate()?;
        observation.validate()?;
        if now < observation.stamp.observed_at || !observation.is_fresh(now) {
            return Err(ObservationError::Stale);
        }
        let key = (observation.scope.clone(), observation.stream_id.clone());
        if self
            .streams
            .get(&key)
            .is_some_and(|existing| observation.generation <= existing.observation.generation)
        {
            return Err(ObservationError::Stale);
        }
        self.prune(now);
        if !self.streams.contains_key(&key)
            && self.streams.len() as u32 >= self.config.maximum_streams
        {
            let oldest = self
                .streams
                .iter()
                .min_by_key(|(_, record)| record.received_at)
                .map(|(key, _)| key.clone())
                .ok_or(ObservationError::InvalidRequest)?;
            self.streams.remove(&oldest);
        }
        self.streams.insert(
            key,
            StateObservationRecord {
                observation,
                received_at: now,
            },
        );
        Ok(())
    }

    pub fn get(
        &self,
        scope: &ObservationScope,
        stream_id: &str,
        now: TimestampMs,
    ) -> ObservationResult<&StateObservation<T>> {
        let record = self
            .streams
            .get(&(scope.clone(), stream_id.to_string()))
            .ok_or(ObservationError::Stale)?;
        if !record.observation.is_fresh(now) {
            return Err(ObservationError::Stale);
        }
        Ok(&record.observation)
    }

    pub fn prune(&mut self, now: TimestampMs) {
        self.streams
            .retain(|_, record| record.observation.is_fresh(now));
    }

    pub fn clear_scope(&mut self, scope: &ObservationScope) -> u64 {
        let before = self.streams.len();
        self.streams.retain(|(key, _), _| key != scope);
        (before - self.streams.len()) as u64
    }

    pub fn clear(&mut self) {
        self.streams.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        capability::{EvidenceKind, Sha256},
        identity::{BootId, DeviceId, EvidenceId, FenceEpoch, MonotonicMillis, SessionId},
    };

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-state".into(),
            target_id: "target-state".into(),
            device_id: DeviceId::new("device-state").unwrap(),
            session_id: SessionId::new("session-state").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn evidence(observed_at: TimestampMs) -> EvidenceReference {
        EvidenceReference {
            evidence_id: EvidenceId::new("evidence-state").unwrap(),
            kind: EvidenceKind::MockContract,
            source: "mgo-observation-state-tests".into(),
            source_version: "1".into(),
            observed_at,
            hash: Sha256::from_bytes([4; 32]),
            interpretation: "deterministic mock state observation".into(),
        }
    }

    fn observation_in(
        stream_id: &str,
        generation: u64,
        observed_at: u64,
        fresh_until: u64,
        state: u32,
    ) -> StateObservation<u32> {
        StateObservation {
            scope: scope(),
            stream_id: stream_id.into(),
            generation,
            stamp: ObservationStamp {
                capture_clock_id: BootId::new("boot-state").unwrap(),
                captured_at: MonotonicMillis(observed_at),
                observed_at: TimestampMs(observed_at),
                generation,
                transform_generation: None,
                discontinuity: false,
            },
            fresh_until: TimestampMs(fresh_until),
            state,
            evidence: evidence(TimestampMs(observed_at)),
        }
    }

    fn observation(
        generation: u64,
        observed_at: u64,
        fresh_until: u64,
        state: u32,
    ) -> StateObservation<u32> {
        observation_in(
            "semantic-state",
            generation,
            observed_at,
            fresh_until,
            state,
        )
    }

    #[test]
    fn observation_validation_rejects_incoherent_evidence_and_stamps() {
        observation(1, 100, 200, 1).validate().unwrap();

        let mut invalid = observation(1, 100, 200, 1);
        invalid.fresh_until = TimestampMs(100);
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = observation(1, 100, 200, 1);
        invalid.evidence.observed_at = TimestampMs(101);
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = observation(1, 100, 200, 1);
        invalid.stamp.discontinuity = true;
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = observation(1, 100, 200, 1);
        invalid.stream_id = String::new();
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = observation(1, 100, 200, 1);
        invalid.stream_id = "a".repeat(129);
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid = observation(1, 100, 200, 1);
        invalid.scope.authority_scope = String::new();
        assert_eq!(
            invalid.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn freshness_interval_is_half_open_and_discontinuity_never_counts_as_fresh() {
        let freshness = Freshness {
            generation: 1,
            observed_at: TimestampMs(100),
            fresh_until: TimestampMs(200),
        };
        assert!(!freshness.is_fresh(TimestampMs(99)));
        assert!(freshness.is_fresh(TimestampMs(100)));
        assert!(freshness.is_fresh(TimestampMs(199)));
        assert!(!freshness.is_fresh(TimestampMs(200)));

        let observation = observation(1, 100, 200, 7);
        assert_eq!(
            observation.freshness(),
            Freshness {
                generation: 1,
                observed_at: TimestampMs(100),
                fresh_until: TimestampMs(200),
            }
        );
        assert!(observation.is_fresh(TimestampMs(150)));

        let mut discontinuous = observation;
        discontinuous.stamp.discontinuity = true;
        assert!(!discontinuous.is_fresh(TimestampMs(150)));
    }

    #[test]
    fn newer_generations_replace_state_and_older_generations_can_never_win() {
        let mut buffer = StateObservationBuffer::default();
        buffer
            .record(observation(1, 100, 500, 10), TimestampMs(150))
            .unwrap();
        buffer
            .record(observation(2, 101, 500, 20), TimestampMs(151))
            .unwrap();

        assert_eq!(buffer.len(), 1);
        let latest = buffer
            .get(&scope(), "semantic-state", TimestampMs(151))
            .unwrap();
        assert_eq!(latest.generation, 2);
        assert_eq!(latest.state, 20);

        assert_eq!(
            buffer
                .record(observation(2, 102, 500, 30), TimestampMs(152))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            buffer
                .record(observation(1, 102, 500, 30), TimestampMs(152))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            buffer
                .get(&scope(), "semantic-state", TimestampMs(152))
                .unwrap()
                .state,
            20
        );
    }

    #[test]
    fn stale_missing_and_future_observations_are_refused() {
        let mut buffer = StateObservationBuffer::<u32>::default();
        assert_eq!(
            buffer
                .get(&scope(), "semantic-state", TimestampMs(150))
                .unwrap_err(),
            ObservationError::Stale
        );

        assert_eq!(
            buffer
                .record(observation(1, 100, 200, 1), TimestampMs(200))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            buffer
                .record(observation(1, 100, 200, 1), TimestampMs(99))
                .unwrap_err(),
            ObservationError::Stale
        );

        buffer
            .record(observation(1, 100, 200, 1), TimestampMs(150))
            .unwrap();
        assert_eq!(
            buffer
                .get(&scope(), "semantic-state", TimestampMs(200))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            buffer
                .get(&scope(), "other-stream", TimestampMs(150))
                .unwrap_err(),
            ObservationError::Stale
        );
    }

    #[test]
    fn prune_and_clear_scope_remove_only_what_the_policy_says() {
        let mut buffer = StateObservationBuffer::default();
        buffer
            .record(observation_in("stream-a", 1, 100, 300, 1), TimestampMs(150))
            .unwrap();
        buffer
            .record(observation_in("stream-b", 1, 100, 150, 2), TimestampMs(140))
            .unwrap();
        assert_eq!(buffer.len(), 2);

        buffer.prune(TimestampMs(150));
        assert_eq!(buffer.len(), 1);
        assert!(buffer.get(&scope(), "stream-a", TimestampMs(150)).is_ok());
        assert_eq!(
            buffer
                .get(&scope(), "stream-b", TimestampMs(150))
                .unwrap_err(),
            ObservationError::Stale
        );

        buffer.prune(TimestampMs(300));
        assert!(buffer.is_empty());

        let mut other_scope = scope();
        other_scope.target_id = "target-state-other".into();
        let mut other_observation = observation(1, 100, 500, 2);
        other_observation.scope = other_scope.clone();

        let mut buffer = StateObservationBuffer::default();
        buffer
            .record(observation(1, 100, 500, 1), TimestampMs(150))
            .unwrap();
        buffer.record(other_observation, TimestampMs(151)).unwrap();
        assert_eq!(buffer.len(), 2);

        assert_eq!(buffer.clear_scope(&scope()), 1);
        assert_eq!(buffer.len(), 1);
        assert_eq!(buffer.clear_scope(&other_scope), 1);
        assert!(buffer.is_empty());

        buffer.clear();
        assert!(buffer.is_empty());
    }

    #[test]
    fn stream_capacity_evicts_the_oldest_received_stream() {
        let mut buffer = StateObservationBuffer::with_config(StateObservationBufferConfig {
            maximum_streams: 1,
        });
        buffer
            .record(observation_in("stream-a", 1, 100, 500, 1), TimestampMs(150))
            .unwrap();
        buffer
            .record(observation_in("stream-b", 1, 100, 500, 2), TimestampMs(151))
            .unwrap();

        assert_eq!(buffer.len(), 1);
        assert_eq!(
            buffer
                .get(&scope(), "stream-a", TimestampMs(151))
                .unwrap_err(),
            ObservationError::Stale
        );
        assert_eq!(
            buffer
                .get(&scope(), "stream-b", TimestampMs(151))
                .unwrap()
                .state,
            2
        );
    }

    #[test]
    fn buffer_config_is_fail_closed() {
        assert_eq!(StateObservationBufferConfig::default().validate(), Ok(()));
        assert_eq!(StateObservationBufferConfig::default().maximum_streams, 64);

        let mut buffer = StateObservationBuffer::<u32>::with_config(StateObservationBufferConfig {
            maximum_streams: 0,
        });
        assert_eq!(
            buffer
                .record(observation(1, 100, 500, 1), TimestampMs(150))
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert!(buffer.is_empty());
    }
}
