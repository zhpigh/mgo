//! Human Control Broker helpers. Credential verification/consumption is atomic
//! in `HumanTakeoverVerifier`; this module only builds validated post-fence
//! grants and correlated fence evidence.

use mgo_core::phase1::{
    error::{ContractError, ErrorCode},
    human::{
        ActorIdentity, HumanActionGrant, HumanActionScope, HumanCredentialError, HumanGrantState,
        HumanTakeoverCredential, HumanTakeoverDecision, TakeoverFenceTransition,
        VerifiedHumanIdentity, validate_takeover_decision, validate_takeover_transition,
    },
    identity::{FenceEpoch, GrantId, TimestampMs},
};

pub fn credential_error_code(error: HumanCredentialError) -> ErrorCode {
    error.into()
}

pub fn issue_grant(
    credential: &HumanTakeoverCredential,
    identity: &VerifiedHumanIdentity,
    actor: &ActorIdentity,
    grant_id: GrantId,
    previous_fence_epoch: FenceEpoch,
    fence_epoch: FenceEpoch,
    committed_at: TimestampMs,
) -> Result<HumanActionGrant, ContractError> {
    if identity.actor_id != credential.subject_actor_id
        || identity.credential_id != credential.credential_id
        || actor.actor_id != identity.actor_id
        || actor.actor_class != mgo_core::phase1::human::ActorClass::HumanBrokerVerified
        || previous_fence_epoch >= fence_epoch
        || committed_at < credential.issued_at
        || committed_at >= credential.expires_at
    {
        return Err(ContractError::InvalidScope);
    }
    let grant = HumanActionGrant {
        grant_id,
        credential_id: credential.credential_id.clone(),
        actor_id: identity.actor_id.clone(),
        device_id: credential.device_id.clone(),
        session_id: credential.session_id.clone(),
        claim_id: credential.claim_id.clone(),
        claim_epoch: credential.claim_epoch,
        fence_epoch,
        os_user_id: credential.os_user_id.clone(),
        os_session_id: credential.os_session_id.clone(),
        issued_at: committed_at,
        expires_at: credential.expires_at,
        scope: credential.scope.clone(),
        state: HumanGrantState::Active,
        revoked_at: None,
    };
    let transition = TakeoverFenceTransition {
        credential_id: credential.credential_id.clone(),
        actor: actor.clone(),
        previous_fence_epoch,
        fence_epoch,
        queued_ai_removed: 0,
        cancellation_requested: true,
        committed_at,
        grant: grant.clone(),
    };
    validate_takeover_transition(&transition)?;
    Ok(grant)
}

pub fn accepted_decision(
    transition: TakeoverFenceTransition,
    request: &mgo_core::phase1::human::HumanTakeoverRequest,
) -> Result<HumanTakeoverDecision, ContractError> {
    let decision = HumanTakeoverDecision::Accepted { transition };
    validate_takeover_decision(&decision, request)?;
    Ok(decision)
}

pub fn rejected_decision(
    error: ErrorCode,
    credential_id: Option<mgo_core::phase1::identity::CredentialId>,
) -> HumanTakeoverDecision {
    HumanTakeoverDecision::Rejected {
        error,
        credential_id,
    }
}

pub fn exact_scope(credential: &HumanTakeoverCredential) -> HumanActionScope {
    credential.scope.clone()
}
