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

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::identity::{BootId, DeviceId, FenceEpoch, MonotonicMillis, SessionId};

    const NOW: TimestampMs = TimestampMs(1_000);

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-artifact".into(),
            target_id: "target-artifact".into(),
            device_id: DeviceId::new("device-artifact").unwrap(),
            session_id: SessionId::new("session-artifact").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn scope_with(target_id: &str) -> ObservationScope {
        let mut scope = scope();
        scope.target_id = target_id.into();
        scope
    }

    fn stamp(
        observed_at: u64,
        capture_clock_id: &str,
        generation: u64,
        discontinuity: bool,
    ) -> ObservationStamp {
        ObservationStamp {
            capture_clock_id: BootId::new(capture_clock_id).unwrap(),
            captured_at: MonotonicMillis(observed_at),
            observed_at: TimestampMs(observed_at),
            generation,
            transform_generation: None,
            discontinuity,
        }
    }

    fn temporal(observed_at: u64) -> ArtifactTemporalMetadata {
        ArtifactTemporalMetadata {
            stamp: stamp(observed_at, "boot-artifact", 1, false),
            frame_sequence: Some(7),
            tree_revision: Some(UiRevision::new(1)),
        }
    }

    fn grant_in(scope: ObservationScope, kind: ArtifactKind, allow_remote: bool) -> ArtifactGrant {
        ArtifactGrant {
            grant_id: "artifact-grant-1".into(),
            scope,
            kind,
            expires_at: TimestampMs(50_000),
            maximum_bytes: 1_024,
            maximum_age_ms: 5_000,
            allow_remote,
        }
    }

    fn grant(kind: ArtifactKind, allow_remote: bool) -> ArtifactGrant {
        grant_in(scope(), kind, allow_remote)
    }

    fn descriptor_with_stamp(
        artifact_id: &str,
        kind: ArtifactKind,
        scope: ObservationScope,
        temporal: ArtifactTemporalMetadata,
        byte_len: u64,
    ) -> ArtifactDescriptor {
        ArtifactDescriptor {
            artifact_id: ArtifactId::new(artifact_id).unwrap(),
            kind,
            scope,
            temporal,
            content_sha256: Sha256::from_bytes([5; 32]),
            byte_len,
        }
    }

    fn descriptor(
        artifact_id: &str,
        kind: ArtifactKind,
        scope: ObservationScope,
        observed_at: u64,
        byte_len: u64,
    ) -> ArtifactDescriptor {
        descriptor_with_stamp(artifact_id, kind, scope, temporal(observed_at), byte_len)
    }

    #[test]
    fn sensitive_artifacts_are_refused_without_a_valid_grant() {
        let mut registry = SensitiveArtifactRegistry::default();
        let id = ArtifactId::new("artifact-1").unwrap();
        assert_eq!(
            registry
                .authorize_read(&id, &scope(), false, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let mut expired = grant(ArtifactKind::Screenshot, false);
        expired.expires_at = NOW;
        assert_eq!(
            registry
                .admit(
                    &expired,
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::SensitiveArtifactDenied
        );

        let mut unnamed = grant(ArtifactKind::Screenshot, false);
        unnamed.grant_id = String::new();
        assert_eq!(
            registry
                .admit(
                    &unnamed,
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::SensitiveArtifactDenied
        );

        let mut zero_bytes = grant(ArtifactKind::Screenshot, false);
        zero_bytes.maximum_bytes = 0;
        assert_eq!(
            registry
                .admit(
                    &zero_bytes,
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::SensitiveArtifactDenied
        );

        let mut zero_age = grant(ArtifactKind::Screenshot, false);
        zero_age.maximum_age_ms = 0;
        assert_eq!(
            registry
                .admit(
                    &zero_age,
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::SensitiveArtifactDenied
        );

        let mut invalid_scope_grant = grant(ArtifactKind::Screenshot, false);
        invalid_scope_grant.scope.authority_scope = String::new();
        assert_eq!(
            registry
                .admit(
                    &invalid_scope_grant,
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::InvalidRequest
        );

        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor(
                        "artifact-1",
                        ArtifactKind::Screenshot,
                        scope_with("other-target"),
                        NOW.0,
                        64,
                    ),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor("artifact-1", ArtifactKind::OcrText, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 0),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );

        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor(
                        "artifact-1",
                        ArtifactKind::Screenshot,
                        scope(),
                        NOW.0,
                        1_025
                    ),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );

        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor(
                        "artifact-1",
                        ArtifactKind::Screenshot,
                        scope(),
                        NOW.0 + 1,
                        64,
                    ),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::Stale
        );

        assert!(registry.is_empty());
    }

    #[test]
    fn a_grant_is_scoped_to_its_kind_scope_remote_flag_and_lifetime() {
        let mut registry = SensitiveArtifactRegistry::default();
        let record = registry
            .admit(
                &grant(ArtifactKind::Screenshot, false),
                descriptor(
                    "artifact-local",
                    ArtifactKind::Screenshot,
                    scope(),
                    NOW.0,
                    128,
                ),
                NOW,
            )
            .unwrap();
        assert!(!record.remote_allowed);
        assert_eq!(record.grant_id, "artifact-grant-1");
        assert_eq!(record.expires_at, TimestampMs(6_000));
        let id = record.artifact_id.clone();

        assert!(registry.authorize_read(&id, &scope(), false, NOW).is_ok());
        assert_eq!(
            registry
                .authorize_read(&id, &scope(), true, NOW)
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );
        assert_eq!(
            registry
                .authorize_read(&id, &scope_with("other-target"), false, NOW)
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );
        assert!(
            registry
                .authorize_read(&id, &scope(), false, TimestampMs(5_999))
                .is_ok()
        );
        assert_eq!(
            registry
                .authorize_read(&id, &scope(), false, TimestampMs(6_000))
                .unwrap_err(),
            ObservationError::Stale
        );
    }

    #[test]
    fn the_registry_retains_redacted_metadata_only() {
        let mut registry = SensitiveArtifactRegistry::new(2, 100);
        let original = descriptor("artifact-1", ArtifactKind::Screenshot, scope(), NOW.0, 64);
        let record = registry
            .admit(
                &grant(ArtifactKind::Screenshot, false),
                original.clone(),
                NOW,
            )
            .unwrap()
            .clone();

        assert_eq!(record.content_sha256, original.content_sha256);
        assert_eq!(record.byte_len, original.byte_len);
        assert_eq!(registry.len(), 1);

        let serialized = serde_json::to_string(&record).unwrap();
        for absent in [
            "\"bytes\"",
            "\"payload\"",
            "\"ocr_text\"",
            "\"raw_content\"",
        ] {
            assert!(!serialized.contains(absent));
        }
        assert!(serialized.contains("\"content_sha256\""));
        assert!(!format!("{registry:?}").contains("recognisable-artifact-content"));

        assert_eq!(
            registry
                .admit(&grant(ArtifactKind::Screenshot, false), original, NOW)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor("artifact-2", ArtifactKind::Screenshot, scope(), NOW.0, 64,),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );

        let mut zero_capacity = SensitiveArtifactRegistry::new(0, 100);
        assert_eq!(
            zero_capacity
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor("artifact-3", ArtifactKind::Screenshot, scope(), NOW.0, 1,),
                    NOW,
                )
                .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );
    }

    #[test]
    fn temporal_links_between_artifacts_are_validated_not_assumed() {
        let mut registry = SensitiveArtifactRegistry::default();
        let screenshot = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::Screenshot, true),
                    descriptor("shot-1", ArtifactKind::Screenshot, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        let ocr = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::OcrText, true),
                    descriptor("ocr-1", ArtifactKind::OcrText, scope(), NOW.0, 64),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };

        let link = registry
            .link_temporally(&screenshot, &ocr, 100, NOW)
            .unwrap();
        assert_eq!(link.screenshot_id, screenshot);
        assert_eq!(link.ocr_id, ocr);
        assert_eq!(link.scope, scope());
        assert_eq!(link.observation_generation, 1);
        assert_eq!(link.maximum_skew_ms, 100);
        assert_eq!(link.transform_generation, None);

        assert_eq!(
            registry
                .link_temporally(&ocr, &screenshot, 100, NOW)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            registry
                .link_temporally(&screenshot, &ocr, 0, NOW)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            registry
                .link_temporally(&screenshot, &ArtifactId::new("missing").unwrap(), 100, NOW,)
                .unwrap_err(),
            ObservationError::Stale
        );

        let other_clock = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::OcrText, true),
                    descriptor_with_stamp(
                        "ocr-clock",
                        ArtifactKind::OcrText,
                        scope(),
                        ArtifactTemporalMetadata {
                            stamp: stamp(NOW.0, "boot-other", 1, false),
                            frame_sequence: None,
                            tree_revision: None,
                        },
                        64,
                    ),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        assert_eq!(
            registry
                .link_temporally(&screenshot, &other_clock, 100, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let other_generation = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::OcrText, true),
                    descriptor_with_stamp(
                        "ocr-generation",
                        ArtifactKind::OcrText,
                        scope(),
                        ArtifactTemporalMetadata {
                            stamp: stamp(NOW.0, "boot-artifact", 2, false),
                            frame_sequence: None,
                            tree_revision: None,
                        },
                        64,
                    ),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        assert_eq!(
            registry
                .link_temporally(&screenshot, &other_generation, 100, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let skewed = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::OcrText, true),
                    descriptor_with_stamp(
                        "ocr-skewed",
                        ArtifactKind::OcrText,
                        scope(),
                        temporal(NOW.0 - 100),
                        64,
                    ),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        assert_eq!(
            registry
                .link_temporally(&screenshot, &skewed, 50, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );

        let other_scope = scope_with("target-2");
        let foreign_ocr = {
            let record = registry
                .admit(
                    &grant_in(other_scope.clone(), ArtifactKind::OcrText, true),
                    descriptor("ocr-foreign", ArtifactKind::OcrText, other_scope, NOW.0, 64),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        assert_eq!(
            registry
                .link_temporally(&screenshot, &foreign_ocr, 100, NOW)
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let discontinuous = descriptor_with_stamp(
            "ocr-discontinuous",
            ArtifactKind::OcrText,
            scope(),
            ArtifactTemporalMetadata {
                stamp: stamp(NOW.0, "boot-artifact", 1, true),
                frame_sequence: None,
                tree_revision: None,
            },
            64,
        );
        assert_eq!(
            registry
                .admit(&grant(ArtifactKind::OcrText, true), discontinuous, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );
    }

    #[test]
    fn revoke_is_bounded_to_one_exact_scope() {
        let mut registry = SensitiveArtifactRegistry::default();
        let first = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::Screenshot, false),
                    descriptor("shot-a", ArtifactKind::Screenshot, scope(), NOW.0, 16),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        let second = {
            let record = registry
                .admit(
                    &grant(ArtifactKind::OcrText, false),
                    descriptor("ocr-a", ArtifactKind::OcrText, scope(), NOW.0, 16),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };
        let other_scope = scope_with("target-2");
        let foreign = {
            let record = registry
                .admit(
                    &grant_in(other_scope.clone(), ArtifactKind::Screenshot, false),
                    descriptor(
                        "shot-b",
                        ArtifactKind::Screenshot,
                        other_scope.clone(),
                        NOW.0,
                        16,
                    ),
                    NOW,
                )
                .unwrap();
            record.artifact_id.clone()
        };

        assert!(
            registry
                .authorize_read(&second, &scope(), false, NOW)
                .is_ok()
        );
        assert_eq!(registry.len(), 3);
        assert_eq!(registry.revoke_scope(&scope()), 2);
        assert_eq!(registry.len(), 1);
        assert_eq!(
            registry
                .authorize_read(&first, &scope(), false, NOW)
                .unwrap_err(),
            ObservationError::Stale
        );
        assert!(
            registry
                .authorize_read(&foreign, &other_scope, false, NOW)
                .is_ok()
        );

        registry.clear();
        assert!(registry.is_empty());
    }

    #[test]
    fn artifact_identifier_is_bounded_to_safe_ascii() {
        assert!(ArtifactId::new("artifact:1_v2.3-x").is_ok());
        let long = "a".repeat(129);
        for invalid in ["", "has space", long.as_str()] {
            assert_eq!(
                ArtifactId::new(invalid).unwrap_err(),
                ObservationError::InvalidRequest
            );
        }
        assert_eq!(
            ArtifactId::new("artifact-1").unwrap().as_str(),
            "artifact-1"
        );
    }
}
