use std::collections::BTreeMap;

use mgo_core::phase1::{
    capability::Sha256,
    identity::{TimestampMs, UiRevision},
};
use serde::{Deserialize, Serialize};

use crate::{
    error::{ObservationError, ObservationResult},
    scope::{ObservationScope, ObservationStamp},
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArtifactId(String);

impl ArtifactId {
    pub fn new(value: impl Into<String>) -> ObservationResult<Self> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 128
            || !value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
        {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ArtifactKind {
    Screenshot,
    OcrText,
}

/// The grant is distinct from frame/tree/action access. There is no permissive
/// default: a caller must issue a scoped, time-bounded grant for each artifact
/// class, with remote access explicitly selected if needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactGrant {
    pub grant_id: String,
    pub scope: ObservationScope,
    pub kind: ArtifactKind,
    pub expires_at: TimestampMs,
    pub maximum_bytes: u64,
    pub maximum_age_ms: u64,
    pub allow_remote: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactTemporalMetadata {
    pub stamp: ObservationStamp,
    pub frame_sequence: Option<u64>,
    pub tree_revision: Option<UiRevision>,
}

impl ArtifactTemporalMetadata {
    pub fn is_fresh(&self, now: TimestampMs, maximum_age_ms: u64) -> bool {
        now >= self.stamp.observed_at
            && now.0.saturating_sub(self.stamp.observed_at.0) <= maximum_age_ms
            && !self.stamp.discontinuity
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactDescriptor {
    pub artifact_id: ArtifactId,
    pub kind: ArtifactKind,
    pub scope: ObservationScope,
    pub temporal: ArtifactTemporalMetadata,
    pub content_sha256: Sha256,
    pub byte_len: u64,
}

/// Redacted metadata for one sensitive item. Neither OCR content nor image bytes
/// are retained in this registry or suitable for audit serialization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    pub artifact_id: ArtifactId,
    pub kind: ArtifactKind,
    pub scope: ObservationScope,
    pub temporal: ArtifactTemporalMetadata,
    pub content_sha256: Sha256,
    pub byte_len: u64,
    pub grant_id: String,
    pub expires_at: TimestampMs,
    pub remote_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporalLink {
    pub screenshot_id: ArtifactId,
    pub ocr_id: ArtifactId,
    pub scope: ObservationScope,
    pub capture_clock_id: mgo_core::phase1::identity::BootId,
    pub observation_generation: u64,
    pub transform_generation: Option<mgo_core::phase1::identity::TransformGeneration>,
    pub maximum_skew_ms: u64,
}

/// Bounded metadata registry. Actual sensitive payload storage is a separate
/// adapter-owned service and is reachable only after this policy check succeeds.
#[derive(Debug, Clone)]
pub struct SensitiveArtifactRegistry {
    maximum_records: usize,
    maximum_total_bytes: u64,
    records: BTreeMap<ArtifactId, ArtifactRecord>,
    total_bytes: u64,
}

impl Default for SensitiveArtifactRegistry {
    fn default() -> Self {
        Self::new(64, 64 * 1024 * 1024)
    }
}

impl SensitiveArtifactRegistry {
    pub fn new(maximum_records: usize, maximum_total_bytes: u64) -> Self {
        Self {
            maximum_records,
            maximum_total_bytes,
            records: BTreeMap::new(),
            total_bytes: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn admit(
        &mut self,
        grant: &ArtifactGrant,
        descriptor: ArtifactDescriptor,
        now: TimestampMs,
    ) -> ObservationResult<&ArtifactRecord> {
        grant.scope.validate()?;
        if grant.grant_id.is_empty()
            || grant.expires_at <= now
            || grant.maximum_bytes == 0
            || grant.maximum_age_ms == 0
        {
            return Err(ObservationError::SensitiveArtifactDenied);
        }
        if descriptor.scope != grant.scope || descriptor.kind != grant.kind {
            return Err(ObservationError::ScopeMismatch);
        }
        if descriptor.byte_len == 0 || descriptor.byte_len > grant.maximum_bytes {
            return Err(ObservationError::PolicyLimitExceeded);
        }
        if !descriptor.temporal.is_fresh(now, grant.maximum_age_ms) {
            return Err(ObservationError::Stale);
        }
        if self.records.contains_key(&descriptor.artifact_id) {
            return Err(ObservationError::InvalidRequest);
        }
        self.prune(now);
        if self.records.len() >= self.maximum_records
            || self.total_bytes.saturating_add(descriptor.byte_len) > self.maximum_total_bytes
        {
            return Err(ObservationError::PolicyLimitExceeded);
        }
        let freshness_expiry = TimestampMs(
            descriptor
                .temporal
                .stamp
                .observed_at
                .0
                .checked_add(grant.maximum_age_ms)
                .ok_or(ObservationError::Overflow)?,
        );
        let record = ArtifactRecord {
            artifact_id: descriptor.artifact_id.clone(),
            kind: descriptor.kind,
            scope: descriptor.scope,
            temporal: descriptor.temporal,
            content_sha256: descriptor.content_sha256,
            byte_len: descriptor.byte_len,
            grant_id: grant.grant_id.clone(),
            expires_at: freshness_expiry.min(grant.expires_at),
            remote_allowed: grant.allow_remote,
        };
        self.total_bytes = self.total_bytes.saturating_add(record.byte_len);
        self.records.insert(record.artifact_id.clone(), record);
        Ok(self
            .records
            .get(&descriptor.artifact_id)
            .expect("record inserted"))
    }

    pub fn authorize_read(
        &mut self,
        artifact_id: &ArtifactId,
        scope: &ObservationScope,
        remote: bool,
        now: TimestampMs,
    ) -> ObservationResult<&ArtifactRecord> {
        self.prune(now);
        let record = self
            .records
            .get(artifact_id)
            .ok_or(ObservationError::Stale)?;
        if &record.scope != scope {
            return Err(ObservationError::ScopeMismatch);
        }
        if record.expires_at <= now {
            return Err(ObservationError::Stale);
        }
        if remote && !record.remote_allowed {
            return Err(ObservationError::RemoteObservationDenied);
        }
        Ok(record)
    }

    pub fn link_temporally(
        &mut self,
        screenshot_id: &ArtifactId,
        ocr_id: &ArtifactId,
        maximum_skew_ms: u64,
        now: TimestampMs,
    ) -> ObservationResult<TemporalLink> {
        if maximum_skew_ms == 0 {
            return Err(ObservationError::InvalidRequest);
        }
        self.prune(now);
        let screenshot = self
            .records
            .get(screenshot_id)
            .ok_or(ObservationError::Stale)?;
        let ocr = self.records.get(ocr_id).ok_or(ObservationError::Stale)?;
        if screenshot.kind != ArtifactKind::Screenshot || ocr.kind != ArtifactKind::OcrText {
            return Err(ObservationError::InvalidRequest);
        }
        if screenshot.scope != ocr.scope {
            return Err(ObservationError::ScopeMismatch);
        }
        let left = &screenshot.temporal.stamp;
        let right = &ocr.temporal.stamp;
        let mono_skew = left.captured_at.0.abs_diff(right.captured_at.0);
        let wall_skew = left.observed_at.0.abs_diff(right.observed_at.0);
        if left.capture_clock_id != right.capture_clock_id
            || left.generation != right.generation
            || left.transform_generation != right.transform_generation
            || left.discontinuity
            || right.discontinuity
            || mono_skew > maximum_skew_ms
            || wall_skew > maximum_skew_ms
        {
            return Err(ObservationError::Stale);
        }
        Ok(TemporalLink {
            screenshot_id: screenshot_id.clone(),
            ocr_id: ocr_id.clone(),
            scope: screenshot.scope.clone(),
            capture_clock_id: left.capture_clock_id.clone(),
            observation_generation: left.generation,
            transform_generation: left.transform_generation,
            maximum_skew_ms,
        })
    }

    pub fn revoke_scope(&mut self, scope: &ObservationScope) -> u64 {
        let matching: Vec<_> = self
            .records
            .iter()
            .filter(|(_, record)| &record.scope == scope)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &matching {
            if let Some(record) = self.records.remove(id) {
                self.total_bytes = self.total_bytes.saturating_sub(record.byte_len);
            }
        }
        matching.len() as u64
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.total_bytes = 0;
    }

    fn prune(&mut self, now: TimestampMs) {
        let expired: Vec<_> = self
            .records
            .iter()
            .filter(|(_, record)| record.expires_at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(record) = self.records.remove(&id) {
                self.total_bytes = self.total_bytes.saturating_sub(record.byte_len);
            }
        }
    }
}
