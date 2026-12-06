//! Adapter from the frozen WP1 [`PeerBridgePort`] to phone-local authority,
//! policy, and audit hooks. WP4b owns every peer state machine and transport.
//!
//! Frozen WP1 `crates/mgo-core/src/peer_ports.rs` SHA-256:
//! `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4`.
//! Final WP4b handoff SHA-256:
//! `0e771c583b9de954a2b05bccf00deb2d7ad662e553ff6d52b6ce810e24104651`.
//! WP4b `session/port.rs` SHA-256:
//! `ce0b8318c33332eac8e426e40f7cf9365176ecc2960462a8b909b802967be22d`.
//! WP4b ownership checker SHA-256:
//! `241f1ffc427f677f588e239723813a82585f7eb131f7a2e7ce6e6cda58c7ef66`.
//!
//! The adapter forwards all 21 frozen methods without retaining pairing,
//! transport, remote-session, remote-lease, transfer, or endpoint state. It
//! exposes frozen DTOs and errors directly rather than converting peer outcomes
//! into the phone-local compact [`crate::model::OperationStatus`] projection.
//! Root wiring remains external, and this module deliberately depends only on
//! the shared port, never WP4b internals.

pub use crate::snapshot::{
    WP4B_HANDOFF_SHA256, WP4B_OWNERSHIP_CONTRACT_CHECK_SHA256, WP4B_PORT_SHA256,
};

use std::sync::Mutex;

use mgo_core::{
    peer_ports::{
        AbortTransferRequest, ActivationRequest, ActivationStatusRequest, AuthenticateReply,
        AuthenticateRequest, AuthorizeRemoteReply, AuthorizeRemoteRequest, CommitActivationRequest,
        DestinationReadyRequest, FenceRemoteLeaseRequest, FenceRequest, IssueRemoteLeaseRequest,
        NegotiateReply, NegotiateRequest, OpenSessionRequest, PairRequest, PeerAuditContext,
        PeerAuditHook, PeerAuthorityHook, PeerBridgeError, PeerBridgeOperation, PeerBridgePort,
        PeerPolicyHook, PeerSessionHandle, ReconcileRemoteRequest, RemotePrincipalMapping,
        RemotePrincipalRequest, RenewRemoteLeaseRequest, RevokePairingRequest,
        RevokeRemoteLeaseRequest, SessionRequest, TransferRequest,
    },
    phase1::{
        human::ActorIdentity,
        identity::{PairingId, TimestampMs},
        target::RemoteLease,
        transfer::{ActivationStatusReply, StagedTransfer, TransferRecord},
    },
};

use crate::authority::PhoneResidentAuthority;

/// Constructed by the host runtime; contains no pairing, transport, remote
/// session, remote lease, transfer, or endpoint lifecycle state.
pub struct PeerIntegration<'a, P: PeerBridgePort + ?Sized> {
    pub port: &'a P,
    pub authority: &'a PhoneResidentAuthority,
    pub audit: &'a dyn PeerAuditHook,
}

impl<'a, P: PeerBridgePort + ?Sized> PeerIntegration<'a, P> {
    pub fn new(
        port: &'a P,
        authority: &'a PhoneResidentAuthority,
        audit: &'a dyn PeerAuditHook,
    ) -> Self {
        Self {
            port,
            authority,
            audit,
        }
    }

    pub fn pair(&self, request: PairRequest) -> Result<PairingId, PeerBridgeError> {
        self.port.pair(self, self.audit, request)
    }

    pub fn authenticate(
        &self,
        request: AuthenticateRequest,
    ) -> Result<AuthenticateReply, PeerBridgeError> {
        self.port.authenticate(self, self.audit, request)
    }

    pub fn negotiate(&self, request: NegotiateRequest) -> Result<NegotiateReply, PeerBridgeError> {
        self.port.negotiate(self, self.audit, request)
    }

    pub fn open_session(
        &self,
        request: OpenSessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        self.port
            .open_session(self, &RuntimePeerPolicy, self.audit, request)
    }

    pub fn renew_session(
        &self,
        request: SessionRequest,
    ) -> Result<PeerSessionHandle, PeerBridgeError> {
        self.port
            .renew_session(self, &RuntimePeerPolicy, self.audit, request)
    }

    pub fn fence_session(&self, request: FenceRequest) -> Result<(), PeerBridgeError> {
        self.port.fence_session(self, self.audit, request)
    }

    pub fn revoke_pairing(&self, request: RevokePairingRequest) -> Result<(), PeerBridgeError> {
        self.port.revoke_pairing(self, self.audit, request)
    }

    pub fn close_session(&self, request: SessionRequest) -> Result<(), PeerBridgeError> {
        self.port.close_session(self, self.audit, request)
    }

    pub fn map_remote_principal(
        &self,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        self.port
            .map_remote_principal(self, &RuntimePeerPolicy, self.audit, request)
    }

    pub fn authorize_remote_request(
        &self,
        request: AuthorizeRemoteRequest,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        self.port
            .authorize_remote_request(self, &RuntimePeerPolicy, self.audit, request)
    }

    pub fn reconcile_remote_state(
        &self,
        request: ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        self.port.reconcile_remote_state(self, self.audit, request)
    }

    /// Remote leases remain frozen WP1 DTOs owned and validated by WP4b. This
    /// adapter retains no lease state and the current policy hook fails closed.
    pub fn issue_remote_lease(
        &self,
        request: IssueRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        self.port
            .issue_remote_lease(self, &RuntimePeerPolicy, self.audit, request)
    }

    /// Renewal evidence and strict expiry advancement are validated by WP4b via
    /// the frozen lease contract; no local renewal clock is introduced here.
    pub fn renew_remote_lease(
        &self,
        request: RenewRemoteLeaseRequest,
    ) -> Result<RemoteLease, PeerBridgeError> {
        self.port
            .renew_remote_lease(self, &RuntimePeerPolicy, self.audit, request)
    }

    pub fn fence_remote_lease(
        &self,
        request: FenceRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.port.fence_remote_lease(self, self.audit, request)
    }

    pub fn revoke_remote_lease(
        &self,
        request: RevokeRemoteLeaseRequest,
    ) -> Result<(), PeerBridgeError> {
        self.port.revoke_remote_lease(self, self.audit, request)
    }

    /// Transfer authentication remains runtime/WP4b-owned. This adapter supplies
    /// no authenticator and fabricates neither authentication nor confirmation.
    pub fn transfer_manifest(
        &self,
        request: TransferRequest,
    ) -> Result<StagedTransfer, PeerBridgeError> {
        self.port.transfer_manifest(self, self.audit, request)
    }

    /// `observed_at` is forwarded unchanged and must come from the source-ledger
    /// transition clock domain. The adapter never substitutes a wall clock.
    pub fn authorize_activation(
        &self,
        request: ActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        self.port.authorize_activation(self, self.audit, request)
    }

    /// `observed_at` is forwarded unchanged and must come from the source-ledger
    /// transition clock domain. Durable transfer state remains WP4b-owned.
    pub fn commit_activation(
        &self,
        request: CommitActivationRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        self.port.commit_activation(self, self.audit, request)
    }

    pub fn get_activation_status(
        &self,
        request: ActivationStatusRequest,
    ) -> Result<ActivationStatusReply, PeerBridgeError> {
        self.port.get_activation_status(self, self.audit, request)
    }

    pub fn mark_destination_ready(
        &self,
        request: DestinationReadyRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        self.port.mark_destination_ready(self, self.audit, request)
    }

    pub fn abort_transfer(
        &self,
        request: AbortTransferRequest,
    ) -> Result<TransferRecord, PeerBridgeError> {
        self.port.abort_transfer(self, self.audit, request)
    }
}

impl<P: PeerBridgePort + ?Sized> PeerAuthorityHook for PeerIntegration<'_, P> {
    fn map_remote_principal(
        &self,
        _request: &RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
        // A caller-asserted actor ID is audit-only. Without runtime-attested
        // principal evidence the authority cannot issue a mapping.
        Err(PeerBridgeError::Unauthenticated)
    }

    fn authorize_remote_request(
        &self,
        _request: &AuthorizeRemoteRequest,
        _actor: &ActorIdentity,
    ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
        // The mock integration intentionally grants no remote authority. A
        // production verifier must attest current local claim, pairing,
        // principal mapping, and action policy before returning a reply.
        Err(PeerBridgeError::AuthorityUnavailable)
    }

    fn reconcile_remote_state(
        &self,
        _request: &ReconcileRemoteRequest,
    ) -> Result<Option<TimestampMs>, PeerBridgeError> {
        // No remote state is owned here; absence of local evidence is unknown.
        Err(PeerBridgeError::OutcomeUnknown)
    }
}

pub struct RuntimePeerPolicy;

impl PeerPolicyHook for RuntimePeerPolicy {
    fn authorize(
        &self,
        _actor: &ActorIdentity,
        _operation: PeerBridgeOperation,
    ) -> Result<(), PeerBridgeError> {
        Err(PeerBridgeError::PolicyDenied)
    }
}

/// Redacted local peer audit sink. The frozen context type has no secret-proof
/// or raw-action fields; human confirmation remains an explicit optional
/// attribution and is never synthesized by this sink.
#[derive(Debug, Default)]
pub struct LocalPeerAudit {
    events: Mutex<Vec<(PeerBridgeOperation, PeerAuditContext, TimestampMs)>>,
}

impl LocalPeerAudit {
    pub fn events(&self) -> Vec<(PeerBridgeOperation, PeerAuditContext, TimestampMs)> {
        self.events.lock().expect("peer audit mutex").clone()
    }
}

impl PeerAuditHook for LocalPeerAudit {
    fn record(&self, operation: PeerBridgeOperation, context: &PeerAuditContext, at: TimestampMs) {
        self.events
            .lock()
            .expect("peer audit mutex")
            .push((operation, context.clone(), at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::peer_ports::*;
    use mgo_core::phase1::{
        capability::Sha256,
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        identity::*,
        target::{TargetAction, TargetCapabilitySnapshot, TargetPolicySnapshot},
        version::{ProtocolVersion, SchemaVersion},
    };

    struct RecordingPort {
        operations: Mutex<Vec<PeerBridgeOperation>>,
    }

    impl RecordingPort {
        fn reject<T>(&self, operation: PeerBridgeOperation) -> Result<T, PeerBridgeError> {
            self.operations.lock().unwrap().push(operation);
            Err(PeerBridgeError::PolicyDenied)
        }
    }

    impl PeerBridgePort for RecordingPort {
        fn pair(
            &self,
            _: &dyn PeerAuthorityHook,
            audit: &dyn PeerAuditHook,
            request: PairRequest,
        ) -> Result<PairingId, PeerBridgeError> {
            self.operations
                .lock()
                .unwrap()
                .push(PeerBridgeOperation::Pair);
            let context = PeerAuditContext {
                pairing_id: Some(request.pairing_id.clone()),
                ..PeerAuditContext::default()
            };
            context
                .validate_for_operation(PeerBridgeOperation::Pair)
                .unwrap();
            audit.record(PeerBridgeOperation::Pair, &context, request.requested_at);
            Ok(request.pairing_id)
        }

        fn authenticate(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: AuthenticateRequest,
        ) -> Result<AuthenticateReply, PeerBridgeError> {
            self.reject(PeerBridgeOperation::Authenticate)
        }

        fn negotiate(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: NegotiateRequest,
        ) -> Result<NegotiateReply, PeerBridgeError> {
            self.reject(PeerBridgeOperation::Negotiate)
        }

        fn open_session(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            _: OpenSessionRequest,
        ) -> Result<PeerSessionHandle, PeerBridgeError> {
            self.reject(PeerBridgeOperation::OpenSession)
        }

        fn renew_session(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            _: SessionRequest,
        ) -> Result<PeerSessionHandle, PeerBridgeError> {
            self.reject(PeerBridgeOperation::RenewSession)
        }

        fn fence_session(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: FenceRequest,
        ) -> Result<(), PeerBridgeError> {
            self.reject(PeerBridgeOperation::FenceSession)
        }

        fn revoke_pairing(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: RevokePairingRequest,
        ) -> Result<(), PeerBridgeError> {
            self.reject(PeerBridgeOperation::RevokePairing)
        }

        fn close_session(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: SessionRequest,
        ) -> Result<(), PeerBridgeError> {
            self.reject(PeerBridgeOperation::CloseSession)
        }

        fn map_remote_principal(
            &self,
            authority: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            request: RemotePrincipalRequest,
        ) -> Result<RemotePrincipalMapping, PeerBridgeError> {
            self.operations
                .lock()
                .unwrap()
                .push(PeerBridgeOperation::MapRemotePrincipal);
            authority.map_remote_principal(&request)
        }

        fn authorize_remote_request(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            _: AuthorizeRemoteRequest,
        ) -> Result<AuthorizeRemoteReply, PeerBridgeError> {
            self.reject(PeerBridgeOperation::AuthorizeRemoteRequest)
        }

        fn reconcile_remote_state(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: ReconcileRemoteRequest,
        ) -> Result<Option<TimestampMs>, PeerBridgeError> {
            self.reject(PeerBridgeOperation::ReconcileRemoteState)
        }

        fn issue_remote_lease(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            _: IssueRemoteLeaseRequest,
        ) -> Result<RemoteLease, PeerBridgeError> {
            self.reject(PeerBridgeOperation::IssueRemoteLease)
        }

        fn renew_remote_lease(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerPolicyHook,
            _: &dyn PeerAuditHook,
            _: RenewRemoteLeaseRequest,
        ) -> Result<RemoteLease, PeerBridgeError> {
            self.reject(PeerBridgeOperation::RenewRemoteLease)
        }

        fn fence_remote_lease(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: FenceRemoteLeaseRequest,
        ) -> Result<(), PeerBridgeError> {
            self.reject(PeerBridgeOperation::FenceRemoteLease)
        }

        fn revoke_remote_lease(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: RevokeRemoteLeaseRequest,
        ) -> Result<(), PeerBridgeError> {
            self.reject(PeerBridgeOperation::RevokeRemoteLease)
        }

        fn transfer_manifest(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: TransferRequest,
        ) -> Result<StagedTransfer, PeerBridgeError> {
            self.reject(PeerBridgeOperation::TransferManifest)
        }

        fn authorize_activation(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: ActivationRequest,
        ) -> Result<TransferRecord, PeerBridgeError> {
            self.reject(PeerBridgeOperation::AuthorizeActivation)
        }

        fn commit_activation(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: CommitActivationRequest,
        ) -> Result<TransferRecord, PeerBridgeError> {
            self.reject(PeerBridgeOperation::CommitActivation)
        }

        fn get_activation_status(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: ActivationStatusRequest,
        ) -> Result<ActivationStatusReply, PeerBridgeError> {
            self.reject(PeerBridgeOperation::GetActivationStatus)
        }

        fn mark_destination_ready(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: DestinationReadyRequest,
        ) -> Result<TransferRecord, PeerBridgeError> {
            self.reject(PeerBridgeOperation::MarkDestinationReady)
        }

        fn abort_transfer(
            &self,
            _: &dyn PeerAuthorityHook,
            _: &dyn PeerAuditHook,
            _: AbortTransferRequest,
        ) -> Result<TransferRecord, PeerBridgeError> {
            self.reject(PeerBridgeOperation::AbortTransfer)
        }
    }

    fn session_handle() -> PeerSessionHandle {
        let pairing_id = PairingId::new("pairing").unwrap();
        let peer_id = PeerId::new("peer").unwrap();
        let remote_principal_id = RemotePrincipalId::new("principal").unwrap();
        let target_id = TargetId::new("phone-runtime-target").unwrap();
        let session_id = SessionId::new("session").unwrap();
        let session_generation = SessionGeneration::new(1);
        let authority_scope = AuthorityScope {
            target_lineage_id: TargetLineageId::new("target-lineage").unwrap(),
            target_id: target_id.clone(),
            target_kind: TargetKind::DesktopApp,
            deployment_mode: DeploymentMode::DesktopInstallation,
            control_direction: ControlDirection::LocalDesktop,
            device_id: None,
            app_id: Some(AppId::new("mgo-host-app").unwrap()),
            surface_id: None,
            origin_peer_id: Some(peer_id.clone()),
            pairing_id: Some(pairing_id.clone()),
            remote_principal_id: Some(remote_principal_id.clone()),
            remote_session_generation: Some(session_generation),
        };
        let actions = [
            TargetAction::Observe,
            TargetAction::Act,
            TargetAction::Cancel,
            TargetAction::Transfer,
            TargetAction::HumanTakeover,
            TargetAction::EmergencyFence,
        ];
        let capabilities = TargetCapabilitySnapshot {
            authority_scope: authority_scope.clone(),
            session_id: session_id.clone(),
            revision: 1,
            allowed_actions: actions
                .iter()
                .map(|action| action.capability_name().to_owned())
                .collect(),
            evidence_hash: Sha256::from_bytes([7; 32]),
        };
        let policy = TargetPolicySnapshot {
            authority_scope: authority_scope.clone(),
            revision: 1,
            allowed_actions: actions.into_iter().collect(),
            human_confirmation_required: false,
        };
        let handle = PeerSessionHandle {
            pairing_id,
            peer_id,
            session_id,
            remote_principal_id,
            target_id,
            authority_scope,
            session_generation,
            daemon_boot_id: BootId::new("daemon-boot").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-instance").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-instance").unwrap(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            claim_id: ClaimId::new("claim").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            expires_at: TimestampMs(300_000),
            capabilities,
            policy,
            remote_lease: None,
        };
        handle.validate().unwrap();
        handle
    }

    fn audit_context(handle: &PeerSessionHandle) -> PeerAuditContext {
        PeerAuditContext {
            target_id: Some(handle.target_id.clone()),
            target_lineage_id: Some(handle.authority_scope.target_lineage_id.clone()),
            authority_scope: Some(handle.authority_scope.clone()),
            pairing_id: Some(handle.pairing_id.clone()),
            origin_peer_id: Some(handle.peer_id.clone()),
            remote_principal_id: Some(handle.remote_principal_id.clone()),
            phone_app_id: Some(AppId::new("mgo-phone-app").unwrap()),
            paired_computer_peer_id: Some(PeerId::new("paired-computer").unwrap()),
            human_confirmation: None,
            request_id: Some(RequestId::new("request").unwrap()),
            correlation_id: Some(CorrelationId::new("correlation").unwrap()),
        }
    }

    #[test]
    fn integration_delegates_pair_without_owning_pairing_state() {
        let port = RecordingPort {
            operations: Mutex::new(Vec::new()),
        };
        let authority = PhoneResidentAuthority::new(Vec::new());
        let audit = LocalPeerAudit::default();
        let integration = PeerIntegration::new(&port, &authority, &audit);
        let pairing_id = PairingId::new("pairing").unwrap();
        let local_peer_id = PeerId::new("local-peer").unwrap();
        let reply = integration
            .pair(PairRequest {
                pairing_id: pairing_id.clone(),
                local_peer_id,
                remote_peer_id: PeerId::new("remote-peer").unwrap(),
                requested_at: TimestampMs(1),
                proof: SecretProof::new(vec![1, 2, 3]),
            })
            .unwrap();
        assert_eq!(reply, pairing_id);
        assert_eq!(
            *port.operations.lock().unwrap(),
            vec![PeerBridgeOperation::Pair]
        );
        let events = audit.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, PeerBridgeOperation::Pair);
        assert_eq!(events[0].1.pairing_id, Some(pairing_id));
        assert!(events[0].1.human_confirmation.is_none());
    }

    #[test]
    fn runtime_hooks_fail_closed_without_attestation() {
        let port = RecordingPort {
            operations: Mutex::new(Vec::new()),
        };
        let authority = PhoneResidentAuthority::new(Vec::new());
        let audit = LocalPeerAudit::default();
        let integration = PeerIntegration::new(&port, &authority, &audit);
        let request = RemotePrincipalRequest {
            session: session_handle(),
            asserted_actor_id: ActorId::new("caller-asserted").unwrap(),
        };
        assert_eq!(
            integration.map_remote_principal(request).err(),
            Some(PeerBridgeError::Unauthenticated)
        );
        assert!(
            RuntimePeerPolicy
                .authorize(
                    &ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor").unwrap()),
                    PeerBridgeOperation::OpenSession
                )
                .is_err()
        );
    }

    #[test]
    fn frozen_audit_admission_requires_real_human_confirmation() {
        let context = audit_context(&session_handle());
        assert!(
            context
                .validate_for_operation(PeerBridgeOperation::OpenSession)
                .is_ok()
        );
        assert!(
            context
                .validate_for_operation(PeerBridgeOperation::MapRemotePrincipal)
                .is_err()
        );

        let audit = LocalPeerAudit::default();
        audit.record(PeerBridgeOperation::OpenSession, &context, TimestampMs(1));
        assert_eq!(
            audit.events(),
            vec![(PeerBridgeOperation::OpenSession, context, TimestampMs(1))]
        );
    }
}
