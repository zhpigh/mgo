use serde::{Deserialize, Deserializer, Serialize};

use crate::phase1::{
    action::{ActionPayload, SensitiveText},
    claim::ClaimScope,
    error::{ContractError, ErrorCode, ProtocolError},
    identity::{
        ActorId, ClaimEpoch, ClaimId, CredentialId, DeviceId, FenceEpoch, GrantId, Nonce,
        OsSessionId, OsUserId, SessionId, TimestampMs,
    },
    session::{DeviceSession, DeviceSessionState},
};

/// Actor classification is assigned from authenticated transport/broker
/// evidence, never from a caller-supplied display name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ActorClass {
    HumanBrokerVerified,
    AiOrUntrustedSameUser,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessMetadata {
    pub name: String,
    pub run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActorIdentity {
    pub actor_id: ActorId,
    pub actor_class: ActorClass,
    pub os_user_id: Option<OsUserId>,
    pub os_session_id: Option<OsSessionId>,
    pub harness: Option<HarnessMetadata>,
}

impl ActorIdentity {
    pub fn validate(&self) -> Result<(), ContractError> {
        match self.actor_class {
            ActorClass::HumanBrokerVerified => {
                if self.os_user_id.is_none() || self.os_session_id.is_none() {
                    return Err(ContractError::InvalidScope);
                }
            }
            ActorClass::AiOrUntrustedSameUser => {
                if self.os_user_id.is_some() || self.os_session_id.is_some() {
                    return Err(ContractError::InvalidScope);
                }
            }
        }
        if let Some(harness) = &self.harness {
            crate::phase1::bounds::text(&harness.name, 256)?;
            crate::phase1::bounds::text(&harness.run_id, 256)?;
        }
        Ok(())
    }

    pub fn ai_or_untrusted_same_user(actor_id: ActorId) -> Self {
        Self {
            actor_id,
            actor_class: ActorClass::AiOrUntrustedSameUser,
            os_user_id: None,
            os_session_id: None,
            harness: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanActionKind {
    Tap,
    Swipe,
    InputText,
    PressKey,
    UiReference,
    Release,
    LaunchApp,
}

impl HumanActionKind {
    pub fn for_action(action: &ActionPayload) -> Self {
        match action {
            ActionPayload::Tap { .. } => Self::Tap,
            ActionPayload::Swipe { .. } => Self::Swipe,
            ActionPayload::InputText { .. } => Self::InputText,
            ActionPayload::PressKey { .. } => Self::PressKey,
            ActionPayload::UiReference { .. } => Self::UiReference,
            ActionPayload::LaunchApp { .. } => Self::LaunchApp,
        }
    }
}

/// Closed human authority scope. An empty action set is invalid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HumanActionScope {
    pub allowed_actions: Vec<HumanActionKind>,
}

impl<'de> Deserialize<'de> for HumanActionScope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Representation {
            allowed_actions: Vec<HumanActionKind>,
        }
        Self::new(Representation::deserialize(deserializer)?.allowed_actions)
            .map_err(serde::de::Error::custom)
    }
}

impl HumanActionScope {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::collection(
            self.allowed_actions.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        if self.allowed_actions.is_empty() {
            return Err(ContractError::InvalidScope);
        }
        if self
            .allowed_actions
            .windows(2)
            .any(|pair| pair[0] as u8 >= pair[1] as u8)
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    pub fn new(allowed_actions: Vec<HumanActionKind>) -> Result<Self, ContractError> {
        let mut unique = allowed_actions;
        unique.sort_by_key(|action| *action as u8);
        unique.dedup();
        let scope = Self {
            allowed_actions: unique,
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn permits(&self, action: HumanActionKind) -> bool {
        self.allowed_actions.contains(&action)
    }
}

/// Opaque broker proof. It may cross only the authenticated broker/daemon
/// boundary; `Debug` is redacted and audit records never contain this value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialProof {
    BrokerSignature {
        key_id: String,
        signature: SensitiveText,
    },
    OsAttestation {
        method: String,
        attestation: SensitiveText,
    },
}

impl CredentialProof {
    pub fn validate(&self) -> Result<(), ContractError> {
        match self {
            Self::BrokerSignature { key_id, signature } => {
                crate::phase1::bounds::text(key_id, 256)?;
                crate::phase1::bounds::proof(signature.expose_to_authenticated_adapter().as_bytes())
            }
            Self::OsAttestation {
                method,
                attestation,
            } => {
                crate::phase1::bounds::text(method, 256)?;
                crate::phase1::bounds::proof(
                    attestation.expose_to_authenticated_adapter().as_bytes(),
                )
            }
        }
    }
}

/// One-time, short-lived Human Control Broker credential. Secret proof material
/// is deliberately separate from the non-secret credential ID used in audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverCredential {
    pub credential_id: CredentialId,
    pub issuer: String,
    pub subject_actor_id: ActorId,
    pub nonce: Nonce,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub os_user_id: OsUserId,
    pub os_session_id: OsSessionId,
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub scope: HumanActionScope,
    pub proof: CredentialProof,
}

impl HumanTakeoverCredential {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::text(&self.issuer, 256)?;
        self.scope.validate()?;
        self.proof.validate()?;
        if self.claim_epoch.get() == 0 || self.issued_at >= self.expires_at {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialExpectation {
    pub actor_id: ActorId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub os_user_id: OsUserId,
    pub os_session_id: OsSessionId,
    pub now: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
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

impl From<HumanCredentialError> for ProtocolError {
    fn from(error: HumanCredentialError) -> Self {
        Self::new(error.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedHumanIdentity {
    pub actor_id: ActorId,
    pub credential_id: CredentialId,
    pub actor_class: ActorClass,
}

/// The broker/verifier implementation must make this operation atomic: proof
/// verification and nonce consumption occur as one compare-and-consume step.
/// A check followed later by a separate consume is not conformant.
pub trait HumanTakeoverVerifier: Send + Sync {
    fn verify_and_consume(
        &self,
        credential: &HumanTakeoverCredential,
        expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanGrantState {
    Active,
    Released,
    Expired,
    Revoked,
    Fenced,
}

/// Separate, revocable authority for human input. It is issued only after the
/// fence transition and adapter exclusivity check have completed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanActionGrant {
    pub grant_id: GrantId,
    pub credential_id: CredentialId,
    pub actor_id: ActorId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub os_user_id: OsUserId,
    pub os_session_id: OsSessionId,
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub scope: HumanActionScope,
    pub state: HumanGrantState,
    pub revoked_at: Option<TimestampMs>,
}

impl HumanActionGrant {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.scope.validate()?;
        if self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || self.issued_at >= self.expires_at
            || self
                .revoked_at
                .is_some_and(|revoked_at| revoked_at < self.issued_at)
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverRequest {
    pub actor: ActorIdentity,
    pub credential: HumanTakeoverCredential,
    pub requested_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeoverFenceTransition {
    pub credential_id: CredentialId,
    pub actor: ActorIdentity,
    pub previous_fence_epoch: FenceEpoch,
    pub fence_epoch: FenceEpoch,
    pub queued_ai_removed: u64,
    pub cancellation_requested: bool,
    pub committed_at: TimestampMs,
    pub grant: HumanActionGrant,
}

/// Accepted means the fence was committed before the grant was issued. Backend
/// cancellation outcome remains a separate [`crate::phase1::action::CancelResult`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the accepted fence transition is the authoritative payload; boxing would change the public domain API without changing wire semantics"
)]
pub enum HumanTakeoverDecision {
    Accepted {
        transition: TakeoverFenceTransition,
    },
    Rejected {
        error: ErrorCode,
        credential_id: Option<CredentialId>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanActionRequest {
    pub grant_id: GrantId,
    pub actor: ActorIdentity,
    pub action: ActionPayload,
    pub expected_fence_epoch: FenceEpoch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HumanActionValidationError {
    NotHuman,
    GrantInactive,
    WrongScope,
    StaleClaim,
    StaleSession,
    StaleFence,
    Expired,
    ActionNotAllowed,
}

impl From<HumanActionValidationError> for ErrorCode {
    fn from(error: HumanActionValidationError) -> Self {
        match error {
            HumanActionValidationError::NotHuman => ErrorCode::HumanActionNotAuthorized,
            HumanActionValidationError::GrantInactive | HumanActionValidationError::Expired => {
                ErrorCode::HumanActionNotAuthorized
            }
            HumanActionValidationError::WrongScope => ErrorCode::HumanCredentialWrongScope,
            HumanActionValidationError::StaleClaim => ErrorCode::StaleClaim,
            HumanActionValidationError::StaleSession => ErrorCode::StaleSession,
            HumanActionValidationError::StaleFence => ErrorCode::StaleFence,
            HumanActionValidationError::ActionNotAllowed => ErrorCode::HumanActionNotAuthorized,
        }
    }
}

impl From<HumanActionValidationError> for ProtocolError {
    fn from(error: HumanActionValidationError) -> Self {
        Self::new(error.into())
    }
}

/// Validate human authority at the same admission boundary as AI actions.
pub fn validate_human_action(
    request: &HumanActionRequest,
    grant: &HumanActionGrant,
    session: &DeviceSession,
    claim_scope: &ClaimScope,
    now: TimestampMs,
) -> Result<(), HumanActionValidationError> {
    if request.actor.validate().is_err()
        || request.action.validate_bounds().is_err()
        || grant.validate().is_err()
    {
        return Err(HumanActionValidationError::WrongScope);
    }
    if request.actor.actor_class != ActorClass::HumanBrokerVerified
        || request.actor.actor_id != grant.actor_id
        || request.actor.os_user_id != Some(grant.os_user_id.clone())
        || request.actor.os_session_id != Some(grant.os_session_id.clone())
        || grant.state != HumanGrantState::Active
        || grant.revoked_at.is_some()
    {
        return Err(HumanActionValidationError::NotHuman);
    }
    if grant.device_id != session.device_id
        || grant.claim_id != session.claim_id
        || grant.claim_epoch != session.claim_epoch
        || grant.device_id != claim_scope.device_id
        || grant.claim_id != claim_scope.claim_id
        || grant.claim_epoch != claim_scope.claim_epoch
        || grant.os_user_id != claim_scope.os_user_id
        || grant.os_session_id != claim_scope.os_session_id
    {
        return Err(HumanActionValidationError::StaleClaim);
    }
    if grant.session_id != session.session_id
        || !matches!(
            session.state,
            DeviceSessionState::Ready | DeviceSessionState::Degraded
        )
    {
        return Err(HumanActionValidationError::StaleSession);
    }
    if request.expected_fence_epoch != session.fence_epoch
        || grant.fence_epoch != session.fence_epoch
    {
        return Err(HumanActionValidationError::StaleFence);
    }
    if now < grant.issued_at || now >= grant.expires_at {
        return Err(HumanActionValidationError::Expired);
    }
    if request.grant_id != grant.grant_id {
        return Err(HumanActionValidationError::WrongScope);
    }
    if !grant
        .scope
        .permits(HumanActionKind::for_action(&request.action))
    {
        return Err(HumanActionValidationError::ActionNotAllowed);
    }
    Ok(())
}

/// Any authenticated local client may request this fence-only operation. The
/// type contains no credential or grant field, so it cannot issue human input
/// authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmergencyFenceRequest {
    pub actor: ActorIdentity,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub requested_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmergencyFenceDecision {
    Fenced {
        previous_fence_epoch: FenceEpoch,
        fence_epoch: FenceEpoch,
        queued_ai_removed: u64,
        cancellation_requested: bool,
        journaled: bool,
        committed_at: TimestampMs,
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
    pub fn grants_human_authority(&self) -> bool {
        false
    }
}

/// Validate the mandatory fence-before-grant ordering without performing any
/// durable transition in `mgo-core`.
pub fn validate_takeover_transition(
    transition: &TakeoverFenceTransition,
) -> Result<(), ContractError> {
    transition.actor.validate()?;
    transition.grant.validate()?;
    if transition.previous_fence_epoch >= transition.fence_epoch
        || transition.grant.fence_epoch != transition.fence_epoch
        || transition.grant.credential_id != transition.credential_id
        || transition.actor.actor_class != ActorClass::HumanBrokerVerified
        || transition.grant.actor_id != transition.actor.actor_id
        || transition.actor.os_user_id.as_ref() != Some(&transition.grant.os_user_id)
        || transition.actor.os_session_id.as_ref() != Some(&transition.grant.os_session_id)
        || transition.grant.issued_at < transition.committed_at
        || transition.grant.expires_at <= transition.grant.issued_at
        || transition.grant.state != HumanGrantState::Active
        || transition.grant.revoked_at.is_some()
    {
        return Err(ContractError::StaleFence);
    }
    Ok(())
}

/// Validate a takeover decision against the exact credential-bearing request.
/// Accepted decisions must preserve credential scope and may issue only an
/// active grant after the fence commit.
pub fn validate_takeover_decision(
    decision: &HumanTakeoverDecision,
    request: &HumanTakeoverRequest,
) -> Result<(), ContractError> {
    request.actor.validate()?;
    request.credential.validate()?;
    match decision {
        HumanTakeoverDecision::Accepted { transition } => {
            validate_takeover_transition(transition)?;
            let grant = &transition.grant;
            if transition.credential_id != request.credential.credential_id
                || request.requested_at < request.credential.issued_at
                || request.requested_at >= request.credential.expires_at
                || transition.committed_at < request.requested_at
                || grant.device_id != request.credential.device_id
                || grant.session_id != request.credential.session_id
                || grant.claim_id != request.credential.claim_id
                || grant.claim_epoch != request.credential.claim_epoch
                || grant.actor_id != request.credential.subject_actor_id
                || grant.os_user_id != request.credential.os_user_id
                || grant.os_session_id != request.credential.os_session_id
                || grant.scope != request.credential.scope
            {
                return Err(ContractError::InvalidScope);
            }
            Ok(())
        }
        HumanTakeoverDecision::Rejected { credential_id, .. } => {
            if credential_id
                .as_ref()
                .is_some_and(|actual| actual != &request.credential.credential_id)
            {
                Err(ContractError::InvalidScope)
            } else {
                Ok(())
            }
        }
    }
}

/// Validate the fence-only emergency decision. A successful fence must be
/// monotonic, journaled before acknowledgement, and not predate its request.
pub fn validate_emergency_fence_decision(
    decision: &EmergencyFenceDecision,
    request: &EmergencyFenceRequest,
) -> Result<(), ContractError> {
    match decision {
        EmergencyFenceDecision::Fenced {
            previous_fence_epoch,
            fence_epoch,
            journaled,
            committed_at,
            ..
        } => {
            if *previous_fence_epoch >= *fence_epoch {
                return Err(ContractError::StaleFence);
            }
            if !*journaled || *committed_at < request.requested_at {
                return Err(ContractError::InvalidRequest);
            }
            Ok(())
        }
        EmergencyFenceDecision::Degraded { .. } | EmergencyFenceDecision::Rejected { .. } => Ok(()),
    }
}
