use crate::model::{DeploymentMode, Direction, ErrorCode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorClass {
    HumanBrokerVerified,
    AiOrUntrustedSameUser,
    SystemService,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerClass {
    SameUser,
    OtherUser,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanActionKind {
    Tap,
    Swipe,
    InputText,
    PressKey,
    UiReference,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanActionScope {
    pub allowed_actions: BTreeSet<HumanActionKind>,
}

impl HumanActionScope {
    pub fn new(actions: &[HumanActionKind]) -> Result<Self, ErrorCode> {
        if actions.is_empty() {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(Self {
            allowed_actions: actions.iter().copied().collect(),
        })
    }

    pub fn permits(&self, action: HumanActionKind) -> bool {
        self.allowed_actions.contains(&action)
    }
}

/// Fake credential. `mock_proof` is deliberately visible and is never treated
/// as a real broker signature or OS attestation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanCredential {
    pub credential_id: String,
    pub nonce: String,
    pub subject_actor_id: String,
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub os_user_id: String,
    pub os_session_id: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub scope: HumanActionScope,
    pub mock_proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialExpectation {
    pub actor_id: String,
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub os_user_id: String,
    pub os_session_id: String,
    pub action: HumanActionKind,
    pub now: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanCredentialError {
    Invalid,
    Expired,
    Replayed,
    WrongScope,
    BrokerUnavailable,
    Revoked,
}

impl From<HumanCredentialError> for ErrorCode {
    fn from(error: HumanCredentialError) -> Self {
        match error {
            HumanCredentialError::Invalid
            | HumanCredentialError::Expired
            | HumanCredentialError::Revoked => ErrorCode::HumanCredentialInvalid,
            HumanCredentialError::Replayed => ErrorCode::HumanCredentialReplayed,
            HumanCredentialError::WrongScope => ErrorCode::HumanCredentialWrongScope,
            HumanCredentialError::BrokerUnavailable => ErrorCode::BrokerUnavailable,
        }
    }
}

/// Atomic compare-and-consume fake verifier. The nonce set is the entire mock
/// broker state; no process, device, credential store, or network is accessed.
#[derive(Debug)]
pub struct MockHumanCredentialVerifier {
    consumed_nonces: Mutex<BTreeSet<String>>,
    pub broker_available: bool,
}

impl Default for MockHumanCredentialVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl MockHumanCredentialVerifier {
    pub fn new() -> Self {
        Self {
            consumed_nonces: Mutex::new(BTreeSet::new()),
            broker_available: true,
        }
    }

    pub fn verify_and_consume(
        &self,
        credential: &HumanCredential,
        expected: &CredentialExpectation,
    ) -> Result<(), HumanCredentialError> {
        if !self.broker_available {
            return Err(HumanCredentialError::BrokerUnavailable);
        }
        if credential.mock_proof != "mock:human-broker-proof"
            || credential.subject_actor_id.is_empty()
            || credential.nonce.is_empty()
        {
            return Err(HumanCredentialError::Invalid);
        }
        if expected.now < credential.issued_at || expected.now >= credential.expires_at {
            return Err(HumanCredentialError::Expired);
        }
        if credential.subject_actor_id != expected.actor_id
            || credential.device_id != expected.device_id
            || credential.session_id != expected.session_id
            || credential.claim_id != expected.claim_id
            || credential.claim_epoch != expected.claim_epoch
            || credential.os_user_id != expected.os_user_id
            || credential.os_session_id != expected.os_session_id
        {
            return Err(HumanCredentialError::WrongScope);
        }
        if !credential.scope.permits(expected.action) {
            return Err(HumanCredentialError::WrongScope);
        }
        let mut consumed = self.consumed_nonces.lock().unwrap();
        if !consumed.insert(credential.nonce.clone()) {
            return Err(HumanCredentialError::Replayed);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveActionPolicy {
    DenyAi,
    RequireHumanGrant,
    AllowService,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyDecision {
    Allow,
    RequireHumanConfirmation,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensitivePolicy;

impl SensitivePolicy {
    /// Local and remote sensitive actions use the same rule. Transport location
    /// never weakens human confirmation or actor classification.
    pub fn evaluate(
        actor_class: ActorClass,
        sensitive: bool,
        human_grant_active: bool,
        policy: SensitiveActionPolicy,
    ) -> PolicyDecision {
        match policy {
            SensitiveActionPolicy::DenyAi => {
                if actor_class == ActorClass::AiOrUntrustedSameUser {
                    PolicyDecision::Deny
                } else if sensitive && !human_grant_active {
                    PolicyDecision::RequireHumanConfirmation
                } else {
                    PolicyDecision::Allow
                }
            }
            SensitiveActionPolicy::RequireHumanGrant => {
                if sensitive && !human_grant_active {
                    PolicyDecision::RequireHumanConfirmation
                } else if actor_class == ActorClass::AiOrUntrustedSameUser {
                    PolicyDecision::Deny
                } else {
                    PolicyDecision::Allow
                }
            }
            SensitiveActionPolicy::AllowService => {
                if (actor_class == ActorClass::SystemService && !sensitive)
                    || (sensitive && human_grant_active)
                {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny
                }
            }
        }
    }

    pub fn local_remote_parity(
        actor_class: ActorClass,
        sensitive: bool,
        human_grant_active: bool,
        policy: SensitiveActionPolicy,
    ) -> bool {
        Self::evaluate(actor_class, sensitive, human_grant_active, policy)
            == Self::evaluate_remote(actor_class, sensitive, human_grant_active, policy)
    }

    fn evaluate_remote(
        actor_class: ActorClass,
        sensitive: bool,
        human_grant_active: bool,
        policy: SensitiveActionPolicy,
    ) -> PolicyDecision {
        Self::evaluate(actor_class, sensitive, human_grant_active, policy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmergencyFenceDecision {
    Fenced {
        previous_fence_epoch: u64,
        fence_epoch: u64,
        journaled: bool,
    },
    Degraded {
        error: ErrorCode,
        fence_advanced: bool,
    },
    Rejected {
        error: ErrorCode,
    },
}

impl EmergencyFenceDecision {
    pub const fn grants_human_authority(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimConflictDecision {
    pub granted: bool,
    pub owner_class: OwnerClass,
    pub error: Option<ErrorCode>,
}

/// Same-user AI/untrusted callers do not gain human authority from ownership.
pub fn resolve_claim_conflict(owner_class: OwnerClass) -> ClaimConflictDecision {
    match owner_class {
        OwnerClass::SameUser => ClaimConflictDecision {
            granted: false,
            owner_class,
            error: Some(ErrorCode::PermissionDenied),
        },
        OwnerClass::OtherUser => ClaimConflictDecision {
            granted: false,
            owner_class,
            error: Some(ErrorCode::DeviceClaimed),
        },
        OwnerClass::Unknown => ClaimConflictDecision {
            granted: false,
            owner_class,
            error: Some(ErrorCode::OwnershipUncertain),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyParityCase {
    pub mode: DeploymentMode,
    pub direction: Direction,
    pub actor_class: ActorClass,
    pub sensitive: bool,
    pub human_grant_active: bool,
    pub policy: SensitiveActionPolicy,
    pub decision: PolicyDecision,
}

pub fn policy_parity_cases() -> Vec<PolicyParityCase> {
    let mut cases = Vec::new();
    for mode in [
        DeploymentMode::DesktopInstallation,
        DeploymentMode::MobileEmbedded,
    ] {
        for direction in Direction::ALL {
            for actor_class in [
                ActorClass::HumanBrokerVerified,
                ActorClass::AiOrUntrustedSameUser,
                ActorClass::SystemService,
            ] {
                for sensitive in [false, true] {
                    for human_grant_active in [false, true] {
                        for policy in [
                            SensitiveActionPolicy::DenyAi,
                            SensitiveActionPolicy::RequireHumanGrant,
                            SensitiveActionPolicy::AllowService,
                        ] {
                            cases.push(PolicyParityCase {
                                mode,
                                direction,
                                actor_class,
                                sensitive,
                                human_grant_active,
                                policy,
                                decision: SensitivePolicy::evaluate(
                                    actor_class,
                                    sensitive,
                                    human_grant_active,
                                    policy,
                                ),
                            });
                        }
                    }
                }
            }
        }
    }
    cases
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_replay_is_rejected_atomically() {
        let verifier = MockHumanCredentialVerifier::new();
        let credential = HumanCredential {
            credential_id: "credential:1".into(),
            nonce: "nonce:1".into(),
            subject_actor_id: "actor:1".into(),
            device_id: "device:1".into(),
            session_id: "session:1".into(),
            claim_id: "claim:1".into(),
            claim_epoch: 1,
            os_user_id: "user:1".into(),
            os_session_id: "os:1".into(),
            issued_at: 10,
            expires_at: 20,
            scope: HumanActionScope::new(&[HumanActionKind::Tap]).unwrap(),
            mock_proof: "mock:human-broker-proof".into(),
        };
        let expected = CredentialExpectation {
            actor_id: "actor:1".into(),
            device_id: "device:1".into(),
            session_id: "session:1".into(),
            claim_id: "claim:1".into(),
            claim_epoch: 1,
            os_user_id: "user:1".into(),
            os_session_id: "os:1".into(),
            action: HumanActionKind::Tap,
            now: 15,
        };
        assert!(verifier.verify_and_consume(&credential, &expected).is_ok());
        assert_eq!(
            verifier.verify_and_consume(&credential, &expected),
            Err(HumanCredentialError::Replayed)
        );
    }

    #[test]
    fn emergency_fence_never_grants_human_authority() {
        let decision = EmergencyFenceDecision::Fenced {
            previous_fence_epoch: 1,
            fence_epoch: 2,
            journaled: true,
        };
        assert!(!decision.grants_human_authority());
    }
}
