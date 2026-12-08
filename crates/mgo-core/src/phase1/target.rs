//! Target-general live contracts. `DeviceId` is a connected-phone detail,
//! never a prerequisite for desktop-app or phone-app-surface targets.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::phase1::{
    action::{ActionPayload, CancelOutcome},
    bounds::{collection, text},
    capability::{EvidenceReference, Sha256},
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::{AuthorityScope, ControlDirection, TargetKind},
    error::ContractError,
    error::ErrorCode,
    human::ActorIdentity,
    idempotency::{CanonicalRequestHash, OriginalOperationScope},
    identity::{
        ActorId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, DaemonInstanceId, DeviceId,
        FenceEpoch, GrantId, IdempotencyKey, LeaseId, OperationId, PairingId, PeerId,
        RemotePrincipalId, SessionGeneration, SessionId, TimestampMs, UiGeneration,
    },
    result::{OperationOutcome, OperationState, ResultSemantics, WasDispatched},
    session::DeviceSessionState,
    version::{ProtocolVersion, SchemaVersion},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetSessionState {
    Open,
    Ready,
    Degraded,
    Fenced,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetCapabilitySnapshot {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub revision: u64,
    pub allowed_actions: BTreeSet<String>,
    pub evidence_hash: Sha256,
}

impl TargetCapabilitySnapshot {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        collection(self.allowed_actions.len(), 256)?;
        if self.revision == 0
            || self
                .allowed_actions
                .iter()
                .any(|action| text(action, 128).is_err())
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetAction {
    LaunchApp,
    Observe,
    Act,
    Cancel,
    Transfer,
    HumanTakeover,
    EmergencyFence,
}

impl TargetAction {
    /// Stable capability key used by target capability snapshots.
    pub const fn capability_name(self) -> &'static str {
        match self {
            Self::LaunchApp => "launch_app",
            Self::Observe => "observe",
            Self::Act => "act",
            Self::Cancel => "cancel",
            Self::Transfer => "transfer",
            Self::HumanTakeover => "human_takeover",
            Self::EmergencyFence => "emergency_fence",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetPolicySnapshot {
    pub authority_scope: AuthorityScope,
    pub revision: u64,
    pub allowed_actions: BTreeSet<TargetAction>,
    pub human_confirmation_required: bool,
}

impl TargetPolicySnapshot {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        collection(self.allowed_actions.len(), 16)?;
        if self.revision == 0 {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetLeaseKey {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub lease_id: LeaseId,
    pub actor_id: ActorId,
    pub fence_epoch: FenceEpoch,
}

impl TargetLeaseKey {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetLease {
    pub key: TargetLeaseKey,
    pub granted_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub allowed_actions: BTreeSet<TargetAction>,
}

impl TargetLease {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.key.validate()?;
        collection(self.allowed_actions.len(), 16)?;
        if self.granted_at >= self.expires_at {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }

    pub fn is_valid_at(&self, now: TimestampMs, fence: FenceEpoch) -> bool {
        self.validate().is_ok()
            && self.key.fence_epoch == fence
            && now >= self.granted_at
            && now < self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetClaimScope {
    pub authority_scope: AuthorityScope,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    /// Present only for a connected-phone target.
    pub device_id: Option<DeviceId>,
}

impl TargetClaimScope {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        if self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || self.device_id != self.authority_scope.device_id
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetSession {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    /// Runtime identity changes distinguish restarts from transport reconnects.
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    /// Backend replacement invalidates the old instance's capabilities.
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub state: TargetSessionState,
    pub claim: TargetClaimScope,
    pub actor_id: ActorId,
    pub capabilities: TargetCapabilitySnapshot,
    pub policy: TargetPolicySnapshot,
    pub local_lease: Option<TargetLease>,
    pub remote_lease: Option<RemoteLease>,
}

impl TargetSession {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        self.claim.validate()?;
        self.capabilities.validate()?;
        self.policy.validate()?;
        if self.session_generation.get() == 0
            || self.protocol_version != ProtocolVersion::CURRENT
            || self.schema_version != SchemaVersion::PROTOCOL_V1
            || self.claim.authority_scope != self.authority_scope
            || self.capabilities.authority_scope != self.authority_scope
            || self.capabilities.session_id != self.session_id
            || self.policy.authority_scope != self.authority_scope
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &self.local_lease {
            lease.validate()?;
            if lease.key.authority_scope != self.authority_scope
                || lease.key.session_id != self.session_id
                || lease.key.actor_id != self.actor_id
                || lease.key.fence_epoch != self.claim.fence_epoch
                || !lease
                    .allowed_actions
                    .is_subset(&self.policy.allowed_actions)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        let remote_lease = match (self.authority_scope.control_direction, &self.remote_lease) {
            (ControlDirection::ConnectedComputer, Some(lease)) => lease,
            (ControlDirection::ConnectedComputer, None) => return Err(ContractError::InvalidScope),
            (_, None) => return Ok(()),
            (_, Some(_)) => return Err(ContractError::InvalidScope),
        };
        remote_lease.validate()?;
        if remote_lease.authority_scope != self.authority_scope
            || remote_lease.target_session_id != self.session_id
            || remote_lease.target_session_generation != self.session_generation
            || remote_lease.claim_id != self.claim.claim_id
            || remote_lease.claim_epoch != self.claim.claim_epoch
            || remote_lease.fence_epoch != self.claim.fence_epoch
            || remote_lease.capabilities != self.capabilities
            || remote_lease.policy != self.policy
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    pub fn is_usable_at(&self, now: TimestampMs) -> bool {
        self.validate().is_ok()
            && matches!(
                self.state,
                TargetSessionState::Ready | TargetSessionState::Degraded
            )
            && self
                .local_lease
                .as_ref()
                .is_none_or(|lease| lease.is_valid_at(now, self.claim.fence_epoch))
            && self
                .remote_lease
                .as_ref()
                .is_none_or(|lease| lease.is_valid_at(now, self.claim.fence_epoch))
    }
}

/// Direction D is always subordinate to the phone's target session, claim and
/// fence. Reconnect/fencing invalidates it; it can never widen native policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLease {
    pub lease_id: LeaseId,
    pub pairing_id: PairingId,
    pub origin_peer_id: PeerId,
    pub remote_principal_id: RemotePrincipalId,
    pub authority_scope: AuthorityScope,
    pub target_session_id: SessionId,
    pub target_session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub allowed_actions: BTreeSet<TargetAction>,
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub capabilities: TargetCapabilitySnapshot,
    pub policy: TargetPolicySnapshot,
}

impl RemoteLease {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        self.capabilities.validate()?;
        self.policy.validate()?;
        collection(self.allowed_actions.len(), 16)?;
        if self.target_session_generation.get() == 0
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || self.authority_scope.control_direction != ControlDirection::ConnectedComputer
            || self.authority_scope.target_kind != TargetKind::DesktopApp
            || self.authority_scope.origin_peer_id.as_ref() != Some(&self.origin_peer_id)
            || self.authority_scope.pairing_id.as_ref() != Some(&self.pairing_id)
            || self.authority_scope.remote_principal_id.as_ref() != Some(&self.remote_principal_id)
            || self.authority_scope.remote_session_generation
                != Some(self.target_session_generation)
            || self.capabilities.authority_scope != self.authority_scope
            || self.capabilities.session_id != self.target_session_id
            || self.policy.authority_scope != self.authority_scope
            || !self.allowed_actions.is_subset(&self.policy.allowed_actions)
            || self.issued_at >= self.expires_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    pub fn is_valid_at(&self, now: TimestampMs, fence: FenceEpoch) -> bool {
        self.validate().is_ok()
            && self.fence_epoch == fence
            && now >= self.issued_at
            && now < self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetActionEnvelope {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub operation_id: OperationId,
    pub actor: ActorIdentity,
    pub action: ActionPayload,
    /// Captured at first admission and retained across reconnect/restart/transfer.
    pub original_scope: OriginalOperationScope,
    pub idempotency_key: IdempotencyKey,
    pub canonical_hash: CanonicalRequestHash,
    pub payload_hash: CanonicalRequestHash,
    pub remote_lease_id: Option<LeaseId>,
}

impl TargetActionEnvelope {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        self.actor.validate()?;
        self.original_scope.validate()?;
        if !self
            .action
            .launch_target_matches_scope(&self.authority_scope)
            || self.protocol_version != ProtocolVersion::CURRENT
            || self.schema_version != SchemaVersion::PROTOCOL_V1
            || self.original_scope.actor_id != self.actor.actor_id
            || self.original_scope.authority.target_lineage_id
                != self.authority_scope.target_lineage_id
            || self.remote_lease_id.is_some()
                != (self.authority_scope.control_direction == ControlDirection::ConnectedComputer)
        {
            return Err(ContractError::InvalidScope);
        }
        self.action.validate_bounds()
    }

    pub fn validate_against_session(
        &self,
        session: &TargetSession,
        now: TimestampMs,
    ) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        let required = if matches!(self.action, ActionPayload::LaunchApp { .. }) {
            TargetAction::LaunchApp
        } else {
            TargetAction::Act
        };
        if (required == TargetAction::LaunchApp && session.local_lease.is_none())
            || !session.is_usable_at(now)
            || self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.session_generation != session.session_generation
            || self.claim_id != session.claim.claim_id
            || self.claim_epoch != session.claim.claim_epoch
            || self.fence_epoch != session.claim.fence_epoch
            || self.daemon_boot_id != session.daemon_boot_id
            || self.daemon_instance_id != session.daemon_instance_id
            || self.backend_instance_id != session.backend_instance_id
            || self.protocol_version != session.protocol_version
            || self.schema_version != session.schema_version
            || self.actor.actor_id != session.actor_id
            || !session.policy.allowed_actions.contains(&required)
            || !session
                .capabilities
                .allowed_actions
                .contains(required.capability_name())
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease_id) = &self.remote_lease_id {
            let lease = session
                .remote_lease
                .as_ref()
                .ok_or(ContractError::InvalidScope)?;
            if lease.lease_id != *lease_id
                || !lease.is_valid_at(now, self.fence_epoch)
                || !lease.allowed_actions.contains(&required)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        if let Some(lease) = &session.local_lease
            && (!lease.is_valid_at(now, self.fence_epoch)
                || !lease.allowed_actions.contains(&required))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetOperationResult {
    pub schema_version: SchemaVersion,
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub actor_id: ActorId,
    pub operation_id: OperationId,
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub effect_confirmation: EffectConfirmation,
    pub delivery_disposition: DeliveryDisposition,
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
    pub evidence: Option<EvidenceReference>,
    pub accepted_at: TimestampMs,
    pub dispatched_at: Option<TimestampMs>,
    pub finished_at: Option<TimestampMs>,
    pub reconciled_at: Option<TimestampMs>,
}

impl TargetOperationResult {
    fn semantics(&self) -> ResultSemantics<'_> {
        ResultSemantics {
            schema_version: self.schema_version,
            state: self.state,
            outcome: self.outcome,
            was_dispatched: self.was_dispatched,
            effect_confirmation: self.effect_confirmation,
            delivery_disposition: self.delivery_disposition,
            lease_invalidated: self.lease_invalidated,
            error: self.error,
            evidence: self.evidence.as_ref(),
            accepted_at: self.accepted_at,
            dispatched_at: self.dispatched_at,
            finished_at: self.finished_at,
            reconciled_at: self.reconciled_at,
        }
    }

    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        self.semantics().validate()
    }

    pub fn validate_against_session(&self, session: &TargetSession) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        if self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.claim_id != session.claim.claim_id
            || self.claim_epoch != session.claim.claim_epoch
            || self.fence_epoch != session.claim.fence_epoch
            || self.actor_id != session.actor_id
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetUiNode {
    pub node_id: String,
    pub parent_id: Option<String>,
    pub visible: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetObservation {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    /// Runtime identity of the instance that produced this observation.
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub ui_generation: UiGeneration,
    pub revision: u64,
    pub nodes: Vec<TargetUiNode>,
}

impl TargetObservation {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        collection(
            self.nodes.len(),
            crate::phase1::bounds::MAX_OBSERVATION_NODES,
        )?;
        if self.revision == 0 {
            return Err(ContractError::InvalidRequest);
        }
        let mut ids = BTreeSet::new();
        for node in &self.nodes {
            text(&node.node_id, 256)?;
            if let Some(parent) = &node.parent_id {
                text(parent, 256)?;
            }
            if !ids.insert(node.node_id.clone()) || node.parent_id.as_ref() == Some(&node.node_id) {
                return Err(ContractError::InvalidRequest);
            }
        }
        if self.nodes.iter().any(|node| {
            node.parent_id
                .as_ref()
                .is_some_and(|parent| !ids.contains(parent))
        }) {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_against_session(
        &self,
        session: &TargetSession,
        now: TimestampMs,
    ) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        if !session.is_usable_at(now)
            || self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.daemon_boot_id != session.daemon_boot_id
            || self.daemon_instance_id != session.daemon_instance_id
            || self.backend_instance_id != session.backend_instance_id
            || self.protocol_version != session.protocol_version
            || self.schema_version != session.schema_version
            || !session
                .policy
                .allowed_actions
                .contains(&TargetAction::Observe)
            || !session
                .capabilities
                .allowed_actions
                .contains(TargetAction::Observe.capability_name())
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &session.remote_lease
            && (!lease.is_valid_at(now, session.claim.fence_epoch)
                || !lease.allowed_actions.contains(&TargetAction::Observe))
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &session.local_lease
            && (!lease.is_valid_at(now, session.claim.fence_epoch)
                || !lease.allowed_actions.contains(&TargetAction::Observe))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetHumanGrant {
    pub authority_scope: AuthorityScope,
    pub grant_id: GrantId,
    pub actor_id: ActorId,
    pub session_id: SessionId,
    /// Runtime identity of the instance authorized to issue this grant.
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub allowed_actions: BTreeSet<TargetAction>,
}

impl TargetHumanGrant {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        collection(self.allowed_actions.len(), 16)?;
        if self.allowed_actions.is_empty() || self.issued_at >= self.expires_at {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_against_session(
        &self,
        session: &TargetSession,
        now: TimestampMs,
    ) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        if !session.is_usable_at(now)
            || now < self.issued_at
            || now >= self.expires_at
            || self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.daemon_boot_id != session.daemon_boot_id
            || self.daemon_instance_id != session.daemon_instance_id
            || self.backend_instance_id != session.backend_instance_id
            || self.protocol_version != session.protocol_version
            || self.schema_version != session.schema_version
            || self.claim_id != session.claim.claim_id
            || self.claim_epoch != session.claim.claim_epoch
            || self.fence_epoch != session.claim.fence_epoch
            || !self
                .allowed_actions
                .is_subset(&session.policy.allowed_actions)
            || !self.allowed_actions.iter().all(|action| {
                session
                    .capabilities
                    .allowed_actions
                    .contains(action.capability_name())
            })
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &session.remote_lease
            && (!lease.is_valid_at(now, session.claim.fence_epoch)
                || !self.allowed_actions.is_subset(&lease.allowed_actions))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetFenceRequest {
    pub authority_scope: AuthorityScope,
    pub session_id: SessionId,
    /// Runtime identity of the instance receiving the fence transition.
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub fence_epoch: FenceEpoch,
    /// Emergency-only fencing requires the session policy and capability grant
    /// for `emergency_fence`. A normal fence uses the same session/runtime
    /// binding and strictly advancing epoch without claiming that authorization.
    pub emergency_only: bool,
    pub requested_at: TimestampMs,
}

impl TargetFenceRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        if self.fence_epoch.get() == 0 {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_against_session(&self, session: &TargetSession) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        if self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.daemon_boot_id != session.daemon_boot_id
            || self.daemon_instance_id != session.daemon_instance_id
            || self.backend_instance_id != session.backend_instance_id
            || self.protocol_version != session.protocol_version
            || self.schema_version != session.schema_version
            || self.fence_epoch <= session.claim.fence_epoch
            || (self.emergency_only
                && (!session
                    .policy
                    .allowed_actions
                    .contains(&TargetAction::EmergencyFence)
                    || !session
                        .capabilities
                        .allowed_actions
                        .contains(TargetAction::EmergencyFence.capability_name())))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetCancelRequest {
    pub authority_scope: AuthorityScope,
    pub operation_id: OperationId,
    pub session_id: SessionId,
    /// Runtime identity of the instance processing the cancellation.
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub requested_at: TimestampMs,
}

impl TargetCancelRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()
    }

    pub fn validate_against_session(
        &self,
        session: &TargetSession,
        now: TimestampMs,
    ) -> Result<(), ContractError> {
        self.validate()?;
        session.validate()?;
        if !session.is_usable_at(now)
            || self.authority_scope != session.authority_scope
            || self.session_id != session.session_id
            || self.daemon_boot_id != session.daemon_boot_id
            || self.daemon_instance_id != session.daemon_instance_id
            || self.backend_instance_id != session.backend_instance_id
            || self.protocol_version != session.protocol_version
            || self.schema_version != session.schema_version
            || self.claim_id != session.claim.claim_id
            || self.claim_epoch != session.claim.claim_epoch
            || self.fence_epoch != session.claim.fence_epoch
            || !session
                .policy
                .allowed_actions
                .contains(&TargetAction::Cancel)
            || !session
                .capabilities
                .allowed_actions
                .contains(TargetAction::Cancel.capability_name())
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &session.remote_lease
            && (!lease.is_valid_at(now, session.claim.fence_epoch)
                || !lease.allowed_actions.contains(&TargetAction::Cancel))
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &session.local_lease
            && (!lease.is_valid_at(now, session.claim.fence_epoch)
                || !lease.allowed_actions.contains(&TargetAction::Cancel))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetCancellation {
    pub request: TargetCancelRequest,
    pub outcome: CancelOutcome,
    pub grant_id: Option<GrantId>,
}

impl TargetCancellation {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.request.validate()?;
        if matches!(self.outcome, CancelOutcome::NotRequested) == self.grant_id.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetDiscoveryEvent {
    pub authority_scope: AuthorityScope,
    pub observed_at: TimestampMs,
    pub display_name: Option<String>,
    pub available: bool,
}

impl TargetDiscoveryEvent {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        if let Some(name) = &self.display_name {
            text(name, 256)?;
        }
        Ok(())
    }
}

pub fn validate_device_session_projection(session: &DeviceSessionState) -> bool {
    matches!(
        session,
        DeviceSessionState::Ready | DeviceSessionState::Degraded
    )
}
