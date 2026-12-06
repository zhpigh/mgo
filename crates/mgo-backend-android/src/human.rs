//! Human takeover authority built on the frozen WP1 credential/grant types.
//!
//! Proof verification and nonce consumption are delegated to an atomic broker
//! verifier. The registry only issues a grant after the caller has committed the
//! controller fence and backend cancellation request.

use crate::{AndroidError, device::AndroidCapabilityRecord};
use mgo_core::phase1::{
    human::{
        ActorIdentity, CredentialExpectation, HumanActionGrant, HumanActionScope, HumanGrantState,
        HumanTakeoverCredential, HumanTakeoverRequest, HumanTakeoverVerifier,
        VerifiedHumanIdentity,
    },
    identity::{CredentialId, FenceEpoch, GrantId, TimestampMs},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub const HUMAN_GRANT_TTL_MS: u64 = 60_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverContext {
    pub device_id: String,
    pub session_id: String,
    pub previous_fence_epoch: u64,
    pub fence_epoch: u64,
    pub requested_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanGrantView {
    pub grant: HumanActionGrant,
    /// Redacted transition evidence suitable for daemon responses and audit.
    pub transition: String,
}

pub trait HumanTakeoverAuthority: Send + Sync {
    fn takeover(
        &self,
        request: &HumanTakeoverRequest,
        context: &HumanTakeoverContext,
    ) -> Result<HumanGrantView, AndroidError>;
    fn validate_grant(
        &self,
        grant_id: &GrantId,
        device_id: &str,
        session_id: &str,
        fence_epoch: u64,
        now_ms: u64,
    ) -> Result<HumanActionGrant, AndroidError>;
    fn release_grant(&self, grant_id: &GrantId) -> Result<(), AndroidError>;
    fn grant(&self, grant_id: &GrantId) -> Option<HumanActionGrant>;
    fn active_grants(&self) -> Vec<HumanActionGrant>;
    fn revoke_grants(&self) -> Result<Vec<HumanActionGrant>, AndroidError>;
}

pub struct HumanGrantRegistry {
    verifier: Arc<dyn HumanTakeoverVerifier>,
    grants: Mutex<BTreeMap<GrantId, HumanActionGrant>>,
    next_grant: Mutex<u64>,
    /// Monotonic revocation barrier. A takeover captures this before proof
    /// verification and may insert a grant only if no revocation committed in
    /// the meantime. This closes the verify/insert versus revoke race.
    revocation_generation: AtomicU64,
}

impl HumanGrantRegistry {
    pub fn new(verifier: Arc<dyn HumanTakeoverVerifier>) -> Self {
        Self {
            verifier,
            grants: Mutex::new(BTreeMap::new()),
            next_grant: Mutex::new(1),
            revocation_generation: AtomicU64::new(0),
        }
    }

    fn issue_grant(
        &self,
        request: &HumanTakeoverRequest,
        context: &HumanTakeoverContext,
        verified: VerifiedHumanIdentity,
        revocation_generation: u64,
    ) -> Result<HumanActionGrant, AndroidError> {
        if verified.actor_id != request.credential.subject_actor_id
            || verified.credential_id != request.credential.credential_id
        {
            return Err(AndroidError::HumanCredentialWrongScope);
        }
        let now = TimestampMs(context.requested_at_ms);
        let expires_at = TimestampMs(
            context
                .requested_at_ms
                .saturating_add(HUMAN_GRANT_TTL_MS)
                .min(request.credential.expires_at.0),
        );
        if expires_at <= now {
            return Err(AndroidError::HumanCredentialExpired);
        }
        let mut next = self.next_grant.lock().unwrap();
        let grant_id = GrantId::new(format!(
            "grant-{}-{}",
            request.credential.credential_id, *next
        ))
        .map_err(|_| AndroidError::InvalidData)?;
        *next = next.checked_add(1).ok_or(AndroidError::InvalidData)?;
        let grant = HumanActionGrant {
            grant_id: grant_id.clone(),
            credential_id: request.credential.credential_id.clone(),
            actor_id: verified.actor_id,
            device_id: request.credential.device_id.clone(),
            session_id: request.credential.session_id.clone(),
            claim_id: request.credential.claim_id.clone(),
            claim_epoch: request.credential.claim_epoch,
            fence_epoch: FenceEpoch::new(context.fence_epoch),
            os_user_id: request.credential.os_user_id.clone(),
            os_session_id: request.credential.os_session_id.clone(),
            issued_at: now,
            expires_at,
            scope: request.credential.scope.clone(),
            state: HumanGrantState::Active,
            revoked_at: None,
        };
        grant.validate().map_err(|_| AndroidError::InvalidData)?;
        let mut grants = self.grants.lock().unwrap();
        if self.revocation_generation.load(Ordering::SeqCst) != revocation_generation {
            return Err(AndroidError::HumanActionNotAuthorized);
        }
        grants.insert(grant_id, grant.clone());
        Ok(grant)
    }
}

impl HumanTakeoverAuthority for HumanGrantRegistry {
    fn takeover(
        &self,
        request: &HumanTakeoverRequest,
        context: &HumanTakeoverContext,
    ) -> Result<HumanGrantView, AndroidError> {
        request
            .actor
            .validate()
            .map_err(|_| AndroidError::HumanCredentialInvalid)?;
        request
            .credential
            .validate()
            .map_err(|_| AndroidError::HumanCredentialInvalid)?;
        if !actor_is_human(&request.actor)
            || request.actor.os_user_id.as_ref() != Some(&request.credential.os_user_id)
            || request.actor.os_session_id.as_ref() != Some(&request.credential.os_session_id)
            || request.credential.device_id.as_str() != context.device_id
            || request.credential.session_id.as_str() != context.session_id
            || context.previous_fence_epoch >= context.fence_epoch
            || context.fence_epoch == 0
            || request.requested_at.0 < request.credential.issued_at.0
            || request.requested_at.0 >= request.credential.expires_at.0
        {
            return Err(AndroidError::HumanCredentialWrongScope);
        }
        let expected = CredentialExpectation {
            actor_id: request.actor.actor_id.clone(),
            device_id: request.credential.device_id.clone(),
            session_id: request.credential.session_id.clone(),
            claim_id: request.credential.claim_id.clone(),
            claim_epoch: request.credential.claim_epoch,
            os_user_id: request
                .actor
                .os_user_id
                .clone()
                .ok_or(AndroidError::HumanCredentialWrongScope)?,
            os_session_id: request
                .actor
                .os_session_id
                .clone()
                .ok_or(AndroidError::HumanCredentialWrongScope)?,
            now: request.requested_at,
        };
        let revocation_generation = self.revocation_generation.load(Ordering::SeqCst);
        let verified = self
            .verifier
            .verify_and_consume(&request.credential, &expected)
            .map_err(|error| match error {
                mgo_core::phase1::human::HumanCredentialError::Invalid => {
                    AndroidError::HumanCredentialInvalid
                }
                mgo_core::phase1::human::HumanCredentialError::Expired => {
                    AndroidError::HumanCredentialExpired
                }
                mgo_core::phase1::human::HumanCredentialError::Replayed => {
                    AndroidError::HumanCredentialReplayed
                }
                mgo_core::phase1::human::HumanCredentialError::WrongScope => {
                    AndroidError::HumanCredentialWrongScope
                }
                mgo_core::phase1::human::HumanCredentialError::BrokerUnavailable => {
                    AndroidError::BrokerUnavailable
                }
                mgo_core::phase1::human::HumanCredentialError::Revoked => {
                    AndroidError::TrustRevoked
                }
            })?;
        let grant = self.issue_grant(request, context, verified, revocation_generation)?;
        Ok(HumanGrantView {
            grant,
            transition: "human_takeover_fenced".into(),
        })
    }

    fn validate_grant(
        &self,
        grant_id: &GrantId,
        device_id: &str,
        session_id: &str,
        fence_epoch: u64,
        now_ms: u64,
    ) -> Result<HumanActionGrant, AndroidError> {
        let grants = self.grants.lock().unwrap();
        let grant = grants
            .get(grant_id)
            .cloned()
            .ok_or(AndroidError::HumanActionNotAuthorized)?;
        if grant.state != HumanGrantState::Active
            || grant.revoked_at.is_some()
            || grant.device_id.as_str() != device_id
            || grant.session_id.as_str() != session_id
            || grant.fence_epoch.get() != fence_epoch
            || now_ms < grant.issued_at.0
            || now_ms >= grant.expires_at.0
        {
            return Err(AndroidError::HumanActionNotAuthorized);
        }
        Ok(grant)
    }

    fn release_grant(&self, grant_id: &GrantId) -> Result<(), AndroidError> {
        let mut grants = self.grants.lock().unwrap();
        let grant = grants
            .get_mut(grant_id)
            .ok_or(AndroidError::HumanActionNotAuthorized)?;
        if grant.state != HumanGrantState::Active {
            return Err(AndroidError::HumanActionNotAuthorized);
        }
        grant.state = HumanGrantState::Released;
        grant.revoked_at = Some(TimestampMs(now_ms()));
        Ok(())
    }

    fn grant(&self, grant_id: &GrantId) -> Option<HumanActionGrant> {
        self.grants.lock().unwrap().get(grant_id).cloned()
    }

    fn active_grants(&self) -> Vec<HumanActionGrant> {
        self.grants
            .lock()
            .unwrap()
            .values()
            .filter(|grant| grant.state == HumanGrantState::Active)
            .cloned()
            .collect()
    }

    fn revoke_grants(&self) -> Result<Vec<HumanActionGrant>, AndroidError> {
        let now = TimestampMs(now_ms());
        let mut revoked = Vec::new();
        let mut grants = self.grants.lock().unwrap();
        self.revocation_generation.fetch_add(1, Ordering::SeqCst);
        for grant in grants.values_mut() {
            if grant.state == HumanGrantState::Active {
                grant.state = HumanGrantState::Revoked;
                grant.revoked_at = Some(now);
                revoked.push(grant.clone());
            }
        }
        Ok(revoked)
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Deterministic test broker. It is never constructed by the production daemon.
pub struct MockHumanVerifier {
    expected_nonce: mgo_core::phase1::identity::Nonce,
    consumed: Mutex<bool>,
}

impl MockHumanVerifier {
    pub fn new(expected_nonce: mgo_core::phase1::identity::Nonce) -> Self {
        Self {
            expected_nonce,
            consumed: Mutex::new(false),
        }
    }
}

impl HumanTakeoverVerifier for MockHumanVerifier {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, mgo_core::phase1::human::HumanCredentialError> {
        use mgo_core::phase1::human::{ActorClass, HumanCredentialError};
        let mut consumed = self.consumed.lock().unwrap();
        if *consumed {
            return Err(HumanCredentialError::Replayed);
        }
        if credential.nonce != self.expected_nonce
            || credential.subject_actor_id != expected.actor_id
            || credential.device_id != expected.device_id
            || credential.session_id != expected.session_id
            || credential.claim_id != expected.claim_id
            || credential.claim_epoch != expected.claim_epoch
            || credential.os_user_id != expected.os_user_id
            || credential.os_session_id != expected.os_session_id
            || expected.now < credential.issued_at
            || expected.now >= credential.expires_at
        {
            return Err(HumanCredentialError::WrongScope);
        }
        *consumed = true;
        Ok(VerifiedHumanIdentity {
            actor_id: credential.subject_actor_id.clone(),
            credential_id: credential.credential_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
        })
    }
}

pub fn default_human_capabilities() -> Vec<AndroidCapabilityRecord> {
    vec![AndroidCapabilityRecord {
        capability: crate::device::AndroidCapability::HumanTakeover,
        state: crate::device::CapabilityState::Implemented,
        evidence: "wp1-human-credential-grant-contract",
        reason: "Fence-before-grant flow implemented; production broker remains caller-provided.",
    }]
}

pub fn scope_for_actions() -> Result<HumanActionScope, AndroidError> {
    HumanActionScope::new(vec![
        mgo_core::phase1::human::HumanActionKind::Tap,
        mgo_core::phase1::human::HumanActionKind::Swipe,
        mgo_core::phase1::human::HumanActionKind::InputText,
        mgo_core::phase1::human::HumanActionKind::PressKey,
    ])
    .map_err(|_| AndroidError::InvalidData)
}

pub fn credential_id(value: &str) -> Result<CredentialId, AndroidError> {
    CredentialId::new(value).map_err(|_| AndroidError::InvalidRequest)
}

pub fn actor_is_human(actor: &ActorIdentity) -> bool {
    actor.actor_class == mgo_core::phase1::human::ActorClass::HumanBrokerVerified
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        action::SensitiveText,
        human::{
            ActorClass, CredentialProof, HumanCredentialError, HumanTakeoverCredential,
            HumanTakeoverRequest,
        },
        identity::{
            ActorId, ClaimEpoch, ClaimId, CredentialId, DeviceId, Nonce, OsSessionId, OsUserId,
            SessionId,
        },
    };
    use std::sync::Weak;

    struct RevokingVerifier {
        registry: Mutex<Option<Weak<HumanGrantRegistry>>>,
        nonce: Nonce,
    }

    impl HumanTakeoverVerifier for RevokingVerifier {
        fn verify_and_consume(
            &self,
            credential: &HumanTakeoverCredential,
            _: &CredentialExpectation,
        ) -> Result<VerifiedHumanIdentity, mgo_core::phase1::human::HumanCredentialError> {
            let registry = self
                .registry
                .lock()
                .unwrap()
                .as_ref()
                .and_then(Weak::upgrade)
                .expect("registry must outlive verification");
            registry.revoke_grants().unwrap();
            if credential.nonce != self.nonce {
                return Err(HumanCredentialError::WrongScope);
            }
            Ok(VerifiedHumanIdentity {
                actor_id: credential.subject_actor_id.clone(),
                credential_id: credential.credential_id.clone(),
                actor_class: ActorClass::HumanBrokerVerified,
            })
        }
    }

    fn request(now: u64) -> HumanTakeoverRequest {
        let actor_id = ActorId::new("human-1").unwrap();
        let os_user_id = OsUserId::new("user-1").unwrap();
        let os_session_id = OsSessionId::new("session-1").unwrap();
        HumanTakeoverRequest {
            actor: ActorIdentity {
                actor_id: actor_id.clone(),
                actor_class: ActorClass::HumanBrokerVerified,
                os_user_id: Some(os_user_id.clone()),
                os_session_id: Some(os_session_id.clone()),
                harness: None,
            },
            credential: HumanTakeoverCredential {
                credential_id: CredentialId::new("credential-1").unwrap(),
                issuer: "mock-broker".into(),
                subject_actor_id: actor_id,
                nonce: Nonce::new("mock-human-nonce-0001").unwrap(),
                device_id: DeviceId::new("android-mock-1").unwrap(),
                session_id: SessionId::new("session-1").unwrap(),
                claim_id: ClaimId::new("claim-1").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                os_user_id,
                os_session_id,
                issued_at: TimestampMs(now),
                expires_at: TimestampMs(now + HUMAN_GRANT_TTL_MS),
                scope: scope_for_actions().unwrap(),
                proof: CredentialProof::OsAttestation {
                    method: "mock".into(),
                    attestation: SensitiveText::new("mock-proof"),
                },
            },
            requested_at: TimestampMs(now),
        }
    }

    #[test]
    fn revocation_during_verification_prevents_a_late_grant() {
        let verifier = Arc::new(RevokingVerifier {
            registry: Mutex::new(None),
            nonce: Nonce::new("mock-human-nonce-0001").unwrap(),
        });
        let registry = Arc::new(HumanGrantRegistry::new(verifier.clone()));
        *verifier.registry.lock().unwrap() = Some(Arc::downgrade(&registry));
        let now = now_ms();
        let context = HumanTakeoverContext {
            device_id: "android-mock-1".into(),
            session_id: "session-1".into(),
            previous_fence_epoch: 0,
            fence_epoch: 1,
            requested_at_ms: now,
        };

        assert!(matches!(
            registry.takeover(&request(now), &context),
            Err(AndroidError::HumanActionNotAuthorized)
        ));
        assert!(registry.active_grants().is_empty());
    }
}
