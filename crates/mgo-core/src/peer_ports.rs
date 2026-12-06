//! Model-neutral peer bridge seam.
//!
//! WP1 owns this contract; WP4b owns the sole implementation of pairing,
//! transport, remote sessions, remote leases, and endpoint lifecycle. Runtime
//! integrations construct the port and supply authenticated authority, policy,
//! and audit hooks. This module defines no state machine or transport.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt};

use crate::phase1::{
    bounds::{collection, proof, text},
    capability::EvidenceReference,
    domain::{AuthorityScope, ControlDirection},
    error::{ContractError, ErrorCode},
    human::ActorIdentity,
    identity::{
        ActorId, AppId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId,
        DaemonInstanceId, FenceEpoch, IdempotencyKey, LeaseId, OperationId, PairingId, PeerId,
        RemotePrincipalId, RequestId, SessionGeneration, SessionId, TargetId, TargetLineageId,
        TimestampMs,
    },
    target::{
        RemoteLease, TargetAction, TargetCapabilitySnapshot, TargetClaimScope, TargetPolicySnapshot,
    },
    transfer::{
        ActivationAuthorization, ActivationReceipt, ActivationStatusReply,
        DestinationReadinessReceipt, TransferAbortProof, TransferAuthenticationContext,
        TransferManifest, TransferRecord,
    },
    version::{ProtocolVersion, SchemaVersion},
};

pub const MIN_REMOTE_LEASE_TTL_MS: u64 = 1;
pub const MAX_REMOTE_LEASE_TTL_MS: u64 = 86_400_000;

fn validate_lease_ttl(ttl_ms: u64) -> Result<(), ContractError> {
    if (MIN_REMOTE_LEASE_TTL_MS..=MAX_REMOTE_LEASE_TTL_MS).contains(&ttl_ms) {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerBridgeOperation {
    Pair,
    Authenticate,
    Negotiate,
    OpenSession,
    RenewSession,
    FenceSession,
    RevokePairing,
    CloseSession,
    MapRemotePrincipal,
    AuthorizeRemoteRequest,
    ReconcileRemoteState,
    IssueRemoteLease,
    RenewRemoteLease,
    FenceRemoteLease,
    RevokeRemoteLease,
    TransferManifest,
    AuthorizeActivation,
    CommitActivation,
    GetActivationStatus,
    MarkDestinationReady,
    AbortTransfer,
}

impl PeerBridgeOperation {
    pub const ALL: [Self; 21] = [
        Self::Pair,
        Self::Authenticate,
        Self::Negotiate,
        Self::OpenSession,
        Self::RenewSession,
        Self::FenceSession,
        Self::RevokePairing,
        Self::CloseSession,
        Self::MapRemotePrincipal,
        Self::AuthorizeRemoteRequest,
        Self::ReconcileRemoteState,
        Self::IssueRemoteLease,
        Self::RenewRemoteLease,
        Self::FenceRemoteLease,
        Self::RevokeRemoteLease,
        Self::TransferManifest,
        Self::AuthorizeActivation,
        Self::CommitActivation,
        Self::GetActivationStatus,
        Self::MarkDestinationReady,
        Self::AbortTransfer,
    ];
}

/// Secret peer proof bytes serialize only on authenticated peer operations;
/// debug output is always redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretProof(Vec<u8>);

impl SecretProof {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn expose_to_authenticated_peer(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretProof {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    pub pairing_id: PairingId,
    pub local_peer_id: PeerId,
    pub remote_peer_id: PeerId,
    pub requested_at: TimestampMs,
    /// Secret pairing proof is opaque and never included in audit/evidence.
    pub proof: SecretProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticateRequest {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub presented_at: TimestampMs,
    pub proof: SecretProof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthenticateReply {
    pub peer_id: PeerId,
    pub authenticated_at: TimestampMs,
    pub expires_at: TimestampMs,
}

impl AuthenticateReply {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.expires_at <= self.authenticated_at {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NegotiateRequest {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub supported_versions: Vec<ProtocolVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NegotiateReply {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub negotiated_version: ProtocolVersion,
}

impl NegotiateReply {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.negotiated_version.major != 1 {
            return Err(ContractError::IncompatibleVersion);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenSessionRequest {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub remote_principal_id: RemotePrincipalId,
    pub target_id: TargetId,
    pub authority_scope: AuthorityScope,
    pub requested_generation: SessionGeneration,
    pub requested_claim_epoch: ClaimEpoch,
    pub requested_fence_epoch: FenceEpoch,
}

impl OpenSessionRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        if self.requested_generation.get() == 0
            || self.requested_claim_epoch.get() == 0
            || self.requested_fence_epoch.get() == 0
            || self.authority_scope.target_id != self.target_id
            || self.authority_scope.origin_peer_id.as_ref() != Some(&self.peer_id)
            || self.authority_scope.pairing_id.as_ref() != Some(&self.pairing_id)
            || self.authority_scope.remote_principal_id.as_ref() != Some(&self.remote_principal_id)
            || self.authority_scope.remote_session_generation != Some(self.requested_generation)
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerSessionHandle {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub session_id: SessionId,
    pub remote_principal_id: RemotePrincipalId,
    pub target_id: TargetId,
    pub authority_scope: AuthorityScope,
    pub session_generation: SessionGeneration,
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub protocol_version: ProtocolVersion,
    pub schema_version: SchemaVersion,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub expires_at: TimestampMs,
    pub capabilities: TargetCapabilitySnapshot,
    pub policy: TargetPolicySnapshot,
    pub remote_lease: Option<RemoteLease>,
}

impl PeerSessionHandle {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        self.capabilities.validate()?;
        self.policy.validate()?;
        if self.session_generation.get() == 0
            || self.protocol_version != ProtocolVersion::CURRENT
            || self.schema_version != SchemaVersion::PROTOCOL_V1
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || self.authority_scope.target_id != self.target_id
            || self.authority_scope.origin_peer_id.as_ref() != Some(&self.peer_id)
            || self.authority_scope.pairing_id.as_ref() != Some(&self.pairing_id)
            || self.authority_scope.remote_principal_id.as_ref() != Some(&self.remote_principal_id)
            || self.authority_scope.remote_session_generation != Some(self.session_generation)
            || self.capabilities.authority_scope != self.authority_scope
            || self.capabilities.session_id != self.session_id
            || self.policy.authority_scope != self.authority_scope
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(lease) = &self.remote_lease {
            lease.validate()?;
            if lease.authority_scope != self.authority_scope
                || lease.pairing_id != self.pairing_id
                || lease.origin_peer_id != self.peer_id
                || lease.remote_principal_id != self.remote_principal_id
                || lease.target_session_id != self.session_id
                || lease.target_session_generation != self.session_generation
                || lease.claim_id != self.claim_id
                || lease.claim_epoch != self.claim_epoch
                || lease.fence_epoch != self.fence_epoch
                || lease.capabilities != self.capabilities
                || lease.policy != self.policy
            {
                return Err(ContractError::InvalidScope);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRequest {
    pub session: PeerSessionHandle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceRequest {
    pub session: PeerSessionHandle,
    pub reason: String,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokePairingRequest {
    pub pairing_id: PairingId,
    pub observed_at: TimestampMs,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePrincipalRequest {
    pub session: PeerSessionHandle,
    /// Caller assertion retained for audit only; it is never authoritative.
    pub asserted_actor_id: ActorId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePrincipalMapping {
    pub remote_principal_id: RemotePrincipalId,
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub target_id: TargetId,
    pub actor: ActorIdentity,
    pub mapped_at: TimestampMs,
    pub evidence: Option<EvidenceReference>,
}

impl RemotePrincipalMapping {
    pub fn validate_identity(&self) -> Result<(), ContractError> {
        self.actor.validate()?;
        if self.session_generation.get() == 0 {
            return Err(ContractError::InvalidScope);
        }
        if let Some(evidence) = &self.evidence {
            evidence.validate()?;
        }
        Ok(())
    }

    pub fn validate(&self, request: &RemotePrincipalRequest) -> Result<(), ContractError> {
        request.session.validate()?;
        self.validate_identity()?;
        if self.pairing_id != request.session.pairing_id
            || self.peer_id != request.session.peer_id
            || self.remote_principal_id != request.session.remote_principal_id
            || self.session_id != request.session.session_id
            || self.session_generation != request.session.session_generation
            || self.target_id != request.session.target_id
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizeRemoteRequest {
    pub session: PeerSessionHandle,
    pub target_id: TargetId,
    pub authority_scope: AuthorityScope,
    pub remote_lease_id: Option<LeaseId>,
    pub actor_id: ActorId,
    pub operation_id: OperationId,
    pub idempotency_key: Option<IdempotencyKey>,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub requested_at: TimestampMs,
}

impl AuthorizeRemoteRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.session.validate()?;
        self.authority_scope.validate()?;
        if self.authority_scope != self.session.authority_scope
            || self.target_id != self.session.target_id
            || self.claim_id != self.session.claim_id
            || self.claim_epoch != self.session.claim_epoch
            || self.fence_epoch != self.session.fence_epoch
            || self.requested_at >= self.session.expires_at
        {
            return Err(ContractError::InvalidScope);
        }
        if self.remote_lease_id.is_some()
            != (self.authority_scope.control_direction == ControlDirection::ConnectedComputer)
        {
            return Err(ContractError::InvalidScope);
        }
        match (&self.remote_lease_id, &self.session.remote_lease) {
            (Some(lease_id), Some(lease)) => {
                if lease.lease_id != *lease_id
                    || !lease.is_valid_at(self.requested_at, self.fence_epoch)
                {
                    return Err(ContractError::InvalidScope);
                }
                if !lease.allowed_actions.contains(&TargetAction::Act) {
                    return Err(ContractError::InvalidScope);
                }
            }
            (None, None) => {}
            _ => return Err(ContractError::InvalidScope),
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorizeRemoteReply {
    pub operation_id: OperationId,
    pub authorized_at: TimestampMs,
    pub claim_scope: TargetClaimScope,
}

impl AuthorizeRemoteReply {
    pub fn validate(&self, request: &AuthorizeRemoteRequest) -> Result<(), ContractError> {
        self.claim_scope.validate()?;
        if self.operation_id != request.operation_id
            || self.authorized_at < request.requested_at
            || self.claim_scope.authority_scope != request.authority_scope
            || self.claim_scope.claim_id != request.claim_id
            || self.claim_scope.claim_epoch != request.claim_epoch
            || self.claim_scope.fence_epoch != request.fence_epoch
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconcileRemoteRequest {
    pub session: PeerSessionHandle,
    pub operation_id: OperationId,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssueRemoteLeaseRequest {
    pub session: PeerSessionHandle,
    pub lease_id: LeaseId,
    pub allowed_actions: BTreeSet<TargetAction>,
    pub requested_ttl_ms: u64,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewRemoteLeaseRequest {
    pub lease: RemoteLease,
    pub requested_ttl_ms: u64,
    /// Observation time in the target-session clock domain used by the lease.
    /// It must not predate `lease.issued_at` or reach its current expiry.
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceRemoteLeaseRequest {
    pub lease: RemoteLease,
    pub next_fence_epoch: FenceEpoch,
    pub observed_at: TimestampMs,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeRemoteLeaseRequest {
    pub lease: RemoteLease,
    pub observed_at: TimestampMs,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferRequest {
    pub session: PeerSessionHandle,
    pub manifest: TransferManifest,
    pub authentication: TransferAuthenticationContext,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationRequest {
    pub session: PeerSessionHandle,
    pub transfer: TransferRecord,
    pub authorization: ActivationAuthorization,
    /// Validation/observation time in the authorization's source-ledger
    /// transition clock domain, not an independent peer wall-clock reading.
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitActivationRequest {
    pub session: PeerSessionHandle,
    pub transfer: TransferRecord,
    pub receipt: ActivationReceipt,
    /// Validation/observation time in the authorization's source-ledger
    /// transition clock domain, not an independent peer wall-clock reading.
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationStatusRequest {
    pub transfer_id: crate::phase1::identity::TransferId,
    pub target_id: TargetId,
    pub target_lineage_id: TargetLineageId,
    pub session: PeerSessionHandle,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationReadyRequest {
    pub session: PeerSessionHandle,
    pub transfer: TransferRecord,
    pub readiness: DestinationReadinessReceipt,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbortTransferRequest {
    pub session: PeerSessionHandle,
    pub transfer: TransferRecord,
    pub proof: TransferAbortProof,
    pub observed_at: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerBridgeError {
    InvalidRequest,
    Unauthenticated,
    PairingRevoked,
    PairingExpired,
    PermissionDenied,
    StaleSession,
    StaleFence,
    VersionMismatch,
    PolicyDenied,
    AuthorityUnavailable,
    OutcomeUnknown,
    Internal,
}

impl PeerBridgeError {
    pub const ALL: [Self; 12] = [
        Self::InvalidRequest,
        Self::Unauthenticated,
        Self::PairingRevoked,
        Self::PairingExpired,
        Self::PermissionDenied,
        Self::StaleSession,
        Self::StaleFence,
        Self::VersionMismatch,
        Self::PolicyDenied,
        Self::AuthorityUnavailable,
        Self::OutcomeUnknown,
        Self::Internal,
    ];
}

impl From<PeerBridgeError> for ErrorCode {
    fn from(error: PeerBridgeError) -> Self {
        match error {
            PeerBridgeError::InvalidRequest => Self::InvalidRequest,
            PeerBridgeError::Unauthenticated
            | PeerBridgeError::PermissionDenied
            | PeerBridgeError::PairingRevoked
            | PeerBridgeError::PairingExpired
            | PeerBridgeError::PolicyDenied => Self::PermissionDenied,
            PeerBridgeError::StaleSession => Self::StaleSession,
            PeerBridgeError::StaleFence => Self::StaleFence,
            PeerBridgeError::VersionMismatch => Self::ProtocolVersionMismatch,
            PeerBridgeError::AuthorityUnavailable => Self::LedgerUnavailable,
            PeerBridgeError::OutcomeUnknown => Self::OutcomeUnknown,
            PeerBridgeError::Internal => Self::InternalError,
        }
    }
}

/// Runtime-supplied native authority hook. Implementations must enforce the
/// current host/phone claim, pairing, principal mapping, and action policy before
/// returning an authorization. No hook may grant authority from peer input alone.
pub trait PeerAuthorityHook: Send + Sync {
    /// Attest a remote principal from runtime authentication evidence. The
    /// implementation must not trust the `actor_id` supplied by the peer.
    fn map_remote_principal(
        &self,
        request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError>;

    fn authorize_remote_request(
        &self,
        request: &AuthorizeRemoteRequest,
        actor: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError>;

    fn reconcile_remote_state(
        &self,
        request: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError>;
}

/// Four-way attribution is explicit: the human actor/confirmation, authenticated
/// remote principal, phone app, and paired computer are never inferred from one
/// another. Secrets and raw action content are never accepted by the audit hook.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerAuditContext {
    pub target_id: Option<TargetId>,
    pub target_lineage_id: Option<TargetLineageId>,
    pub authority_scope: Option<AuthorityScope>,
    pub pairing_id: Option<PairingId>,
    pub origin_peer_id: Option<PeerId>,
    pub remote_principal_id: Option<RemotePrincipalId>,
    pub phone_app_id: Option<AppId>,
    pub paired_computer_peer_id: Option<PeerId>,
    pub human_confirmation: Option<crate::phase1::audit::HumanConfirmationAttribution>,
    pub request_id: Option<RequestId>,
    pub correlation_id: Option<CorrelationId>,
}

impl PeerAuditContext {
    pub fn validate(&self) -> Result<(), ContractError> {
        if let Some(scope) = &self.authority_scope {
            scope.validate()?;
            if self
                .target_id
                .as_ref()
                .is_some_and(|target| target != &scope.target_id)
                || self
                    .target_lineage_id
                    .as_ref()
                    .is_some_and(|lineage| lineage != &scope.target_lineage_id)
                || self
                    .pairing_id
                    .as_ref()
                    .is_some_and(|pairing| scope.pairing_id.as_ref() != Some(pairing))
                || self
                    .origin_peer_id
                    .as_ref()
                    .is_some_and(|peer| scope.origin_peer_id.as_ref() != Some(peer))
                || self
                    .remote_principal_id
                    .as_ref()
                    .is_some_and(|principal| scope.remote_principal_id.as_ref() != Some(principal))
            {
                return Err(ContractError::InvalidScope);
            }
        }
        Ok(())
    }

    /// Operation-specific audit admission. Pairing/authentication are targetless;
    /// target sessions and remote leases require authenticated scope attribution.
    /// Direction-D attribution preserves four distinct identities rather than
    /// inferring one from another.
    pub fn validate_for_operation(
        &self,
        operation: PeerBridgeOperation,
    ) -> Result<(), ContractError> {
        self.validate()?;
        if matches!(
            operation,
            PeerBridgeOperation::Pair
                | PeerBridgeOperation::Authenticate
                | PeerBridgeOperation::Negotiate
        ) {
            return Ok(());
        }
        if operation == PeerBridgeOperation::RevokePairing {
            if operation_requires_human_confirmation(operation) && self.human_confirmation.is_none()
            {
                return Err(ContractError::InvalidScope);
            }
            return Ok(());
        }
        if self.target_id.is_none()
            || self.target_lineage_id.is_none()
            || self.authority_scope.is_none()
            || self.pairing_id.is_none()
            || self.origin_peer_id.is_none()
            || self.remote_principal_id.is_none()
            || self.request_id.is_none()
            || self.correlation_id.is_none()
        {
            return Err(ContractError::InvalidScope);
        }
        if matches!(
            operation,
            PeerBridgeOperation::IssueRemoteLease
                | PeerBridgeOperation::RenewRemoteLease
                | PeerBridgeOperation::FenceRemoteLease
                | PeerBridgeOperation::RevokeRemoteLease
                | PeerBridgeOperation::AuthorizeRemoteRequest
                | PeerBridgeOperation::TransferManifest
                | PeerBridgeOperation::AuthorizeActivation
                | PeerBridgeOperation::CommitActivation
                | PeerBridgeOperation::MarkDestinationReady
                | PeerBridgeOperation::AbortTransfer
        ) && (self.phone_app_id.is_none() || self.paired_computer_peer_id.is_none())
        {
            return Err(ContractError::InvalidScope);
        }
        if operation_requires_human_confirmation(operation) && self.human_confirmation.is_none() {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

pub const fn operation_requires_human_confirmation(operation: PeerBridgeOperation) -> bool {
    matches!(
        operation,
        PeerBridgeOperation::RevokePairing
            | PeerBridgeOperation::FenceSession
            | PeerBridgeOperation::CloseSession
            | PeerBridgeOperation::MapRemotePrincipal
            | PeerBridgeOperation::FenceRemoteLease
            | PeerBridgeOperation::RevokeRemoteLease
            | PeerBridgeOperation::TransferManifest
            | PeerBridgeOperation::AuthorizeActivation
            | PeerBridgeOperation::CommitActivation
            | PeerBridgeOperation::MarkDestinationReady
            | PeerBridgeOperation::AbortTransfer
    )
}

/// Runtime-supplied redacted audit sink. Secrets and raw action content are
/// never accepted by this hook.
pub trait PeerAuditHook: Send + Sync {
    fn record(&self, operation: PeerBridgeOperation, context: &PeerAuditContext, at: TimestampMs);
}

/// Runtime-supplied native policy hook, applied before any remote mutation.
pub trait PeerPolicyHook: Send + Sync {
    fn authorize(
        &self,
        actor: &ActorIdentity,
        operation: PeerBridgeOperation,
    ) -> Result<(), PeerBridgeError>;
}

/// WP3/WP4 construct this port; WP4b implements it. All operations fail closed
/// when their pairing, authentication, negotiated version, session, or fence is
/// not current. Reconnect creates a new session generation and never restores
/// or replays a prior remote lease/queue.
pub trait PeerBridgePort: Send + Sync {
    fn pair(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: PairRequest,
    ) -> Result<PairingId, PeerBridgeError>;

    fn authenticate(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError>;

    fn negotiate(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: NegotiateRequest,
    ) -> Result<NegotiateReply, PeerBridgeError>;

    fn open_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: OpenSessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError>;

    fn renew_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: SessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError>;

    fn fence_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRequest,
    ) -> Result<(), PeerBridgeError>;

    fn revoke_pairing(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokePairingRequest,
    ) -> Result<(), PeerBridgeError>;

    fn close_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: SessionRequest,
    ) -> Result<(), PeerBridgeError>;

    fn map_remote_principal(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError>;

    fn authorize_remote_request(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError>;

    fn reconcile_remote_state(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError>;

    fn issue_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError>;

    fn renew_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RenewRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError>;

    fn fence_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError>;

    fn revoke_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError>;

    fn transfer_manifest(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: TransferRequest,
    ) -> Result<crate::phase1::transfer::StagedTransfer, PeerBridgeError>;

    fn authorize_activation(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError>;

    fn commit_activation(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: CommitActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError>;

    fn get_activation_status(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationStatusRequest,
    ) -> Result<ActivationStatusReply, PeerBridgeError>;

    fn mark_destination_ready(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: DestinationReadyRequest,
    ) -> Result<TransferRecord, PeerBridgeError>;

    fn abort_transfer(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AbortTransferRequest,
    ) -> Result<TransferRecord, PeerBridgeError>;
}

/// Typed request wrapper used by adapters that route all operations through one
/// entry point without weakening operation-specific validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerBridgeRequest {
    Pair(PairRequest),
    Authenticate(AuthenticateRequest),
    Negotiate(NegotiateRequest),
    OpenSession(OpenSessionRequest),
    RenewSession(SessionRequest),
    FenceSession(FenceRequest),
    RevokePairing(RevokePairingRequest),
    CloseSession(SessionRequest),
    MapRemotePrincipal(RemotePrincipalRequest),
    AuthorizeRemoteRequest(AuthorizeRemoteRequest),
    ReconcileRemoteState(ReconcileRemoteRequest),
    IssueRemoteLease(IssueRemoteLeaseRequest),
    RenewRemoteLease(RenewRemoteLeaseRequest),
    FenceRemoteLease(FenceRemoteLeaseRequest),
    RevokeRemoteLease(RevokeRemoteLeaseRequest),
    TransferManifest(TransferRequest),
    AuthorizeActivation(ActivationRequest),
    CommitActivation(CommitActivationRequest),
    GetActivationStatus(ActivationStatusRequest),
    MarkDestinationReady(DestinationReadyRequest),
    AbortTransfer(AbortTransferRequest),
}

impl PeerBridgeRequest {
    /// Target authority authenticated by the owning runtime. Targetless pairing
    /// operations deliberately return `None`; adapters cannot substitute a scope.
    pub fn target_scope(&self) -> Option<(&TargetId, &AuthorityScope)> {
        match self {
            Self::OpenSession(request) => Some((&request.target_id, &request.authority_scope)),
            Self::RenewSession(request) | Self::CloseSession(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::FenceSession(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::MapRemotePrincipal(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::IssueRemoteLease(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::AuthorizeRemoteRequest(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::ReconcileRemoteState(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::TransferManifest(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::AuthorizeActivation(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::CommitActivation(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::GetActivationStatus(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::MarkDestinationReady(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::AbortTransfer(request) => {
                Some((&request.session.target_id, &request.session.authority_scope))
            }
            Self::RenewRemoteLease(request) => Some((
                &request.lease.authority_scope.target_id,
                &request.lease.authority_scope,
            )),
            Self::FenceRemoteLease(request) => Some((
                &request.lease.authority_scope.target_id,
                &request.lease.authority_scope,
            )),
            Self::RevokeRemoteLease(request) => Some((
                &request.lease.authority_scope.target_id,
                &request.lease.authority_scope,
            )),
            Self::Pair(_) | Self::Authenticate(_) | Self::Negotiate(_) | Self::RevokePairing(_) => {
                None
            }
        }
    }

    pub const fn operation(&self) -> PeerBridgeOperation {
        match self {
            Self::Pair(_) => PeerBridgeOperation::Pair,
            Self::Authenticate(_) => PeerBridgeOperation::Authenticate,
            Self::Negotiate(_) => PeerBridgeOperation::Negotiate,
            Self::OpenSession(_) => PeerBridgeOperation::OpenSession,
            Self::RenewSession(_) => PeerBridgeOperation::RenewSession,
            Self::FenceSession(_) => PeerBridgeOperation::FenceSession,
            Self::RevokePairing(_) => PeerBridgeOperation::RevokePairing,
            Self::CloseSession(_) => PeerBridgeOperation::CloseSession,
            Self::MapRemotePrincipal(_) => PeerBridgeOperation::MapRemotePrincipal,
            Self::AuthorizeRemoteRequest(_) => PeerBridgeOperation::AuthorizeRemoteRequest,
            Self::ReconcileRemoteState(_) => PeerBridgeOperation::ReconcileRemoteState,
            Self::IssueRemoteLease(_) => PeerBridgeOperation::IssueRemoteLease,
            Self::RenewRemoteLease(_) => PeerBridgeOperation::RenewRemoteLease,
            Self::FenceRemoteLease(_) => PeerBridgeOperation::FenceRemoteLease,
            Self::RevokeRemoteLease(_) => PeerBridgeOperation::RevokeRemoteLease,
            Self::TransferManifest(_) => PeerBridgeOperation::TransferManifest,
            Self::AuthorizeActivation(_) => PeerBridgeOperation::AuthorizeActivation,
            Self::CommitActivation(_) => PeerBridgeOperation::CommitActivation,
            Self::GetActivationStatus(_) => PeerBridgeOperation::GetActivationStatus,
            Self::MarkDestinationReady(_) => PeerBridgeOperation::MarkDestinationReady,
            Self::AbortTransfer(_) => PeerBridgeOperation::AbortTransfer,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerBridgeReply {
    Paired {
        pairing_id: PairingId,
    },
    Authenticated {
        reply: AuthenticateReply,
    },
    Negotiated {
        reply: NegotiateReply,
    },
    SessionOpened {
        session: PeerSessionHandle,
    },
    SessionRenewed {
        session: PeerSessionHandle,
    },
    SessionFenced,
    PairingRevoked,
    SessionClosed,
    PrincipalMapped {
        mapping: RemotePrincipalMapping,
    },
    RequestAuthorized {
        reply: AuthorizeRemoteReply,
    },
    StateReconciled {
        observed_at: Option<TimestampMs>,
    },
    RemoteLeaseIssued {
        lease: RemoteLease,
    },
    RemoteLeaseRenewed {
        lease: RemoteLease,
    },
    RemoteLeaseFenced {
        lease_id: LeaseId,
        fence_epoch: FenceEpoch,
    },
    RemoteLeaseRevoked {
        lease_id: LeaseId,
    },
    TransferStaged {
        staged: crate::phase1::transfer::StagedTransfer,
    },
    ActivationAuthorized {
        record: TransferRecord,
    },
    ActivationCommitted {
        record: TransferRecord,
    },
    ActivationStatus {
        status: ActivationStatusReply,
    },
    DestinationReady {
        record: TransferRecord,
    },
    TransferAborted {
        record: TransferRecord,
    },
}

impl PeerBridgeReply {
    /// Validate the reply's own invariants. Request-dependent checks (operation,
    /// exact request/response correlation and receipt freshness) remain mandatory
    /// at the live peer boundary; malformed replies fail closed before dispatch.
    pub fn validate_structural(&self) -> Result<(), ContractError> {
        match self {
            Self::Authenticated { reply } => reply.validate(),
            Self::Negotiated { reply } => reply.validate(),
            Self::SessionOpened { session } | Self::SessionRenewed { session } => {
                session.validate()
            }
            Self::PrincipalMapped { mapping } => mapping.validate_identity(),
            Self::RequestAuthorized { reply } => reply.claim_scope.validate(),
            Self::RemoteLeaseIssued { lease } | Self::RemoteLeaseRenewed { lease } => {
                lease.validate()
            }
            Self::TransferStaged { staged } => staged.validate(),
            Self::ActivationAuthorized { record }
            | Self::ActivationCommitted { record }
            | Self::DestinationReady { record }
            | Self::TransferAborted { record } => record.validate(),
            Self::ActivationStatus { status } => status.validate(),
            Self::Paired { .. }
            | Self::SessionFenced
            | Self::PairingRevoked
            | Self::SessionClosed
            | Self::StateReconciled { .. }
            | Self::RemoteLeaseFenced { .. }
            | Self::RemoteLeaseRevoked { .. } => Ok(()),
        }
    }
}

pub fn validate_peer_session(
    session: &PeerSessionHandle,
    pairing_id: &PairingId,
    peer_id: &PeerId,
) -> Result<(), ContractError> {
    session.validate()?;
    if session.pairing_id == *pairing_id && session.peer_id == *peer_id {
        Ok(())
    } else {
        Err(ContractError::InvalidScope)
    }
}

pub fn validate_peer_session_at(
    session: &PeerSessionHandle,
    pairing_id: &PairingId,
    peer_id: &PeerId,
    now: TimestampMs,
) -> Result<(), ContractError> {
    validate_peer_session(session, pairing_id, peer_id)?;
    if now >= session.expires_at {
        return Err(ContractError::InvalidRequest);
    }
    if let Some(lease) = &session.remote_lease {
        lease.validate()?;
        if !lease.is_valid_at(now, session.fence_epoch) {
            return Err(ContractError::InvalidScope);
        }
    }
    Ok(())
}

fn validate_transfer_session(
    session: &PeerSessionHandle,
    transfer: &TransferRecord,
    endpoint: TransferEndpoint,
) -> Result<(), ContractError> {
    session.validate()?;
    let authority_scope = match endpoint {
        TransferEndpoint::Source => &transfer.source.authority_scope,
        TransferEndpoint::Destination => &transfer.destination.authority_scope,
    };
    if session.authority_scope != *authority_scope
        || session.target_id != authority_scope.target_id
        || session.authority_scope.target_lineage_id != transfer.target_lineage_id
    {
        return Err(ContractError::InvalidScope);
    }
    let bound = match endpoint {
        TransferEndpoint::Source => &transfer.source,
        TransferEndpoint::Destination => &transfer.destination,
    };
    if bound.peer_id != session.peer_id {
        return Err(ContractError::InvalidScope);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferEndpoint {
    Source,
    Destination,
}

fn validate_destination_binding(
    session: &PeerSessionHandle,
    transfer: &TransferRecord,
    evidence: &crate::phase1::transfer::DestinationGenerationEvidence,
) -> Result<(), ContractError> {
    validate_transfer_session(session, transfer, TransferEndpoint::Destination)?;
    evidence.validate()?;
    if session.session_id != evidence.session_id
        || session.session_generation != evidence.session_generation
        || session.claim_id != evidence.claim_id
        || session.claim_epoch != evidence.claim_epoch
        || session.fence_epoch != evidence.fence_epoch
        || session.daemon_boot_id != evidence.daemon_boot_id
        || session.daemon_instance_id != evidence.daemon_instance_id
        || session.backend_instance_id != evidence.backend_instance_id
        || evidence.destination_epoch != transfer.destination.epoch
    {
        return Err(ContractError::InvalidScope);
    }
    Ok(())
}

pub fn validate_peer_request(request: &PeerBridgeRequest) -> Result<(), ContractError> {
    let bytes = serde_json::to_vec(request).map_err(|_| ContractError::InvalidRequest)?;
    crate::phase1::bounds::request_bytes(&bytes)?;
    validate_peer_request_inner(request)
}

fn validate_peer_request_inner(request: &PeerBridgeRequest) -> Result<(), ContractError> {
    match request {
        PeerBridgeRequest::Pair(request) => {
            proof(request.proof.expose_to_authenticated_peer())?;
            collection(1, 1)
        }
        PeerBridgeRequest::Authenticate(request) => {
            proof(request.proof.expose_to_authenticated_peer())
        }
        PeerBridgeRequest::Negotiate(request) => collection(request.supported_versions.len(), 16),
        PeerBridgeRequest::OpenSession(request) => request.validate(),
        PeerBridgeRequest::RenewSession(request) | PeerBridgeRequest::CloseSession(request) => {
            request.session.validate()
        }
        PeerBridgeRequest::FenceSession(request) => {
            request.session.validate()?;
            text(&request.reason, 1_024)
        }
        PeerBridgeRequest::RevokePairing(request) => text(&request.reason, 1_024),
        PeerBridgeRequest::MapRemotePrincipal(request) => request.session.validate(),
        PeerBridgeRequest::AuthorizeRemoteRequest(request) => request.validate(),
        PeerBridgeRequest::ReconcileRemoteState(request) => request.session.validate(),
        PeerBridgeRequest::IssueRemoteLease(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            validate_lease_ttl(request.requested_ttl_ms)?;
            collection(request.allowed_actions.len(), 16)?;
            if request.session.authority_scope.control_direction
                != ControlDirection::ConnectedComputer
                || request.session.remote_lease.is_some()
                || request.allowed_actions.is_empty()
                || !request
                    .allowed_actions
                    .is_subset(&request.session.policy.allowed_actions)
            {
                return Err(ContractError::InvalidScope);
            }
            Ok(())
        }
        PeerBridgeRequest::RenewRemoteLease(request) => {
            request.lease.validate()?;
            validate_lease_ttl(request.requested_ttl_ms)?;
            if request.observed_at < request.lease.issued_at
                || request.observed_at >= request.lease.expires_at
                || request
                    .observed_at
                    .0
                    .checked_add(request.requested_ttl_ms)
                    .is_none_or(|expires| TimestampMs(expires) <= request.lease.expires_at)
            {
                return Err(ContractError::InvalidRequest);
            }
            Ok(())
        }
        PeerBridgeRequest::FenceRemoteLease(request) => {
            request.lease.validate()?;
            text(&request.reason, 1_024)?;
            if request.next_fence_epoch <= request.lease.fence_epoch {
                return Err(ContractError::InvalidScope);
            }
            Ok(())
        }
        PeerBridgeRequest::RevokeRemoteLease(request) => {
            request.lease.validate()?;
            text(&request.reason, 1_024)
        }
        PeerBridgeRequest::TransferManifest(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.authentication.authenticated_at,
            )?;
            request.manifest.validate()?;
            if request.manifest.pairing_id != request.authentication.pairing_id
                || request.manifest.transfer_grant != request.authentication.expected_grant
                || request.authentication.authenticated_at
                    < request.manifest.transfer_grant.issued_at
                || request.authentication.authenticated_at
                    >= request.manifest.transfer_grant.expires_at
                || (request.session.authority_scope != request.manifest.source.authority_scope
                    && request.session.authority_scope
                        != request.manifest.destination.authority_scope)
                || request.session.authority_scope.target_lineage_id
                    != request.manifest.target_lineage_id
                || request.session.pairing_id != request.authentication.pairing_id
            {
                return Err(ContractError::InvalidScope);
            }
            Ok(())
        }
        PeerBridgeRequest::AuthorizeActivation(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            validate_transfer_session(
                &request.session,
                &request.transfer,
                TransferEndpoint::Destination,
            )?;
            request.transfer.validate()?;
            validate_destination_binding(
                &request.session,
                &request.transfer,
                &request.authorization.generation_evidence,
            )?;
            if request.transfer.activation_authorization.as_ref() == Some(&request.authorization) {
                Ok(())
            } else {
                request
                    .authorization
                    .validate_for_authorization(&request.transfer, request.observed_at)
            }
        }
        PeerBridgeRequest::CommitActivation(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            validate_transfer_session(
                &request.session,
                &request.transfer,
                TransferEndpoint::Destination,
            )?;
            request.transfer.validate()?;
            request.receipt.validate()?;
            validate_destination_binding(
                &request.session,
                &request.transfer,
                &request.receipt.generation_evidence,
            )?;
            let authorization = request
                .transfer
                .activation_authorization
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            if request.receipt.transfer_id != request.transfer.transfer_id
                || request.receipt.manifest_hash
                    != request
                        .transfer
                        .manifest_hash
                        .ok_or(ContractError::InvalidRequest)?
                || request.receipt.authorization_nonce != authorization.nonce
                || request.receipt.activated_at < authorization.issued_at
                || request.receipt.activated_at > request.observed_at
                || authorization.expires_at <= request.receipt.activated_at
            {
                return Err(ContractError::InvalidScope);
            }
            if request.transfer.activation_receipt.as_ref() == Some(&request.receipt) {
                Ok(())
            } else {
                crate::phase1::transfer::commit_activation(
                    &request.transfer,
                    request.receipt.clone(),
                    request.observed_at,
                )
                .map(|_| ())
            }
        }
        PeerBridgeRequest::GetActivationStatus(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            if request.session.target_id != request.target_id
                || request.session.authority_scope.target_lineage_id != request.target_lineage_id
            {
                return Err(ContractError::InvalidScope);
            }
            Ok(())
        }
        PeerBridgeRequest::MarkDestinationReady(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            validate_transfer_session(
                &request.session,
                &request.transfer,
                TransferEndpoint::Destination,
            )?;
            request.transfer.validate()?;
            request.readiness.validate()?;
            validate_destination_binding(
                &request.session,
                &request.transfer,
                &request.readiness.generation_evidence,
            )?;
            if request.readiness.ready_at > request.observed_at
                || request.readiness.transfer_id != request.transfer.transfer_id
                || request.readiness.manifest_hash
                    != request
                        .transfer
                        .manifest_hash
                        .ok_or(ContractError::InvalidRequest)?
            {
                return Err(ContractError::InvalidScope);
            }
            if request.transfer.readiness_receipt.as_ref() == Some(&request.readiness) {
                Ok(())
            } else {
                crate::phase1::transfer::mark_destination_ready(
                    &request.transfer,
                    request.readiness.clone(),
                    request.observed_at,
                )
                .map(|_| ())
            }
        }
        PeerBridgeRequest::AbortTransfer(request) => {
            validate_peer_session_at(
                &request.session,
                &request.session.pairing_id,
                &request.session.peer_id,
                request.observed_at,
            )?;
            validate_transfer_session(
                &request.session,
                &request.transfer,
                TransferEndpoint::Source,
            )?;
            request.transfer.validate()?;
            request.proof.validate_pre_activation(&request.transfer)?;
            if request.proof.aborted_at > request.observed_at {
                return Err(ContractError::InvalidRequest);
            }
            Ok(())
        }
    }
}
