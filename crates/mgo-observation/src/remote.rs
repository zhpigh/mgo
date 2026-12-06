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
