use std::collections::BTreeSet;

use mgo_core::phase1::{
    capability::EvidenceReference,
    identity::{ActorId, TimestampMs},
};
use serde::{Deserialize, Serialize};

use crate::{
    artifact::{ArtifactId, SensitiveArtifactRegistry},
    error::{ObservationError, ObservationResult},
    scope::ObservationScope,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteObservationClass {
    State,
    Frame,
    UiTree,
    Screenshot,
    OcrText,
}

impl RemoteObservationClass {
    pub const fn is_sensitive(self) -> bool {
        matches!(
            self,
            Self::Frame | Self::UiTree | Self::Screenshot | Self::OcrText
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteObservationPolicy {
    pub policy_revision: u64,
    pub allowed_classes: BTreeSet<RemoteObservationClass>,
    pub sensitive_require_artifact_grant: bool,
    pub maximum_age_ms: u64,
}

impl Default for RemoteObservationPolicy {
    fn default() -> Self {
        Self {
            policy_revision: 1,
            allowed_classes: BTreeSet::new(),
            sensitive_require_artifact_grant: true,
            maximum_age_ms: 30_000,
        }
    }
}

impl RemoteObservationPolicy {
    pub fn validate(&self) -> ObservationResult<()> {
        if self.policy_revision == 0 || self.maximum_age_ms == 0 {
            Err(ObservationError::InvalidRequest)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteObservationGrant {
    pub grant_id: String,
    pub scope: ObservationScope,
    pub classes: BTreeSet<RemoteObservationClass>,
    pub granted_by: ActorId,
    pub policy_revision: u64,
    pub expires_at: TimestampMs,
    pub evidence: EvidenceReference,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteObservationAuthorization {
    pub class: RemoteObservationClass,
    pub scope: ObservationScope,
    pub grant_id: String,
    pub policy_revision: u64,
    pub expires_at: TimestampMs,
}

/// Fail-closed guard. There is intentionally no `Default` grant and no API
/// deriving observation access from action access or pairing alone.
#[derive(Debug, Clone)]
pub struct RemoteObservationGuard {
    grant: RemoteObservationGrant,
    policy: RemoteObservationPolicy,
    revoked: bool,
}

impl RemoteObservationGuard {
    pub fn new(
        grant: RemoteObservationGrant,
        policy: RemoteObservationPolicy,
    ) -> ObservationResult<Self> {
        grant.scope.validate()?;
        policy.validate()?;
        if grant.grant_id.is_empty()
            || grant.classes.is_empty()
            || grant.policy_revision != policy.policy_revision
            || grant
                .classes
                .iter()
                .any(|class| !policy.allowed_classes.contains(class))
            || grant.evidence.observed_at > grant.expires_at
        {
            return Err(ObservationError::RemoteObservationDenied);
        }
        Ok(Self {
            grant,
            policy,
            revoked: false,
        })
    }

    pub fn authorize(
        &self,
        class: RemoteObservationClass,
        scope: &ObservationScope,
        now: TimestampMs,
    ) -> ObservationResult<RemoteObservationAuthorization> {
        if self.revoked || now >= self.grant.expires_at {
            return Err(ObservationError::RemoteObservationDenied);
        }
        if !self.grant.classes.contains(&class)
            || !self.policy.allowed_classes.contains(&class)
            || &self.grant.scope != scope
        {
            return Err(ObservationError::RemoteObservationDenied);
        }
        Ok(RemoteObservationAuthorization {
            class,
            scope: scope.clone(),
            grant_id: self.grant.grant_id.clone(),
            policy_revision: self.policy.policy_revision,
            expires_at: self.grant.expires_at,
        })
    }

    /// Sensitive artifacts still need their own local artifact grant. Remote
    /// class access alone never permits screenshot or OCR payload reads.
    pub fn authorize_artifact(
        &mut self,
        class: RemoteObservationClass,
        artifact_id: &ArtifactId,
        scope: &ObservationScope,
        artifacts: &mut SensitiveArtifactRegistry,
        now: TimestampMs,
    ) -> ObservationResult<RemoteObservationAuthorization> {
        if !matches!(
            class,
            RemoteObservationClass::Screenshot | RemoteObservationClass::OcrText
        ) {
            return Err(ObservationError::InvalidRequest);
        }
        let authorization = self.authorize(class, scope, now)?;
        if self.policy.sensitive_require_artifact_grant {
            artifacts.authorize_read(artifact_id, scope, true, now)?;
        }
        Ok(authorization)
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked
    }

    pub fn maximum_age_ms(&self) -> u64 {
        self.policy.maximum_age_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        artifact::{ArtifactDescriptor, ArtifactGrant, ArtifactKind, ArtifactTemporalMetadata},
        scope::ObservationStamp,
    };
    use mgo_core::phase1::{
        capability::{EvidenceKind, Sha256},
        identity::{BootId, DeviceId, EvidenceId, FenceEpoch, MonotonicMillis, SessionId},
    };

    const NOW: TimestampMs = TimestampMs(1_000);

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-remote".into(),
            target_id: "target-remote".into(),
            device_id: DeviceId::new("device-remote").unwrap(),
            session_id: SessionId::new("session-remote").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn scope_with(target_id: &str) -> ObservationScope {
        let mut scope = scope();
        scope.target_id = target_id.into();
        scope
    }

    fn evidence(observed_at: TimestampMs) -> EvidenceReference {
        EvidenceReference {
            evidence_id: EvidenceId::new("evidence-remote").unwrap(),
            kind: EvidenceKind::MockContract,
            source: "mgo-observation-remote-tests".into(),
            source_version: "1".into(),
            observed_at,
            hash: Sha256::from_bytes([8; 32]),
            interpretation: "deterministic mock remote observation grant".into(),
        }
    }

    fn policy() -> RemoteObservationPolicy {
        RemoteObservationPolicy {
            policy_revision: 2,
            allowed_classes: [
                RemoteObservationClass::State,
                RemoteObservationClass::Screenshot,
                RemoteObservationClass::OcrText,
            ]
            .into_iter()
            .collect(),
            sensitive_require_artifact_grant: true,
            maximum_age_ms: 30_000,
        }
    }

    fn grant() -> RemoteObservationGrant {
        RemoteObservationGrant {
            grant_id: "remote-grant-1".into(),
            scope: scope(),
            classes: [
                RemoteObservationClass::State,
                RemoteObservationClass::Screenshot,
            ]
            .into_iter()
            .collect(),
            granted_by: ActorId::new("actor-remote").unwrap(),
            policy_revision: 2,
            expires_at: TimestampMs(2_000),
            evidence: evidence(TimestampMs(1_000)),
        }
    }

    fn artifact_grant(allow_remote: bool) -> ArtifactGrant {
        ArtifactGrant {
            grant_id: "artifact-grant-remote".into(),
            scope: scope(),
            kind: ArtifactKind::Screenshot,
            expires_at: TimestampMs(50_000),
            maximum_bytes: 1_024,
            maximum_age_ms: 5_000,
            allow_remote,
        }
    }

    fn artifact_descriptor(artifact_id: &str) -> ArtifactDescriptor {
        ArtifactDescriptor {
            artifact_id: ArtifactId::new(artifact_id).unwrap(),
            kind: ArtifactKind::Screenshot,
            scope: scope(),
            temporal: ArtifactTemporalMetadata {
                stamp: ObservationStamp {
                    capture_clock_id: BootId::new("boot-remote").unwrap(),
                    captured_at: MonotonicMillis(NOW.0),
                    observed_at: NOW,
                    generation: 1,
                    transform_generation: None,
                    discontinuity: false,
                },
                frame_sequence: Some(10),
                tree_revision: None,
            },
            content_sha256: Sha256::from_bytes([9; 32]),
            byte_len: 64,
        }
    }

    #[test]
    fn remote_observation_is_denied_without_a_matching_grant() {
        assert!(RemoteObservationGuard::new(grant(), policy()).is_ok());

        let mut empty_id = grant();
        empty_id.grant_id = String::new();
        assert_eq!(
            RemoteObservationGuard::new(empty_id, policy()).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut no_classes = grant();
        no_classes.classes.clear();
        assert_eq!(
            RemoteObservationGuard::new(no_classes, policy()).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut wrong_revision = grant();
        wrong_revision.policy_revision = 3;
        assert_eq!(
            RemoteObservationGuard::new(wrong_revision, policy()).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut overreach = grant();
        overreach.classes.insert(RemoteObservationClass::Frame);
        assert_eq!(
            RemoteObservationGuard::new(overreach, policy()).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut late_evidence = grant();
        late_evidence.evidence.observed_at = TimestampMs(3_000);
        assert_eq!(
            RemoteObservationGuard::new(late_evidence, policy()).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut invalid_scope = grant();
        invalid_scope.scope.authority_scope = String::new();
        assert_eq!(
            RemoteObservationGuard::new(invalid_scope, policy()).unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut invalid_policy = policy();
        invalid_policy.policy_revision = 0;
        assert_eq!(
            invalid_policy.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            RemoteObservationGuard::new(grant(), invalid_policy).unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn authorize_admits_only_the_granted_class_scope_and_live_authority() {
        let guard = RemoteObservationGuard::new(grant(), policy()).unwrap();
        let authorization = guard
            .authorize(RemoteObservationClass::State, &scope(), TimestampMs(1_500))
            .unwrap();
        assert_eq!(authorization.class, RemoteObservationClass::State);
        assert_eq!(authorization.scope, scope());
        assert_eq!(authorization.grant_id, "remote-grant-1");
        assert_eq!(authorization.policy_revision, 2);
        assert_eq!(authorization.expires_at, TimestampMs(2_000));
        assert_eq!(guard.maximum_age_ms(), 30_000);

        assert_eq!(
            guard
                .authorize(RemoteObservationClass::Frame, &scope(), TimestampMs(1_500),)
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );
        assert_eq!(
            guard
                .authorize(
                    RemoteObservationClass::State,
                    &scope_with("other-target"),
                    TimestampMs(1_500),
                )
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );
        assert_eq!(
            guard
                .authorize(RemoteObservationClass::State, &scope(), TimestampMs(2_000))
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let mut revoked = RemoteObservationGuard::new(grant(), policy()).unwrap();
        revoked.revoke();
        assert!(revoked.is_revoked());
        assert_eq!(
            revoked
                .authorize(RemoteObservationClass::State, &scope(), TimestampMs(1_500))
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );
    }

    #[test]
    fn remote_observation_policy_fails_closed_by_default() {
        let default_policy = RemoteObservationPolicy::default();
        assert_eq!(default_policy.policy_revision, 1);
        assert!(default_policy.allowed_classes.is_empty());
        assert!(default_policy.sensitive_require_artifact_grant);
        assert_eq!(default_policy.maximum_age_ms, 30_000);
        default_policy.validate().unwrap();

        let mut default_revision_grant = grant();
        default_revision_grant.policy_revision = 1;
        default_revision_grant.classes = [RemoteObservationClass::State].into_iter().collect();
        assert_eq!(
            RemoteObservationGuard::new(default_revision_grant, default_policy).unwrap_err(),
            ObservationError::RemoteObservationDenied
        );

        let invalid_age = RemoteObservationPolicy {
            maximum_age_ms: 0,
            ..RemoteObservationPolicy::default()
        };
        assert_eq!(
            invalid_age.validate().unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn sensitive_remote_classes_are_named_explicitly() {
        assert!(!RemoteObservationClass::State.is_sensitive());
        for class in [
            RemoteObservationClass::Frame,
            RemoteObservationClass::UiTree,
            RemoteObservationClass::Screenshot,
            RemoteObservationClass::OcrText,
        ] {
            assert!(class.is_sensitive());
        }
    }

    #[test]
    fn remote_artifact_access_needs_both_remote_class_and_artifact_grant() {
        let mut guard = RemoteObservationGuard::new(grant(), policy()).unwrap();
        let mut registry = SensitiveArtifactRegistry::default();
        let artifact_id = ArtifactId::new("remote-artifact-1").unwrap();

        assert_eq!(
            guard
                .authorize_artifact(
                    RemoteObservationClass::State,
                    &artifact_id,
                    &scope(),
                    &mut registry,
                    NOW,
                )
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            guard
                .authorize_artifact(
                    RemoteObservationClass::Screenshot,
                    &artifact_id,
                    &scope(),
                    &mut registry,
                    NOW,
                )
                .unwrap_err(),
            ObservationError::Stale
        );

        registry
            .admit(
                &artifact_grant(true),
                artifact_descriptor("remote-artifact-1"),
                NOW,
            )
            .unwrap();
        let authorization = guard
            .authorize_artifact(
                RemoteObservationClass::Screenshot,
                &artifact_id,
                &scope(),
                &mut registry,
                TimestampMs(1_500),
            )
            .unwrap();
        assert_eq!(authorization.class, RemoteObservationClass::Screenshot);

        let mut local_only = SensitiveArtifactRegistry::default();
        local_only
            .admit(
                &artifact_grant(false),
                artifact_descriptor("remote-artifact-local"),
                NOW,
            )
            .unwrap();
        assert_eq!(
            guard
                .authorize_artifact(
                    RemoteObservationClass::Screenshot,
                    &ArtifactId::new("remote-artifact-local").unwrap(),
                    &scope(),
                    &mut local_only,
                    TimestampMs(1_500),
                )
                .unwrap_err(),
            ObservationError::RemoteObservationDenied
        );
    }
}
