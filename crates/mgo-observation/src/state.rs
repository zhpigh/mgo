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
