//! Thin WP3 adapter around WP1's shared `PeerBridgePort`.
//!
//! Pairing, transport, remote sessions, remote leases, and endpoint lifecycle
//! remain entirely inside the injected port. This module only supplies WP3
//! authority/policy/audit hooks and orders local fencing before destructive peer
//! operations.

use std::sync::Arc;

use mgo_core::{
    peer_ports::{
        AuthenticateReply, AuthenticateRequest, AuthorizeRemoteReply, AuthorizeRemoteRequest,
        FenceRequest, NegotiateReply, NegotiateRequest, OpenSessionRequest, PairRequest,
        PeerAuditHook, PeerBridgeError, PeerBridgePort, ReconcileRemoteRequest,
        RemotePrincipalMapping, RemotePrincipalRequest, RevokePairingRequest, SessionRequest,
    },
    phase1::{
        audit::FenceTrigger,
        error::{ContractError, ErrorCode},
    },
};

use super::{
    runtime::PeerRuntimeAuthority,
    security::{EndpointPermissionHook, EndpointPolicyAdapter, PeerCredentialAuthenticator},
};

pub struct PeerIntegration<P: PeerBridgePort, E: EndpointPermissionHook, G: PeerAuditHook> {
    port: Arc<P>,
    credentials: Arc<dyn PeerCredentialAuthenticator>,
    policy: Arc<EndpointPolicyAdapter<E>>,
    audit: Arc<G>,
}

impl<P: PeerBridgePort, E: EndpointPermissionHook, G: PeerAuditHook> PeerIntegration<P, E, G> {
    pub fn new(
        port: Arc<P>,
        credentials: Arc<dyn PeerCredentialAuthenticator>,
        policy_hook: Arc<E>,
        pairing_id: mgo_core::phase1::identity::PairingId,
        peer_id: mgo_core::phase1::identity::PeerId,
        audit: Arc<G>,
    ) -> Self {
        Self {
            port,
            credentials,
            policy: Arc::new(EndpointPolicyAdapter::new(policy_hook, pairing_id, peer_id)),
            audit,
        }
    }

    fn check_request(
        &self,
        request: &mgo_core::peer_ports::PeerBridgeRequest,
    ) -> Result<(), PeerBridgeError> {
        // Target identity and scope correlation are already enforced by WP1's
        // operation-specific request validator. Keep this adapter thin and let
        // the injected port own authenticated attribution and remote state.
        mgo_core::peer_ports::validate_peer_request(request)
            .map_err(|error| Self::contract_error(error))
    }

    fn contract_error(error: ContractError) -> PeerBridgeError {
        match ErrorCode::from(error) {
            ErrorCode::InvalidRequest => PeerBridgeError::InvalidRequest,
            ErrorCode::StaleClaim | ErrorCode::StaleSession => PeerBridgeError::StaleSession,
            ErrorCode::StaleFence | ErrorCode::InvalidLease | ErrorCode::LeaseExpired => {
                PeerBridgeError::StaleFence
            }
            ErrorCode::ProtocolVersionMismatch | ErrorCode::ProtocolVersionIncompatible => {
                PeerBridgeError::VersionMismatch
            }
            _ => PeerBridgeError::InvalidRequest,
        }
    }

    pub fn pair(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: PairRequest,
    ) -> Result<mgo_core::phase1::identity::PairingId, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::Pair(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        let pairing_id = self
            .port
            .pair(authority, self.audit.as_ref(), request.clone())?;
        if pairing_id != request.pairing_id {
            return Err(PeerBridgeError::InvalidRequest);
        }
        Ok(pairing_id)
    }

    pub fn authenticate(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::Authenticate(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        let evidence = self
            .credentials
            .authenticate(
                &request.pairing_id,
                &request.peer_id,
                request.proof.expose_to_authenticated_peer(),
                request.presented_at,
            )
            .map_err(|error| match error {
                mgo_core::phase1::error::ErrorCode::PermissionDenied => {
                    PeerBridgeError::Unauthenticated
                }
                mgo_core::phase1::error::ErrorCode::LedgerUnavailable
                | mgo_core::phase1::error::ErrorCode::OwnershipUncertain => {
                    PeerBridgeError::AuthorityUnavailable
                }
                _ => PeerBridgeError::Unauthenticated,
            })?;
        if evidence.pairing_id != request.pairing_id
            || evidence.peer_id != request.peer_id
            || evidence.authenticated_at != request.presented_at
            || evidence.expires_at <= evidence.authenticated_at
        {
            return Err(PeerBridgeError::Unauthenticated);
        }
        let reply = self
            .port
            .authenticate(authority, self.audit.as_ref(), request)?;
        if reply.peer_id != evidence.peer_id
            || reply.authenticated_at != evidence.authenticated_at
            || reply.expires_at != evidence.expires_at
        {
            return Err(PeerBridgeError::Unauthenticated);
        }
        Ok(reply)
    }

    pub fn negotiate(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: NegotiateRequest,
    ) -> Result<NegotiateReply, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::Negotiate(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        let reply = self
            .port
            .negotiate(authority, self.audit.as_ref(), request.clone())?;
        if reply.pairing_id != request.pairing_id
            || reply.peer_id != request.peer_id
            || !request
                .supported_versions
                .contains(&reply.negotiated_version)
        {
            return Err(PeerBridgeError::VersionMismatch);
        }
        Ok(reply)
    }

    pub fn open_session(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: OpenSessionRequest,
    ) -> Result<mgo_core::peer_ports::PeerSessionHandle, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::OpenSession(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        let open_nonce = authority.begin_peer_open(
            request.pairing_id.clone(),
            request.peer_id.clone(),
            request.remote_principal_id.clone(),
            request.requested_generation,
        )?;
        let opened = self.port.open_session(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request.clone(),
        );
        let session = match opened {
            Ok(session) => session,
            Err(error) => {
                authority.cancel_peer_open(open_nonce);
                return Err(error);
            }
        };
        session.validate().map_err(Self::contract_error)?;
        if session.pairing_id != request.pairing_id
            || session.peer_id != request.peer_id
            || session.session_id.as_str() == "pending-open"
            || session.remote_principal_id != request.remote_principal_id
            || session.target_id != request.target_id
            || session.authority_scope != request.authority_scope
            || session.session_generation != request.requested_generation
            || session.claim_epoch != request.requested_claim_epoch
            || session.fence_epoch != request.requested_fence_epoch
        {
            authority.cancel_peer_open(open_nonce);
            return Err(PeerBridgeError::InvalidRequest);
        }
        if let Err(error) = authority.bind_peer_session(session.clone(), Some(open_nonce)) {
            authority.cancel_peer_open(open_nonce);
            return Err(error);
        }
        Ok(session)
    }

    pub fn renew_session(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: SessionRequest,
    ) -> Result<mgo_core::peer_ports::PeerSessionHandle, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::RenewSession(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        let session = self.port.renew_session(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request.clone(),
        )?;
        if session.pairing_id != request.session.pairing_id
            || session.peer_id != request.session.peer_id
            || session.session_id != request.session.session_id
            || session.remote_principal_id != request.session.remote_principal_id
            || session.session_generation != request.session.session_generation
        {
            return Err(PeerBridgeError::InvalidRequest);
        }
        authority.bind_peer_session(session.clone(), None)?;
        Ok(session)
    }

    pub fn fence_session(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: FenceRequest,
    ) -> Result<(), PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::FenceSession(
            request.clone(),
        ))?;
        authority.check_peer_audit(true)?;
        // A direct peer-session fence invalidates the old peer/transport
        // authority; it is not evidence that the target backend failed.
        let local = authority.fence_for_peer(
            &request.session,
            &request.reason,
            FenceTrigger::TransportChanged,
            request.observed_at,
        );
        let remote = self
            .port
            .fence_session(authority, self.audit.as_ref(), request);
        local.and(remote)
    }

    pub fn revoke_pairing(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: RevokePairingRequest,
    ) -> Result<(), PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::RevokePairing(
            request.clone(),
        ))?;
        authority.check_peer_audit(true)?;
        let local = authority.fence_current_peer(
            &request.reason,
            FenceTrigger::PermissionLost,
            request.observed_at,
        );
        let remote = self
            .port
            .revoke_pairing(authority, self.audit.as_ref(), request);
        local.and(remote)
    }

    pub fn close_session(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: SessionRequest,
        at: mgo_core::phase1::identity::TimestampMs,
    ) -> Result<(), PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::CloseSession(
            request.clone(),
        ))?;
        authority.check_peer_audit(true)?;
        let local = authority.fence_peer_if_current(
            &request.session,
            "close-session",
            FenceTrigger::Shutdown,
            at,
        );
        let remote = self
            .port
            .close_session(authority, self.audit.as_ref(), request);
        local.and(remote)
    }

    pub fn map_remote_principal(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::MapRemotePrincipal(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        self.port.map_remote_principal(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request,
        )
    }

    pub fn authorize_remote_request(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::AuthorizeRemoteRequest(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        self.port.authorize_remote_request(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request,
        )
    }

    pub fn reconcile_remote_state(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: ReconcileRemoteRequest,
    ) -> Result<Option<mgo_core::phase1::identity::TimestampMs>, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::ReconcileRemoteState(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        self.port
            .reconcile_remote_state(authority, self.audit.as_ref(), request)
    }

    pub fn issue_remote_lease(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::IssueRemoteLeaseRequest,
    ) -> Result<mgo_core::phase1::target::RemoteLease, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::IssueRemoteLease(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        self.port.issue_remote_lease(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request,
        )
    }

    pub fn renew_remote_lease(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::RenewRemoteLeaseRequest,
    ) -> Result<mgo_core::phase1::target::RemoteLease, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::RenewRemoteLease(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        self.port.renew_remote_lease(
            authority,
            self.policy.as_ref(),
            self.audit.as_ref(),
            request,
        )
    }

    pub fn fence_remote_lease(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::FenceRemoteLease(
            request.clone(),
        ))?;
        authority.check_peer_audit(true)?;
        self.port
            .fence_remote_lease(authority, self.audit.as_ref(), request)
    }

    pub fn revoke_remote_lease(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::RevokeRemoteLease(
            request.clone(),
        ))?;
        authority.check_peer_audit(true)?;
        self.port
            .revoke_remote_lease(authority, self.audit.as_ref(), request)
    }

    pub fn transfer_manifest(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::TransferRequest,
    ) -> Result<mgo_core::phase1::transfer::StagedTransfer, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::TransferManifest(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        self.port
            .transfer_manifest(authority, self.audit.as_ref(), request)
    }

    pub fn authorize_activation(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::ActivationRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::AuthorizeActivation(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        self.port
            .authorize_activation(authority, self.audit.as_ref(), request)
    }

    pub fn commit_activation(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::CommitActivationRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::CommitActivation(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        self.port
            .commit_activation(authority, self.audit.as_ref(), request)
    }

    pub fn get_activation_status(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::ActivationStatusRequest,
    ) -> Result<mgo_core::phase1::transfer::ActivationStatusReply, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::GetActivationStatus(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        let reply =
            self.port
                .get_activation_status(authority, self.audit.as_ref(), request.clone())?;
        if reply.transfer_id != request.transfer_id {
            return Err(PeerBridgeError::InvalidRequest);
        }
        reply.validate().map_err(Self::contract_error)?;
        Ok(reply)
    }

    pub fn mark_destination_ready(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::DestinationReadyRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.check_request(
            &mgo_core::peer_ports::PeerBridgeRequest::MarkDestinationReady(request.clone()),
        )?;
        authority.check_peer_audit(false)?;
        self.port
            .mark_destination_ready(authority, self.audit.as_ref(), request)
    }

    pub fn abort_transfer(
        &self,
        authority: &dyn PeerRuntimeAuthority,
        request: mgo_core::peer_ports::AbortTransferRequest,
    ) -> Result<mgo_core::phase1::transfer::TransferRecord, PeerBridgeError> {
        self.check_request(&mgo_core::peer_ports::PeerBridgeRequest::AbortTransfer(
            request.clone(),
        ))?;
        authority.check_peer_audit(false)?;
        self.port
            .abort_transfer(authority, self.audit.as_ref(), request)
    }
}
