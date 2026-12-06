//! WP4b implementation of the frozen WP1 `PeerBridgePort` contract.
//!
//! Canonical seam SHA-256:
//! dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4.
//! Pairing and transport internals remain private to this crate; this adapter is
//! the only public bridge used by WP3/WP4 runtime integrations.
use super::*;
use crate::host_endpoint::map_contract_error;
use crate::pairing::{
    Direction, Grants, MockKey, PairingAuthority, PairingError, PeerIdentity, VersionWindow,
};
use mgo_core::peer_ports::{
    AbortTransferRequest, ActivationRequest, ActivationStatusRequest, AuthenticateReply,
    AuthenticateRequest, AuthorizeRemoteReply, AuthorizeRemoteRequest, CommitActivationRequest,
    DestinationReadyRequest, FenceRemoteLeaseRequest, FenceRequest, IssueRemoteLeaseRequest,
    NegotiateReply, NegotiateRequest, OpenSessionRequest, PairRequest, PeerAuditContext,
    PeerAuditHook, PeerAuthorityHook, PeerBridgeError, PeerBridgePort, PeerBridgeRequest,
    PeerPolicyHook, PeerSessionHandle, ReconcileRemoteRequest, RemotePrincipalMapping,
    RemotePrincipalRequest, RenewRemoteLeaseRequest, RevokePairingRequest,
    RevokeRemoteLeaseRequest, SessionRequest, TransferRequest, validate_peer_request,
};
use mgo_core::phase1::capability::Sha256;
use mgo_core::phase1::domain::AuthorityScope;
use mgo_core::phase1::human::ActorClass;
use mgo_core::phase1::identity::{
    ActorId, AppId, BackendInstanceId, BootId, ClaimId, CorrelationId, DaemonInstanceId,
    FenceEpoch, PairingId, PeerId, RequestId, SessionId as FrozenSessionId, TimestampMs,
};
use mgo_core::phase1::target::{
    RemoteLease, TargetAction, TargetCapabilitySnapshot, TargetPolicySnapshot,
};
use mgo_core::phase1::transfer::{
    ActivationStatusReply, StagedTransfer, TransferRecord, abort_transfer, authorize_activation,
    commit_activation, mark_destination_ready, resolve_activation_commit,
};
use mgo_core::phase1::version::{ProtocolVersion, SchemaVersion};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeploymentRole {
    Host,
    Mobile,
}
struct CoreState {
    role: DeploymentRole,
    pairs: PairingAuthority,
    sessions: RemoteSessionStore,
    handles: BTreeMap<String, PeerSessionHandle>,
    versions: BTreeMap<String, ProtocolVersion>,
    staged_transfers: BTreeMap<String, StagedTransfer>,
    transfers: BTreeMap<String, TransferRecord>,
}
impl CoreState {
    fn new(role: DeploymentRole) -> Self {
        Self {
            role,
            pairs: PairingAuthority::default(),
            sessions: RemoteSessionStore::default(),
            handles: BTreeMap::new(),
            versions: BTreeMap::new(),
            staged_transfers: BTreeMap::new(),
            transfers: BTreeMap::new(),
        }
    }

    fn retain_transfer(
        &mut self,
        record: TransferRecord,
    ) -> Result<TransferRecord, PeerBridgeError> {
        let key = record.transfer_id.as_str().to_owned();
        if let Some(existing) = self.transfers.get(&key) {
            if existing != &record {
                return Err(PeerBridgeError::InvalidRequest);
            }
            return Ok(existing.clone());
        }
        self.transfers.insert(key, record.clone());
        Ok(record)
    }
}
fn opaque(value: &str, error: PeerBridgeError) -> Result<String, PeerBridgeError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        Err(error)
    } else {
        Ok(value.into())
    }
}
fn ms(value: TimestampMs) -> u64 {
    value.0
}
fn all_target_actions() -> [TargetAction; 6] {
    [
        TargetAction::Observe,
        TargetAction::Act,
        TargetAction::Cancel,
        TargetAction::Transfer,
        TargetAction::HumanTakeover,
        TargetAction::EmergencyFence,
    ]
}
fn map_error(error: SessionError) -> PeerBridgeError {
    match error {
        SessionError::UnknownSession => PeerBridgeError::StaleSession,
        SessionError::StaleGeneration
        | SessionError::StaleFence
        | SessionError::LeaseNotActive
        | SessionError::LeaseExpired => PeerBridgeError::StaleFence,
        SessionError::AuthorityDenied => PeerBridgeError::PermissionDenied,
        SessionError::LedgerUnavailable => PeerBridgeError::AuthorityUnavailable,
        SessionError::Overflow => PeerBridgeError::Internal,
        _ => PeerBridgeError::InvalidRequest,
    }
}
fn map_pairing_error(error: PairingError) -> PeerBridgeError {
    match error {
        PairingError::Replay | PairingError::BadProof | PairingError::SpoofedPeer => {
            PeerBridgeError::Unauthenticated
        }
        PairingError::Expired => PeerBridgeError::PairingExpired,
        PairingError::Revoked => PeerBridgeError::PairingRevoked,
        PairingError::IncompatibleVersion => PeerBridgeError::VersionMismatch,
        PairingError::UnknownPair | PairingError::UnknownAttempt => {
            PeerBridgeError::Unauthenticated
        }
        _ => PeerBridgeError::InvalidRequest,
    }
}
fn nonce_for_pair(pairing_id: &str) -> String {
    let suffix = pairing_id
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .concat();
    format!("mgo-pair-nonce-{suffix}")
}
const MOCK_PAIR_PROOF: &[u8] = b"mgo-mock-pair-proof";

/// `Mutex` is used only for deterministic single-threaded mocks; production
/// adapters may replace it without moving pairing/session state outside this file.
pub struct PeerBridge {
    state: Mutex<CoreState>,
}
impl PeerBridge {
    fn with_role(role: DeploymentRole) -> Self {
        Self {
            state: Mutex::new(CoreState::new(role)),
        }
    }
    pub fn new() -> Self {
        Self::with_role(DeploymentRole::Host)
    }
    pub fn mobile() -> Self {
        Self::with_role(DeploymentRole::Mobile)
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, CoreState>, PeerBridgeError> {
        self.state.lock().map_err(|_| PeerBridgeError::Internal)
    }
}
impl Default for PeerBridge {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_request(request: &PeerBridgeRequest) -> Result<(), PeerBridgeError> {
    validate_peer_request(request).map_err(map_contract_error)
}

/// A manifest is never self-authenticating. The owning runtime must already have
/// admitted its pairing, directional grant, and expected hash through the frozen
/// `TransferAuthenticator` seam; this mock retains no secret material.
struct CoreTransferAuthenticator;
impl mgo_core::phase1::transfer::TransferAuthenticator for CoreTransferAuthenticator {
    fn verify_manifest(&self, _manifest: &mgo_core::phase1::transfer::TransferManifest) -> bool {
        false
    }
}
fn pair_for_handle<'a>(
    state: &'a CoreState,
    handle: &PeerSessionHandle,
) -> Result<&'a crate::pairing::PairRecord, PeerBridgeError> {
    let pair = state
        .pairs
        .get(handle.pairing_id.as_str())
        .ok_or(PeerBridgeError::Unauthenticated)?;
    if pair.state == crate::pairing::PairState::Revoked {
        return Err(PeerBridgeError::PairingRevoked);
    }
    if pair.state != crate::pairing::PairState::Active {
        return Err(PeerBridgeError::Unauthenticated);
    }
    Ok(pair)
}
fn validate_handle(state: &CoreState, handle: &PeerSessionHandle) -> Result<(), PeerBridgeError> {
    handle.validate().map_err(map_contract_error)?;
    let stored = state
        .handles
        .get(handle.session_id.as_str())
        .ok_or(PeerBridgeError::StaleSession)?;
    if stored != handle {
        return Err(PeerBridgeError::StaleFence);
    }
    let session = state
        .sessions
        .get(&SessionId(handle.session_id.as_str().into()))
        .ok_or(PeerBridgeError::StaleSession)?;
    if session.pair_id.0 != handle.pairing_id.as_str()
        || session.peer_id.0 != handle.peer_id.as_str()
        || session.principal.0 != handle.remote_principal_id.as_str()
        || session.target.0 != handle.target_id.as_str()
        || session.generation != Epoch(handle.session_generation.get())
        || session.fence != Epoch(handle.fence_epoch.get())
    {
        return Err(PeerBridgeError::StaleFence);
    }
    pair_for_handle(state, handle)?;
    Ok(())
}
fn check_peer(state: &CoreState, pairing_id: &str, peer_id: &str) -> Result<(), PeerBridgeError> {
    let pair = state
        .pairs
        .get(pairing_id)
        .ok_or(PeerBridgeError::Unauthenticated)?;
    if pair.state == crate::pairing::PairState::Revoked {
        return Err(PeerBridgeError::PairingRevoked);
    }
    if pair.state != crate::pairing::PairState::Active {
        return Err(PeerBridgeError::Unauthenticated);
    }
    let expected_peer = match state.role {
        DeploymentRole::Host => &pair.phone,
        DeploymentRole::Mobile => &pair.computer,
    };
    if expected_peer.peer_id != peer_id {
        return Err(PeerBridgeError::PermissionDenied);
    }
    Ok(())
}
fn target_scope(request: &OpenSessionRequest) -> AuthorityScope {
    request.authority_scope.clone()
}
fn full_handle(
    request: &OpenSessionRequest,
    session: &RemoteSession,
    remote_lease: Option<RemoteLease>,
) -> Result<PeerSessionHandle, PeerBridgeError> {
    let session_id =
        FrozenSessionId::new(session.id.0.clone()).map_err(|_| PeerBridgeError::InvalidRequest)?;
    let claim_id = ClaimId::new(format!("mock-claim-{}", session.id.0))
        .map_err(|_| PeerBridgeError::InvalidRequest)?;
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: target_scope(request),
        session_id: session_id.clone(),
        revision: 1,
        allowed_actions: all_target_actions()
            .into_iter()
            .map(|action| action.capability_name().to_owned())
            .collect(),
        evidence_hash: Sha256::from_bytes([7; 32]),
    };
    let policy = TargetPolicySnapshot {
        authority_scope: target_scope(request),
        revision: 1,
        allowed_actions: all_target_actions().into_iter().collect(),
        human_confirmation_required: false,
    };
    let version = ProtocolVersion::CURRENT;
    let handle = PeerSessionHandle {
        pairing_id: request.pairing_id.clone(),
        peer_id: request.peer_id.clone(),
        session_id,
        remote_principal_id: request.remote_principal_id.clone(),
        target_id: request.target_id.clone(),
        authority_scope: target_scope(request),
        session_generation: request.requested_generation,
        daemon_boot_id: BootId::new("mock-daemon-boot")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        daemon_instance_id: DaemonInstanceId::new("mock-daemon-instance")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        backend_instance_id: BackendInstanceId::new("mock-backend-instance")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        protocol_version: version,
        schema_version: SchemaVersion::PROTOCOL_V1,
        claim_id,
        claim_epoch: request.requested_claim_epoch,
        fence_epoch: FenceEpoch::new(session.fence.0),
        expires_at: TimestampMs(session.lease.expires_at),
        capabilities,
        policy,
        remote_lease,
    };
    handle.validate().map_err(map_contract_error)?;
    Ok(handle)
}
fn pending_handle(request: &OpenSessionRequest) -> Result<PeerSessionHandle, PeerBridgeError> {
    let session_id =
        FrozenSessionId::new("pending-open").map_err(|_| PeerBridgeError::InvalidRequest)?;
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: target_scope(request),
        session_id: session_id.clone(),
        revision: 1,
        allowed_actions: all_target_actions()
            .into_iter()
            .map(|action| action.capability_name().to_owned())
            .collect(),
        evidence_hash: Sha256::from_bytes([7; 32]),
    };
    let policy = TargetPolicySnapshot {
        authority_scope: target_scope(request),
        revision: 1,
        allowed_actions: all_target_actions().into_iter().collect(),
        human_confirmation_required: false,
    };
    let handle = PeerSessionHandle {
        pairing_id: request.pairing_id.clone(),
        peer_id: request.peer_id.clone(),
        session_id,
        remote_principal_id: request.remote_principal_id.clone(),
        target_id: request.target_id.clone(),
        authority_scope: target_scope(request),
        session_generation: request.requested_generation,
        daemon_boot_id: BootId::new("mock-daemon-boot")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        daemon_instance_id: DaemonInstanceId::new("mock-daemon-instance")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        backend_instance_id: BackendInstanceId::new("mock-backend-instance")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        claim_id: ClaimId::new("mock-claim-pending-open")
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        claim_epoch: request.requested_claim_epoch,
        fence_epoch: request.requested_fence_epoch,
        expires_at: TimestampMs(300_000),
        capabilities,
        policy,
        remote_lease: None,
    };
    handle.validate().map_err(map_contract_error)?;
    Ok(handle)
}
fn map_actor(
    authority: &dyn PeerAuthorityHook,
    handle: &PeerSessionHandle,
    asserted_actor_id: ActorId,
) -> Result<RemotePrincipalMapping, PeerBridgeError> {
    let request = RemotePrincipalRequest {
        session: handle.clone(),
        asserted_actor_id,
    };
    let mapping = authority.map_remote_principal(&request)?;
    mapping.validate(&request).map_err(map_contract_error)?;
    if mapping.actor.actor_class != ActorClass::AiOrUntrustedSameUser {
        return Err(PeerBridgeError::Unauthenticated);
    }
    Ok(mapping)
}
fn audit_context(
    state: &CoreState,
    handle: &PeerSessionHandle,
    _at: TimestampMs,
) -> Result<PeerAuditContext, PeerBridgeError> {
    pair_for_handle(state, handle)?;
    Ok(PeerAuditContext {
        target_id: Some(handle.target_id.clone()),
        target_lineage_id: Some(handle.authority_scope.target_lineage_id.clone()),
        authority_scope: Some(handle.authority_scope.clone()),
        pairing_id: Some(handle.pairing_id.clone()),
        origin_peer_id: Some(handle.peer_id.clone()),
        remote_principal_id: Some(handle.remote_principal_id.clone()),
        phone_app_id: Some(
            AppId::new("mgo-mobile-app").map_err(|_| PeerBridgeError::InvalidRequest)?,
        ),
        paired_computer_peer_id: Some(
            PeerId::new(
                state
                    .pairs
                    .get(handle.pairing_id.as_str())
                    .ok_or(PeerBridgeError::Unauthenticated)?
                    .computer
                    .peer_id
                    .clone(),
            )
            .map_err(|_| PeerBridgeError::InvalidRequest)?,
        ),
        // Confirmation must come from a runtime-owned, causally bound signal.
        // The mock does not fabricate human attribution and therefore fails
        // closed for operations that require it.
        human_confirmation: None,
        request_id: Some(
            RequestId::new("mock-request").map_err(|_| PeerBridgeError::InvalidRequest)?,
        ),
        correlation_id: Some(
            CorrelationId::new("mock-correlation").map_err(|_| PeerBridgeError::InvalidRequest)?,
        ),
    })
}
fn validate_audit(
    operation: mgo_core::peer_ports::PeerBridgeOperation,
    context: &PeerAuditContext,
) -> Result<(), PeerBridgeError> {
    context
        .validate_for_operation(operation)
        .map_err(map_contract_error)
}
fn record_audit(
    audit: &dyn PeerAuditHook,
    operation: mgo_core::peer_ports::PeerBridgeOperation,
    context: &PeerAuditContext,
    at: TimestampMs,
) -> Result<(), PeerBridgeError> {
    validate_audit(operation, context)?;
    audit.record(operation, context, at);
    Ok(())
}
/// Host deployment construction. WP3 may construct this and supply runtime hooks.
pub struct HostPeerBridge {
    bridge: PeerBridge,
}
impl HostPeerBridge {
    pub fn new() -> Self {
        Self {
            bridge: PeerBridge::with_role(DeploymentRole::Host),
        }
    }
}
impl Default for HostPeerBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Mobile deployment construction. WP4 may construct this and supply runtime hooks.
pub struct MobilePeerBridge {
    bridge: PeerBridge,
}
impl MobilePeerBridge {
    pub fn new() -> Self {
        Self {
            bridge: PeerBridge::with_role(DeploymentRole::Mobile),
        }
    }
}
impl Default for MobilePeerBridge {
    fn default() -> Self {
        Self::new()
    }
}

macro_rules! forward_port {
    ($bridge:ident) => {
        impl PeerBridgePort for $bridge {
            fn pair(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: PairRequest,
            ) -> Result<PairingId, PeerBridgeError> {
                self.bridge.pair(authority, audit, request)
            }
            fn authenticate(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: AuthenticateRequest,
            ) -> Result<AuthenticateReply, PeerBridgeError> {
                self.bridge.authenticate(authority, audit, request)
            }
            fn negotiate(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: NegotiateRequest,
            ) -> Result<NegotiateReply, PeerBridgeError> {
                self.bridge.negotiate(authority, audit, request)
            }
            fn open_session(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: OpenSessionRequest,
            ) -> Result<PeerSessionHandle, PeerBridgeError> {
                self.bridge.open_session(authority, policy, audit, request)
            }
            fn renew_session(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: SessionRequest,
            ) -> Result<PeerSessionHandle, PeerBridgeError> {
                self.bridge.renew_session(authority, policy, audit, request)
            }
            fn fence_session(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: FenceRequest,
            ) -> Result<(), PeerBridgeError> {
                self.bridge.fence_session(authority, audit, request)
            }
            fn revoke_pairing(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: RevokePairingRequest,
            ) -> Result<(), PeerBridgeError> {
                self.bridge.revoke_pairing(authority, audit, request)
            }
            fn close_session(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: SessionRequest,
            ) -> Result<(), PeerBridgeError> {
                self.bridge.close_session(authority, audit, request)
            }
            fn map_remote_principal(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: RemotePrincipalRequest,
            ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
                self.bridge
                    .map_remote_principal(authority, policy, audit, request)
            }
            fn authorize_remote_request(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: AuthorizeRemoteRequest,
            ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
                self.bridge
                    .authorize_remote_request(authority, policy, audit, request)
            }
            fn reconcile_remote_state(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: ReconcileRemoteRequest,
            ) -> Result<Option<TimestampMs>, PeerBridgeError> {
                self.bridge
                    .reconcile_remote_state(authority, audit, request)
            }
            fn issue_remote_lease(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: IssueRemoteLeaseRequest,
            ) -> Result<RemoteLease, PeerBridgeError> {
                self.bridge
                    .issue_remote_lease(authority, policy, audit, request)
            }
            fn renew_remote_lease(
                &self,
                authority: &dyn PeerAuthorityHook,
                policy: &dyn PeerPolicyHook,
                audit: &dyn PeerAuditHook,
                request: RenewRemoteLeaseRequest,
            ) -> Result<RemoteLease, PeerBridgeError> {
                self.bridge
                    .renew_remote_lease(authority, policy, audit, request)
            }
            fn fence_remote_lease(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: FenceRemoteLeaseRequest,
            ) -> Result<(), PeerBridgeError> {
                self.bridge.fence_remote_lease(authority, audit, request)
            }
            fn revoke_remote_lease(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: RevokeRemoteLeaseRequest,
            ) -> Result<(), PeerBridgeError> {
                self.bridge.revoke_remote_lease(authority, audit, request)
            }
            fn transfer_manifest(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: TransferRequest,
            ) -> Result<StagedTransfer, PeerBridgeError> {
                self.bridge.transfer_manifest(authority, audit, request)
            }
            fn authorize_activation(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: ActivationRequest,
            ) -> Result<TransferRecord, PeerBridgeError> {
                self.bridge.authorize_activation(authority, audit, request)
            }
            fn commit_activation(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: CommitActivationRequest,
            ) -> Result<TransferRecord, PeerBridgeError> {
                self.bridge.commit_activation(authority, audit, request)
            }
            fn get_activation_status(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: ActivationStatusRequest,
            ) -> Result<ActivationStatusReply, PeerBridgeError> {
                self.bridge.get_activation_status(authority, audit, request)
            }
            fn mark_destination_ready(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: DestinationReadyRequest,
            ) -> Result<TransferRecord, PeerBridgeError> {
                self.bridge
                    .mark_destination_ready(authority, audit, request)
            }
            fn abort_transfer(
                &self,
                authority: &dyn PeerAuthorityHook,
                audit: &dyn PeerAuditHook,
                request: AbortTransferRequest,
            ) -> Result<TransferRecord, PeerBridgeError> {
                self.bridge.abort_transfer(authority, audit, request)
            }
        }
    };
}
forward_port!(HostPeerBridge);
forward_port!(MobilePeerBridge);

impl PeerBridgePort for PeerBridge {
    fn pair(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: PairRequest,
    ) -> Result<PairingId, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::Pair(request.clone()))?;
        let _ = authority;
        let mut state = self.lock()?;
        let id = opaque(request.pairing_id.as_str(), PeerBridgeError::InvalidRequest)?;
        let local = opaque(
            request.local_peer_id.as_str(),
            PeerBridgeError::InvalidRequest,
        )?;
        let remote = opaque(
            request.remote_peer_id.as_str(),
            PeerBridgeError::InvalidRequest,
        )?;
        if request.proof.expose_to_authenticated_peer() != MOCK_PAIR_PROOF {
            return Err(PeerBridgeError::Unauthenticated);
        }
        let (computer, phone) = match state.role {
            DeploymentRole::Host => (
                PeerIdentity::new(local, "mgo-host-app")
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
                PeerIdentity::new(remote, "mgo-mobile-app")
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
            ),
            DeploymentRole::Mobile => (
                PeerIdentity::new(remote, "mgo-host-app")
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
                PeerIdentity::new(local, "mgo-mobile-app")
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
            ),
        };
        let context = PeerAuditContext {
            pairing_id: request.pairing_id.clone().into(),
            ..PeerAuditContext::default()
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::Pair,
            &context,
            request.requested_at,
        )?;
        let now = ms(request.requested_at);
        let nonce = nonce_for_pair(&id);
        state
            .pairs
            .begin(nonce.clone(), now, 300_000)
            .map_err(map_pairing_error)?;
        state
            .pairs
            .authenticate_with_id(
                &nonce,
                &id,
                &computer,
                &computer,
                phone.clone(),
                request.proof.expose_to_authenticated_peer(),
                MOCK_PAIR_PROOF,
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0,
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0,
                },
                BTreeMap::<Direction, Grants>::new(),
                MockKey::fixture(1),
                now,
                300_000,
            )
            .map_err(map_pairing_error)?;
        // This mock entry point represents a pairing flow whose transcript has
        // already been visibly confirmed on both devices by the runtime UI.
        state
            .pairs
            .confirm(&id, &computer, now)
            .map_err(map_pairing_error)?;
        state
            .pairs
            .confirm(&id, &phone, now)
            .map_err(map_pairing_error)?;
        state.versions.insert(id.clone(), ProtocolVersion::CURRENT);
        PairingId::new(id).map_err(|_| PeerBridgeError::InvalidRequest)
    }
    fn authenticate(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::Authenticate(request.clone()))?;
        let state = self.lock()?;
        let id = opaque(request.pairing_id.as_str(), PeerBridgeError::InvalidRequest)?;
        let peer = opaque(request.peer_id.as_str(), PeerBridgeError::InvalidRequest)?;
        check_peer(&state, &id, &peer)?;
        let pair = state
            .pairs
            .get(&id)
            .ok_or(PeerBridgeError::Unauthenticated)?;
        if ms(request.presented_at) >= pair.expires_at_ms {
            return Err(PeerBridgeError::PairingExpired);
        }
        if request.proof.expose_to_authenticated_peer() != MOCK_PAIR_PROOF {
            return Err(PeerBridgeError::Unauthenticated);
        }
        let reply = AuthenticateReply {
            peer_id: PeerId::new(peer).map_err(|_| PeerBridgeError::InvalidRequest)?,
            authenticated_at: request.presented_at,
            expires_at: TimestampMs(pair.expires_at_ms),
        };
        reply.validate().map_err(map_contract_error)?;
        let context = PeerAuditContext {
            pairing_id: request.pairing_id.clone().into(),
            ..PeerAuditContext::default()
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::Authenticate,
            &context,
            request.presented_at,
        )?;
        Ok(reply)
    }
    fn negotiate(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: NegotiateRequest,
    ) -> Result<NegotiateReply, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::Negotiate(request.clone()))?;
        let mut state = self.lock()?;
        let id = opaque(request.pairing_id.as_str(), PeerBridgeError::InvalidRequest)?;
        let peer = opaque(request.peer_id.as_str(), PeerBridgeError::InvalidRequest)?;
        check_peer(&state, &id, &peer)?;
        let pair = state
            .pairs
            .get(&id)
            .ok_or(PeerBridgeError::Unauthenticated)?;
        let negotiated =
            ProtocolVersion::new(pair.negotiated_version.major, pair.negotiated_version.minor);
        let selected = request
            .supported_versions
            .iter()
            .copied()
            .filter(|version| version.major == negotiated.major && *version <= negotiated)
            .max()
            .ok_or(PeerBridgeError::VersionMismatch)?;
        let reply = NegotiateReply {
            pairing_id: request.pairing_id.clone(),
            peer_id: request.peer_id.clone(),
            negotiated_version: selected,
        };
        reply.validate().map_err(map_contract_error)?;
        state.versions.insert(id.clone(), selected);
        let context = PeerAuditContext {
            pairing_id: request.pairing_id.clone().into(),
            ..PeerAuditContext::default()
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::Negotiate,
            &context,
            TimestampMs(0),
        )?;
        Ok(reply)
    }
    fn open_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: OpenSessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::OpenSession(request.clone()))?;
        let id = opaque(request.pairing_id.as_str(), PeerBridgeError::InvalidRequest)?;
        let peer = opaque(request.peer_id.as_str(), PeerBridgeError::InvalidRequest)?;
        let principal = opaque(
            request.remote_principal_id.as_str(),
            PeerBridgeError::InvalidRequest,
        )?;
        let mut state = self.lock()?;
        check_peer(&state, &id, &peer)?;
        state
            .versions
            .get(&id)
            .ok_or(PeerBridgeError::VersionMismatch)?;
        let pending = pending_handle(&request)?;
        let mapping = map_actor(
            authority,
            &pending,
            ActorId::new(principal.clone()).map_err(|_| PeerBridgeError::InvalidRequest)?,
        )?;
        policy.authorize(
            &mapping.actor,
            mgo_core::peer_ports::PeerBridgeOperation::OpenSession,
        )?;
        let observed_at = TimestampMs(0);
        let session = state
            .sessions
            .acquire_with_fence(SessionAcquisition {
                pair_id: PairId(id.clone()),
                peer_id: PeerId(peer.clone()),
                principal: PrincipalId(principal.clone()),
                target: TargetId(request.target_id.as_str().to_owned()),
                generation: Epoch(request.requested_generation.get()),
                fence: Epoch(request.requested_fence_epoch.get()),
                now: observed_at.0,
                ttl_ms: 300_000,
            })
            .map_err(map_error)?;
        let handle = full_handle(&request, &session, None)?;
        state.handles.insert(session.id.0.clone(), handle.clone());
        let context = audit_context(&state, &handle, observed_at)?;
        drop(state);
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::OpenSession,
            &context,
            observed_at,
        )?;
        Ok(handle)
    }
    fn renew_session(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: SessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::RenewSession(request.clone()))?;
        let handle = request.session.clone();
        let (next, context, now) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let mapping = map_actor(
                authority,
                &handle,
                ActorId::new(handle.remote_principal_id.as_str())
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
            )?;
            policy.authorize(
                &mapping.actor,
                mgo_core::peer_ports::PeerBridgeOperation::RenewSession,
            )?;
            if handle.expires_at.0 == 0 {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let now = handle.expires_at.0 - 1;
            let context = audit_context(&state, &handle, TimestampMs(now))?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::RenewSession,
                &context,
            )?;
            let session = state
                .sessions
                .renew(
                    &SessionId(handle.session_id.as_str().into()),
                    Epoch(handle.session_generation.get()),
                    Epoch(handle.fence_epoch.get()),
                    now,
                    300_000,
                )
                .map_err(map_error)?;
            let open_request = OpenSessionRequest {
                pairing_id: handle.pairing_id.clone(),
                peer_id: handle.peer_id.clone(),
                remote_principal_id: handle.remote_principal_id.clone(),
                target_id: handle.target_id.clone(),
                authority_scope: handle.authority_scope.clone(),
                requested_generation: handle.session_generation,
                requested_claim_epoch: handle.claim_epoch,
                requested_fence_epoch: handle.fence_epoch,
            };
            let remote_lease = state.sessions.frozen_remote_lease(&session.id).cloned();
            let next = full_handle(&open_request, &session, remote_lease)?;
            state.handles.insert(session.id.0.clone(), next.clone());
            (next, context, now)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::RenewSession,
            &context,
            TimestampMs(now),
        )
        .map(|()| next)
    }
    fn fence_session(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRequest,
    ) -> Result<(), PeerBridgeError> {
        validate_request(&PeerBridgeRequest::FenceSession(request.clone()))?;
        let handle = request.session.clone();
        let context = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::FenceSession,
                &context,
            )?;
            state
                .sessions
                .fence(
                    &SessionId(handle.session_id.as_str().into()),
                    Epoch(handle.session_generation.get()),
                    ms(request.observed_at),
                )
                .map_err(map_error)?;
            let id = SessionId(handle.session_id.as_str().into());
            state.sessions.frozen_remote_leases.remove(&id);
            context
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::FenceSession,
            &context,
            request.observed_at,
        )
    }
    fn revoke_pairing(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokePairingRequest,
    ) -> Result<(), PeerBridgeError> {
        validate_request(&PeerBridgeRequest::RevokePairing(request.clone()))?;
        let context = {
            let mut state = self.lock()?;
            let id = opaque(request.pairing_id.as_str(), PeerBridgeError::InvalidRequest)?;
            state
                .pairs
                .get(&id)
                .ok_or(PeerBridgeError::Unauthenticated)?;
            let context = PeerAuditContext {
                pairing_id: request.pairing_id.clone().into(),
                ..PeerAuditContext::default()
            };
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::RevokePairing,
                &context,
            )?;
            state
                .sessions
                .fence_pair(&PairId(id.clone()), ms(request.observed_at))
                .map_err(map_error)?;
            state.pairs.revoke(&id).map_err(map_pairing_error)?;
            context
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::RevokePairing,
            &context,
            request.observed_at,
        )
    }
    fn close_session(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: SessionRequest,
    ) -> Result<(), PeerBridgeError> {
        validate_request(&PeerBridgeRequest::CloseSession(request.clone()))?;
        let handle = request.session.clone();
        if handle.expires_at.0 == 0 {
            return Err(PeerBridgeError::InvalidRequest);
        }
        let now = handle.expires_at.0 - 1;
        let context = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let context = audit_context(&state, &handle, TimestampMs(now))?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::CloseSession,
                &context,
            )?;
            state
                .sessions
                .release(
                    &SessionId(handle.session_id.as_str().into()),
                    Epoch(handle.session_generation.get()),
                    Epoch(handle.fence_epoch.get()),
                    now,
                )
                .map_err(map_error)?;
            state
                .sessions
                .frozen_remote_leases
                .remove(&SessionId(handle.session_id.as_str().into()));
            context
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::CloseSession,
            &context,
            TimestampMs(now),
        )
    }
    fn map_remote_principal(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::MapRemotePrincipal(request.clone()))?;
        let handle = request.session.clone();
        let (mapping, context) = {
            let state = self.lock()?;
            validate_handle(&state, &handle)?;
            let mapping = map_actor(authority, &handle, request.asserted_actor_id)?;
            policy.authorize(
                &mapping.actor,
                mgo_core::peer_ports::PeerBridgeOperation::MapRemotePrincipal,
            )?;
            let context = audit_context(&state, &handle, mapping.mapped_at)?;
            (mapping, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::MapRemotePrincipal,
            &context,
            mapping.mapped_at,
        )?;
        Ok(mapping)
    }
    fn authorize_remote_request(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::AuthorizeRemoteRequest(request.clone()))?;
        let handle = request.session.clone();
        let (actor, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            state
                .sessions
                .authorize(
                    &SessionId(handle.session_id.as_str().into()),
                    Epoch(handle.session_generation.get()),
                    Epoch(handle.fence_epoch.get()),
                    request.operation_id.as_str(),
                    ms(request.requested_at),
                )
                .map_err(map_error)?;
            let mapping = map_actor(authority, &handle, request.actor_id.clone())?;
            let actor = mapping.actor;
            policy.authorize(
                &actor,
                mgo_core::peer_ports::PeerBridgeOperation::AuthorizeRemoteRequest,
            )?;
            let context = audit_context(&state, &handle, request.requested_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::AuthorizeRemoteRequest,
                &context,
            )?;
            (actor, context)
        };
        let reply = authority.authorize_remote_request(&request, &actor)?;
        reply.validate(&request).map_err(map_contract_error)?;
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::AuthorizeRemoteRequest,
            &context,
            request.requested_at,
        )?;
        Ok(reply)
    }
    fn reconcile_remote_state(
        &self,
        authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::ReconcileRemoteState(request.clone()))?;
        let handle = request.session.clone();
        let result;
        let context;
        {
            let state = self.lock()?;
            validate_handle(&state, &handle)?;
            // Fence/disconnect only after the authoritative reconciliation has
            // completed. A failed authority hook must not silently close the
            // currently valid local session.
            result = authority.reconcile_remote_state(&request)?;
            context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::ReconcileRemoteState,
                &context,
            )?;
        }
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::ReconcileRemoteState,
            &context,
            request.observed_at,
        )?;
        let mut state = self.lock()?;
        validate_handle(&state, &handle)?;
        let id = SessionId(handle.session_id.as_str().into());
        state
            .sessions
            .disconnect(&id, Epoch(handle.session_generation.get()))
            .map_err(map_error)?;
        state.sessions.frozen_remote_leases.remove(&id);
        state.handles.remove(handle.session_id.as_str());
        Ok(result)
    }
    fn issue_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: IssueRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::IssueRemoteLease(request.clone()))?;
        let handle = request.session.clone();
        let (lease, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let mapping = map_actor(
                authority,
                &handle,
                ActorId::new(handle.remote_principal_id.as_str())
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
            )?;
            policy.authorize(
                &mapping.actor,
                mgo_core::peer_ports::PeerBridgeOperation::IssueRemoteLease,
            )?;
            let expires_at = request
                .observed_at
                .0
                .checked_add(request.requested_ttl_ms)
                .ok_or(PeerBridgeError::Internal)?;
            let lease = RemoteLease {
                lease_id: request.lease_id.clone(),
                pairing_id: handle.pairing_id.clone(),
                origin_peer_id: handle.peer_id.clone(),
                remote_principal_id: handle.remote_principal_id.clone(),
                authority_scope: handle.authority_scope.clone(),
                target_session_id: handle.session_id.clone(),
                target_session_generation: handle.session_generation,
                claim_id: handle.claim_id.clone(),
                claim_epoch: handle.claim_epoch,
                fence_epoch: handle.fence_epoch,
                allowed_actions: request.allowed_actions.clone(),
                issued_at: request.observed_at,
                expires_at: TimestampMs(expires_at),
                capabilities: handle.capabilities.clone(),
                policy: handle.policy.clone(),
            };
            lease.validate().map_err(map_contract_error)?;
            state
                .sessions
                .issue_frozen_remote_lease(lease.clone(), ms(request.observed_at))
                .map_err(map_error)?;
            let mut next = handle.clone();
            next.remote_lease = Some(lease.clone());
            next.validate().map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::IssueRemoteLease,
                &context,
            )?;
            state
                .handles
                .insert(handle.session_id.as_str().to_owned(), next);
            (lease, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::IssueRemoteLease,
            &context,
            request.observed_at,
        )?;
        Ok(lease)
    }
    fn renew_remote_lease(
        &self,
        authority: &dyn PeerAuthorityHook,
        policy: &dyn PeerPolicyHook,
        audit: &dyn PeerAuditHook,
        request: RenewRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::RenewRemoteLease(request.clone()))?;
        let previous = request.lease.clone();
        let (lease, context) = {
            let mut state = self.lock()?;
            let handle = state
                .handles
                .get(previous.target_session_id.as_str())
                .cloned()
                .ok_or(PeerBridgeError::StaleSession)?;
            if handle.remote_lease.as_ref() != Some(&previous) {
                return Err(PeerBridgeError::StaleFence);
            }
            let mapping = map_actor(
                authority,
                &handle,
                ActorId::new(handle.remote_principal_id.as_str())
                    .map_err(|_| PeerBridgeError::InvalidRequest)?,
            )?;
            policy.authorize(
                &mapping.actor,
                mgo_core::peer_ports::PeerBridgeOperation::RenewRemoteLease,
            )?;
            let expires_at = request
                .observed_at
                .0
                .checked_add(request.requested_ttl_ms)
                .ok_or(PeerBridgeError::Internal)?;
            let mut renewed = previous.clone();
            renewed.expires_at = TimestampMs(expires_at);
            let mut next = handle.clone();
            next.remote_lease = Some(renewed.clone());
            // Renewing the remote lease must not shorten the enclosing session.
            next.expires_at = handle.expires_at.max(renewed.expires_at);
            next.validate().map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::RenewRemoteLease,
                &context,
            )?;
            state
                .sessions
                .renew_frozen_remote_lease(&previous, renewed.clone(), ms(request.observed_at))
                .map_err(map_error)?;
            state
                .handles
                .insert(handle.session_id.as_str().to_owned(), next);
            (renewed, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::RenewRemoteLease,
            &context,
            request.observed_at,
        )?;
        Ok(lease)
    }
    fn fence_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        validate_request(&PeerBridgeRequest::FenceRemoteLease(request.clone()))?;
        let lease = request.lease.clone();
        let context = {
            let mut state = self.lock()?;
            let handle = state
                .handles
                .get(lease.target_session_id.as_str())
                .cloned()
                .ok_or(PeerBridgeError::StaleSession)?;
            if handle.remote_lease.as_ref() != Some(&lease) {
                return Err(PeerBridgeError::StaleFence);
            }
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::FenceRemoteLease,
                &context,
            )?;
            state
                .sessions
                .fence_frozen_remote_lease(
                    &lease,
                    Epoch(request.next_fence_epoch.get()),
                    ms(request.observed_at),
                )
                .map_err(map_error)?;
            context
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::FenceRemoteLease,
            &context,
            request.observed_at,
        )
    }
    fn revoke_remote_lease(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        validate_request(&PeerBridgeRequest::RevokeRemoteLease(request.clone()))?;
        let lease = request.lease.clone();
        let context = {
            let mut state = self.lock()?;
            let handle = state
                .handles
                .get(lease.target_session_id.as_str())
                .cloned()
                .ok_or(PeerBridgeError::StaleSession)?;
            if handle.remote_lease.as_ref() != Some(&lease) {
                return Err(PeerBridgeError::StaleFence);
            }
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::RevokeRemoteLease,
                &context,
            )?;
            state
                .sessions
                .revoke_frozen_remote_lease(&lease, ms(request.observed_at))
                .map_err(map_error)?;
            context
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::RevokeRemoteLease,
            &context,
            request.observed_at,
        )
    }
    fn transfer_manifest(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: TransferRequest,
    ) -> Result<StagedTransfer, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::TransferManifest(request.clone()))?;
        let handle = request.session.clone();
        let (staged, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let authenticator = CoreTransferAuthenticator;
            let staged = mgo_core::phase1::transfer::stage_authenticated_manifest(
                &request.manifest,
                &authenticator,
                &request.authentication,
            )
            .map_err(|error| match error {
                mgo_core::phase1::error::ErrorCode::TransferIncomplete
                | mgo_core::phase1::error::ErrorCode::TransferRejected => {
                    PeerBridgeError::InvalidRequest
                }
                mgo_core::phase1::error::ErrorCode::PermissionDenied => {
                    PeerBridgeError::PermissionDenied
                }
                _ => PeerBridgeError::Internal,
            })?;
            let context = audit_context(&state, &handle, staged.authenticated_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::TransferManifest,
                &context,
            )?;
            let key = staged.manifest.transfer_id.as_str().to_owned();
            if let Some(existing) = state.staged_transfers.get(&key) {
                if existing != &staged {
                    return Err(PeerBridgeError::InvalidRequest);
                }
            } else {
                state.staged_transfers.insert(key, staged.clone());
            }
            (staged, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::TransferManifest,
            &context,
            staged.authenticated_at,
        )?;
        Ok(staged)
    }
    fn authorize_activation(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::AuthorizeActivation(request.clone()))?;
        let handle = request.session.clone();
        let (record, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let key = request.transfer.transfer_id.as_str().to_owned();
            if let Some(existing) = state.transfers.get(&key)
                && existing != &request.transfer
            {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let record = authorize_activation(
                &request.transfer,
                request.authorization.clone(),
                request.observed_at,
            )
            .map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::AuthorizeActivation,
                &context,
            )?;
            let record = state.retain_transfer(record)?;
            (record, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::AuthorizeActivation,
            &context,
            request.observed_at,
        )?;
        Ok(record)
    }
    fn commit_activation(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: CommitActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::CommitActivation(request.clone()))?;
        let handle = request.session.clone();
        let (record, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let key = request.transfer.transfer_id.as_str().to_owned();
            if let Some(existing) = state.transfers.get(&key)
                && existing != &request.transfer
            {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let record = commit_activation(
                &request.transfer,
                request.receipt.clone(),
                request.observed_at,
            )
            .map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::CommitActivation,
                &context,
            )?;
            let record = state.retain_transfer(record)?;
            (record, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::CommitActivation,
            &context,
            request.observed_at,
        )?;
        Ok(record)
    }
    fn get_activation_status(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: ActivationStatusRequest,
    ) -> Result<ActivationStatusReply, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::GetActivationStatus(request.clone()))?;
        let handle = request.session.clone();
        let (status, context) = {
            let state = self.lock()?;
            validate_handle(&state, &handle)?;
            let record = state
                .transfers
                .get(request.transfer_id.as_str())
                .ok_or(PeerBridgeError::OutcomeUnknown)?;
            if record.target_lineage_id != request.target_lineage_id
                || record.destination.authority_scope != handle.authority_scope
                || record.destination.target_id != request.target_id
            {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let status = resolve_activation_commit(record).map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            (status, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::GetActivationStatus,
            &context,
            request.observed_at,
        )?;
        Ok(status)
    }
    fn mark_destination_ready(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: DestinationReadyRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::MarkDestinationReady(request.clone()))?;
        let handle = request.session.clone();
        let (record, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let key = request.transfer.transfer_id.as_str().to_owned();
            if let Some(existing) = state.transfers.get(&key)
                && existing != &request.transfer
            {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let record = mark_destination_ready(
                &request.transfer,
                request.readiness.clone(),
                request.observed_at,
            )
            .map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::MarkDestinationReady,
                &context,
            )?;
            let record = state.retain_transfer(record)?;
            (record, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::MarkDestinationReady,
            &context,
            request.observed_at,
        )?;
        Ok(record)
    }
    fn abort_transfer(
        &self,
        _authority: &dyn PeerAuthorityHook,
        audit: &dyn PeerAuditHook,
        request: AbortTransferRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        validate_request(&PeerBridgeRequest::AbortTransfer(request.clone()))?;
        let handle = request.session.clone();
        let (record, context) = {
            let mut state = self.lock()?;
            validate_handle(&state, &handle)?;
            let key = request.transfer.transfer_id.as_str().to_owned();
            if let Some(existing) = state.transfers.get(&key)
                && existing != &request.transfer
            {
                return Err(PeerBridgeError::InvalidRequest);
            }
            let record = abort_transfer(
                &request.transfer,
                request.proof.clone(),
                request.observed_at,
            )
            .map_err(map_contract_error)?;
            let context = audit_context(&state, &handle, request.observed_at)?;
            validate_audit(
                mgo_core::peer_ports::PeerBridgeOperation::AbortTransfer,
                &context,
            )?;
            let record = state.retain_transfer(record)?;
            (record, context)
        };
        record_audit(
            audit,
            mgo_core::peer_ports::PeerBridgeOperation::AbortTransfer,
            &context,
            request.observed_at,
        )?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::peer_ports::{PeerBridgeOperation, SecretProof};
    use mgo_core::phase1::domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind};
    use mgo_core::phase1::human::ActorIdentity;
    use mgo_core::phase1::identity::{
        ClaimEpoch, IdempotencyKey, LeaseId, OperationId, RemotePrincipalId, SessionGeneration,
        TargetId as FrozenTargetId, TargetLineageId,
    };
    use mgo_core::phase1::target::TargetClaimScope;
    use std::sync::Mutex;

    #[derive(Default)]
    struct TestAudit {
        events: Mutex<Vec<(PeerBridgeOperation, PeerAuditContext, TimestampMs)>>,
    }
    impl PeerAuditHook for TestAudit {
        fn record(
            &self,
            operation: PeerBridgeOperation,
            context: &PeerAuditContext,
            at: TimestampMs,
        ) {
            self.events
                .lock()
                .unwrap()
                .push((operation, context.clone(), at));
        }
    }

    #[test]
    fn adapters_forward_without_owning_peer_state() {
        fn assert_port<T: PeerBridgePort>() {}
        assert_port::<HostPeerBridge>();
        assert_port::<MobilePeerBridge>();
    }

    struct TestAuthority {
        allowed_pairing: String,
        map_calls: Mutex<u32>,
        authorize_calls: Mutex<u32>,
    }
    impl TestAuthority {
        fn new(pairing_id: &str) -> Self {
            Self {
                allowed_pairing: pairing_id.into(),
                map_calls: Mutex::new(0),
                authorize_calls: Mutex::new(0),
            }
        }
        fn map_calls(&self) -> u32 {
            *self.map_calls.lock().unwrap()
        }
        fn map(
            &self,
            request: &RemotePrincipalRequest,
        ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
            *self.map_calls.lock().unwrap() += 1;
            if request.session.pairing_id.as_str() != self.allowed_pairing {
                return Err(PeerBridgeError::PermissionDenied);
            }
            Ok(RemotePrincipalMapping {
                remote_principal_id: request.session.remote_principal_id.clone(),
                pairing_id: request.session.pairing_id.clone(),
                peer_id: request.session.peer_id.clone(),
                session_id: request.session.session_id.clone(),
                session_generation: request.session.session_generation,
                target_id: request.session.target_id.clone(),
                actor: ActorIdentity::ai_or_untrusted_same_user(
                    ActorId::new("runtime-attested-actor").unwrap(),
                ),
                mapped_at: TimestampMs(0),
                evidence: None,
            })
        }
    }
    impl PeerAuthorityHook for TestAuthority {
        fn map_remote_principal(
            &self,
            request: &RemotePrincipalRequest,
        ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
            self.map(request)
        }
        fn authorize_remote_request(
            &self,
            request: &AuthorizeRemoteRequest,
            actor: &ActorIdentity,
        ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
            *self.authorize_calls.lock().unwrap() += 1;
            if request.session.pairing_id.as_str() != self.allowed_pairing
                || actor.actor_id.as_str() != "runtime-attested-actor"
                || actor.actor_class != ActorClass::AiOrUntrustedSameUser
            {
                return Err(PeerBridgeError::PermissionDenied);
            }
            Ok(AuthorizeRemoteReply {
                operation_id: request.operation_id.clone(),
                authorized_at: request.requested_at,
                claim_scope: TargetClaimScope {
                    authority_scope: request.authority_scope.clone(),
                    claim_id: request.claim_id.clone(),
                    claim_epoch: request.claim_epoch,
                    fence_epoch: request.fence_epoch,
                    device_id: request.authority_scope.device_id.clone(),
                },
            })
        }
        fn reconcile_remote_state(
            &self,
            request: &ReconcileRemoteRequest,
        ) -> Result<Option<TimestampMs>, PeerBridgeError> {
            if request.session.pairing_id.as_str() == self.allowed_pairing {
                Ok(None)
            } else {
                Err(PeerBridgeError::PermissionDenied)
            }
        }
    }

    struct TestPolicy {
        allowed: bool,
        actors: Mutex<Vec<ActorId>>,
    }
    impl TestPolicy {
        fn new(allowed: bool) -> Self {
            Self {
                allowed,
                actors: Mutex::new(Vec::new()),
            }
        }
        fn actors(&self) -> Vec<ActorId> {
            self.actors.lock().unwrap().clone()
        }
    }
    impl PeerPolicyHook for TestPolicy {
        fn authorize(
            &self,
            actor: &ActorIdentity,
            _operation: PeerBridgeOperation,
        ) -> Result<(), PeerBridgeError> {
            self.actors.lock().unwrap().push(actor.actor_id.clone());
            if self.allowed {
                Ok(())
            } else {
                Err(PeerBridgeError::PolicyDenied)
            }
        }
    }

    fn pair_request(pairing_id: &str, local: &str, remote: &str) -> PairRequest {
        PairRequest {
            pairing_id: PairingId::new(pairing_id).unwrap(),
            local_peer_id: PeerId::new(local).unwrap(),
            remote_peer_id: PeerId::new(remote).unwrap(),
            requested_at: TimestampMs(0),
            proof: SecretProof::new(MOCK_PAIR_PROOF.to_vec()),
        }
    }

    fn open_request(pairing_id: &str, peer_id: &str, principal: &str) -> OpenSessionRequest {
        let pairing_id = PairingId::new(pairing_id).unwrap();
        let peer_id = PeerId::new(peer_id).unwrap();
        let remote_principal_id = RemotePrincipalId::new(principal).unwrap();
        let target_id = FrozenTargetId::new("desktop-runtime-target").unwrap();
        let generation = SessionGeneration::new(1);
        let authority_scope = AuthorityScope {
            target_lineage_id: TargetLineageId::new("desktop-target-lineage").unwrap(),
            target_id: target_id.clone(),
            target_kind: TargetKind::DesktopApp,
            deployment_mode: DeploymentMode::DesktopInstallation,
            control_direction: if pairing_id.as_str() == "pair-a" {
                ControlDirection::LocalDesktop
            } else {
                ControlDirection::ConnectedComputer
            },
            device_id: None,
            app_id: Some(AppId::new("mgo-host-app").unwrap()),
            surface_id: None,
            origin_peer_id: Some(peer_id.clone()),
            pairing_id: Some(pairing_id.clone()),
            remote_principal_id: Some(remote_principal_id.clone()),
            remote_session_generation: Some(generation),
        };
        OpenSessionRequest {
            pairing_id,
            peer_id,
            remote_principal_id,
            target_id,
            authority_scope,
            requested_generation: generation,
            requested_claim_epoch: ClaimEpoch::new(1),
            requested_fence_epoch: FenceEpoch::new(1),
        }
    }

    fn open_fixture() -> (
        PeerBridge,
        TestAuthority,
        TestPolicy,
        TestAudit,
        PeerSessionHandle,
    ) {
        let bridge = PeerBridge::new();
        let authority = TestAuthority::new("pair-a");
        let policy = TestPolicy::new(true);
        let audit = TestAudit::default();
        bridge
            .pair(
                &authority,
                &audit,
                pair_request("pair-a", "computer-a", "phone-a"),
            )
            .unwrap();
        bridge
            .authenticate(
                &authority,
                &audit,
                AuthenticateRequest {
                    pairing_id: PairingId::new("pair-a").unwrap(),
                    peer_id: PeerId::new("phone-a").unwrap(),
                    presented_at: TimestampMs(1),
                    proof: SecretProof::new(MOCK_PAIR_PROOF.to_vec()),
                },
            )
            .unwrap();
        bridge
            .negotiate(
                &authority,
                &audit,
                NegotiateRequest {
                    pairing_id: PairingId::new("pair-a").unwrap(),
                    peer_id: PeerId::new("phone-a").unwrap(),
                    supported_versions: vec![ProtocolVersion::CURRENT],
                },
            )
            .unwrap();
        let handle = bridge
            .open_session(
                &authority,
                &policy,
                &audit,
                open_request("pair-a", "phone-a", "principal-a"),
            )
            .unwrap();
        (bridge, authority, policy, audit, handle)
    }

    fn authorize_request(handle: PeerSessionHandle) -> AuthorizeRemoteRequest {
        AuthorizeRemoteRequest {
            session: handle.clone(),
            target_id: handle.target_id.clone(),
            authority_scope: handle.authority_scope.clone(),
            remote_lease_id: None,
            actor_id: ActorId::new("caller-spoofed-actor").unwrap(),
            operation_id: OperationId::new("00000000-0000-0000-0000-000000000001").unwrap(),
            idempotency_key: Some(IdempotencyKey::new("idem-a").unwrap()),
            claim_id: handle.claim_id.clone(),
            claim_epoch: handle.claim_epoch,
            fence_epoch: handle.fence_epoch,
            requested_at: TimestampMs(2),
        }
    }

    #[test]
    fn pairing_proof_is_one_time_even_at_port_boundary() {
        let bridge = PeerBridge::new();
        let authority = TestAuthority::new("pair-a");
        let audit = TestAudit::default();
        bridge
            .pair(
                &authority,
                &audit,
                pair_request("pair-a", "computer-a", "phone-a"),
            )
            .unwrap();
        assert_eq!(
            bridge.pair(
                &authority,
                &audit,
                pair_request("pair-a", "computer-a", "phone-a")
            ),
            Err(PeerBridgeError::Unauthenticated)
        );
    }

    #[test]
    fn caller_actor_assertion_is_not_authoritative() {
        let (bridge, authority, policy, audit, handle) = open_fixture();
        let reply = bridge
            .authorize_remote_request(&authority, &policy, &audit, authorize_request(handle))
            .unwrap();
        assert_eq!(
            reply.operation_id.as_str(),
            "00000000-0000-0000-0000-000000000001"
        );
        assert_eq!(
            policy.actors().last().unwrap().as_str(),
            "runtime-attested-actor"
        );
        assert_eq!(*authority.authorize_calls.lock().unwrap(), 1);
    }

    #[test]
    fn cross_peer_handle_is_rejected_before_authority_mapping() {
        let (bridge, authority, policy, audit, mut handle) = open_fixture();
        let before = authority.map_calls();
        handle.pairing_id = PairingId::new("pair-b").unwrap();
        assert_eq!(
            bridge
                .authorize_remote_request(&authority, &policy, &audit, authorize_request(handle),),
            Err(PeerBridgeError::InvalidRequest)
        );
        assert_eq!(authority.map_calls(), before);
    }

    #[test]
    fn revocation_fences_before_later_remote_authorization() {
        let (bridge, authority, policy, audit, handle) = open_fixture();
        // The frozen seam requires runtime-owned human confirmation for pairing
        // revocation. This source-only mock has no such signal, so revocation
        // must fail closed rather than inventing confirmation or mutating state.
        assert_eq!(
            bridge.revoke_pairing(
                &authority,
                &audit,
                RevokePairingRequest {
                    pairing_id: PairingId::new("pair-a").unwrap(),
                    observed_at: TimestampMs(2),
                    reason: "test-revocation".into(),
                },
            ),
            Err(PeerBridgeError::InvalidRequest)
        );
        let before = authority.map_calls();
        // Store-level revocation still fences before any later dispatch and
        // remains the sole local state-machine owner.
        bridge
            .lock()
            .unwrap()
            .sessions
            .fence_pair(&PairId("pair-a".into()), 2)
            .unwrap();
        assert_eq!(
            bridge
                .authorize_remote_request(&authority, &policy, &audit, authorize_request(handle),),
            Err(PeerBridgeError::StaleFence)
        );
        assert_eq!(authority.map_calls(), before);
    }

    #[test]
    fn reconciliation_authority_failure_preserves_the_valid_session() {
        let (bridge, _authority, _policy, _audit, handle) = open_fixture();
        struct Deny;
        impl PeerAuthorityHook for Deny {
            fn map_remote_principal(
                &self,
                _request: &RemotePrincipalRequest,
            ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
                Err(PeerBridgeError::PermissionDenied)
            }
            fn authorize_remote_request(
                &self,
                _request: &AuthorizeRemoteRequest,
                _actor: &ActorIdentity,
            ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
                Err(PeerBridgeError::PermissionDenied)
            }
            fn reconcile_remote_state(
                &self,
                _request: &ReconcileRemoteRequest,
            ) -> Result<Option<TimestampMs>, PeerBridgeError> {
                Err(PeerBridgeError::AuthorityUnavailable)
            }
        }
        let audit = TestAudit::default();
        assert_eq!(
            bridge.reconcile_remote_state(
                &Deny,
                &audit,
                ReconcileRemoteRequest {
                    session: handle.clone(),
                    operation_id: OperationId::new("00000000-0000-0000-0000-000000000003",)
                        .unwrap(),
                    observed_at: TimestampMs(3),
                },
            ),
            Err(PeerBridgeError::AuthorityUnavailable)
        );
        let state = bridge.lock().unwrap();
        let session = state
            .sessions
            .get(&SessionId(handle.session_id.as_str().into()))
            .unwrap();
        assert!(session.valid_at(3));
        assert!(state.handles.contains_key(handle.session_id.as_str()));
    }

    #[test]
    fn remote_lease_renewal_must_advance_expiry_strictly() {
        // Frozen WP1 remote leases are direction D: a phone deployment controls
        // a connected computer. They are not leases issued by a desktop host to
        // a connected phone.
        let bridge = MobilePeerBridge::new();
        let authority = TestAuthority::new("pair-remote");
        let policy = TestPolicy::new(true);
        let audit = TestAudit::default();
        bridge
            .pair(
                &authority,
                &audit,
                pair_request("pair-remote", "phone-a", "computer-a"),
            )
            .unwrap();
        bridge
            .authenticate(
                &authority,
                &audit,
                AuthenticateRequest {
                    pairing_id: PairingId::new("pair-remote").unwrap(),
                    peer_id: PeerId::new("computer-a").unwrap(),
                    presented_at: TimestampMs(1),
                    proof: SecretProof::new(MOCK_PAIR_PROOF.to_vec()),
                },
            )
            .unwrap();
        bridge
            .negotiate(
                &authority,
                &audit,
                NegotiateRequest {
                    pairing_id: PairingId::new("pair-remote").unwrap(),
                    peer_id: PeerId::new("computer-a").unwrap(),
                    supported_versions: vec![ProtocolVersion::CURRENT],
                },
            )
            .unwrap();
        let mut request = open_request("pair-remote", "computer-a", "principal-a");
        request.authority_scope.deployment_mode = DeploymentMode::MobileEmbedded;
        request.authority_scope.control_direction = ControlDirection::ConnectedComputer;
        let handle = bridge
            .open_session(&authority, &policy, &audit, request)
            .unwrap();
        let lease = bridge
            .issue_remote_lease(
                &authority,
                &policy,
                &audit,
                IssueRemoteLeaseRequest {
                    session: handle,
                    lease_id: LeaseId::new("remote-lease-a").unwrap(),
                    allowed_actions: [TargetAction::Act].into(),
                    requested_ttl_ms: 50,
                    observed_at: TimestampMs(2),
                },
            )
            .unwrap();
        assert_eq!(
            bridge.renew_remote_lease(
                &authority,
                &policy,
                &audit,
                RenewRemoteLeaseRequest {
                    lease: lease.clone(),
                    requested_ttl_ms: lease.expires_at.0 - lease.issued_at.0 - 1,
                    observed_at: TimestampMs(3),
                },
            ),
            Err(PeerBridgeError::InvalidRequest)
        );
        let renewed = bridge
            .renew_remote_lease(
                &authority,
                &policy,
                &audit,
                RenewRemoteLeaseRequest {
                    lease,
                    requested_ttl_ms: 100,
                    observed_at: TimestampMs(3),
                },
            )
            .unwrap();
        assert!(renewed.expires_at.0 > TimestampMs(52).0);
        let state = bridge.bridge.lock().unwrap();
        let session = state
            .sessions
            .get(&SessionId(renewed.target_session_id.as_str().into()))
            .unwrap();
        // The 100 ms remote lease must not shorten the 300 s enclosing session.
        assert!(session.valid_at(200));
    }

    #[test]
    fn reconnect_reconciliation_never_restores_the_old_lease() {
        let (bridge, authority, policy, audit, handle) = open_fixture();
        bridge
            .reconcile_remote_state(
                &authority,
                &audit,
                ReconcileRemoteRequest {
                    session: handle.clone(),
                    operation_id: OperationId::new("00000000-0000-0000-0000-000000000002").unwrap(),
                    observed_at: TimestampMs(3),
                },
            )
            .unwrap();
        assert_eq!(
            bridge.renew_session(
                &authority,
                &policy,
                &audit,
                SessionRequest { session: handle }
            ),
            // Reconciliation discards the old handle, so a reconnect attempt is
            // rejected as an unknown/stale session before any lease is restored.
            Err(PeerBridgeError::StaleSession)
        );
    }

    #[test]
    fn mobile_deployment_binds_the_remote_computer_identity() {
        let bridge = MobilePeerBridge::new();
        let authority = TestAuthority::new("pair-m");
        let policy = TestPolicy::new(true);
        let audit = TestAudit::default();
        bridge
            .pair(
                &authority,
                &audit,
                pair_request("pair-m", "phone-m", "computer-m"),
            )
            .unwrap();
        let mut request = open_request("pair-m", "computer-m", "principal-m");
        // The phone deployment controls a connected computer, which remains a
        // desktop target but uses the embedded-phone deployment/clock domain.
        request.authority_scope.deployment_mode = DeploymentMode::MobileEmbedded;
        request.authority_scope.control_direction = ControlDirection::ConnectedComputer;
        let handle = bridge
            .open_session(&authority, &policy, &audit, request)
            .unwrap();
        assert_eq!(handle.peer_id.as_str(), "computer-m");
    }
}
