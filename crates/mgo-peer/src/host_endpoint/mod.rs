//! Host-side facade over the sole session state machine. WP3 supplies runtime
//! authority/policy/audit hooks; this module owns no native desktop operation.
use crate::pairing::{Capability, Grants, PairRecord, PeerIdentity};
use crate::session::{CleanupFacts, HandbackState, RemoteSessionStore, SessionId};
use mgo_core::peer_ports::{PeerAuditContext, PeerBridgeError};
use mgo_core::peer_ports::{PeerAuditHook, PeerAuthorityHook, PeerPolicyHook};
use mgo_core::phase1::human::ActorIdentity;
use mgo_core::phase1::identity::TimestampMs;
use mgo_core::phase1::target::{TargetFenceRequest, TargetOperationResult, TargetSession};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopCapability {
    pub id: String,
    pub class: Capability,
    pub supported: bool,
    pub permitted: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityView {
    pub target: String,
    pub capabilities: Vec<DesktopCapability>,
}
impl CapabilityView {
    pub fn filtered(target: &str, available: &[Capability], grants: &Grants) -> Self {
        Self {
            target: target.into(),
            capabilities: available
                .iter()
                .map(|c| DesktopCapability {
                    id: format!("{:?}", c).to_lowercase(),
                    class: *c,
                    supported: true,
                    permitted: grants.allows(*c),
                })
                .filter(|c| c.permitted)
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditAttribution {
    pub phone_actor: String,
    pub phone_app: String,
    pub paired_computer: String,
    pub human: Option<String>,
    pub target: String,
    pub session: String,
    pub fence: u64,
    pub capability: String,
    pub result: String,
    pub delivery: String,
}
pub trait HostAuditSink: Send + Sync {
    fn record_redacted(&self, event: AuditAttribution, result: Option<&TargetOperationResult>);
}
#[derive(Clone, Default)]
pub struct RecordingAudit {
    pub events: Arc<Mutex<Vec<AuditAttribution>>>,
}
impl HostAuditSink for RecordingAudit {
    fn record_redacted(&self, event: AuditAttribution, _result: Option<&TargetOperationResult>) {
        self.events.lock().unwrap().push(event)
    }
}

/// Lifecycle flags only; all durable state lives in RemoteSessionStore.
pub struct HostEndpoint {
    pub sessions: RemoteSessionStore,
    pub capabilities: Vec<Capability>,
    pub audit: Box<dyn HostAuditSink>,
}
impl HostEndpoint {
    pub fn new(capabilities: Vec<Capability>, audit: Box<dyn HostAuditSink>) -> Self {
        Self {
            sessions: RemoteSessionStore::default(),
            capabilities,
            audit,
        }
    }
    pub fn capability_view(
        &self,
        pair: &PairRecord,
        peer: &PeerIdentity,
        target: &str,
        now: u64,
    ) -> CapabilityView {
        let grants = if peer == &pair.computer {
            &pair.computer_to_phone
        } else if peer == &pair.phone {
            &pair.phone_to_computer
        } else {
            return CapabilityView::filtered(target, &self.capabilities, &Grants::deny_all());
        };
        if pair.state != crate::pairing::PairState::Active || now >= pair.expires_at_ms {
            return CapabilityView::filtered(target, &self.capabilities, &Grants::deny_all());
        }
        CapabilityView::filtered(target, &self.capabilities, grants)
    }
    pub fn visible_ownership(&self, session: &SessionId) -> HandbackState {
        self.sessions
            .handback(session)
            .unwrap_or(HandbackState::LocalHuman)
    }
    pub fn human_priority(
        &mut self,
        session: &SessionId,
        generation: u64,
        at: u64,
    ) -> Result<(), crate::session::SessionError> {
        self.sessions
            .human_priority(session, crate::session::Epoch(generation), at)
    }
    pub fn cleanup_and_reobserve(
        &mut self,
        session: &SessionId,
        generation: u64,
        facts: CleanupFacts,
    ) -> Result<(), crate::session::SessionError> {
        self.sessions
            .report_cleanup(session, crate::session::Epoch(generation), facts)?;
        self.sessions
            .report_reobservation(session, crate::session::Epoch(generation))
    }
    pub fn audit(
        &self,
        attribution: AuditAttribution,
        result: Option<&TargetOperationResult>,
    ) -> Result<(), PeerBridgeError> {
        if let Some(result) = result {
            result.validate().map_err(map_contract_error)?;
        }
        self.audit.record_redacted(attribution, result);
        Ok(())
    }
    /// WP1 policy parity seam: remote requests use the same runtime policy hook
    /// as local requests. The hook, not the peer module, makes the native decision.
    pub fn authorize_sensitive(
        &self,
        actor: &ActorIdentity,
        policy: &dyn PeerPolicyHook,
    ) -> Result<(), mgo_core::peer_ports::PeerBridgeError> {
        policy.authorize(
            actor,
            mgo_core::peer_ports::PeerBridgeOperation::AuthorizeRemoteRequest,
        )
    }
    pub fn invoke_authority(
        &self,
        _authority: &dyn PeerAuthorityHook,
        _request: mgo_core::peer_ports::AuthorizeRemoteRequest,
        _actor: &ActorIdentity,
    ) -> Result<mgo_core::peer_ports::AuthorizeRemoteReply, mgo_core::peer_ports::PeerBridgeError>
    {
        Err(mgo_core::peer_ports::PeerBridgeError::AuthorityUnavailable)
    }
    pub fn invoke_audit(
        &self,
        audit: &dyn PeerAuditHook,
        operation: mgo_core::peer_ports::PeerBridgeOperation,
        context: &PeerAuditContext,
        at: TimestampMs,
    ) -> Result<(), PeerBridgeError> {
        context
            .validate_for_operation(operation)
            .map_err(map_contract_error)?;
        audit.record(operation, context, at);
        Ok(())
    }
    /// Validate the frozen target fence transition without performing a native
    /// operation. Emergency-only fences require both policy and capability grants.
    pub fn validate_target_fence(
        &self,
        session: &TargetSession,
        request: &TargetFenceRequest,
    ) -> Result<(), PeerBridgeError> {
        request
            .validate_against_session(session)
            .map_err(map_contract_error)
    }
}

pub(crate) fn map_contract_error(error: mgo_core::phase1::error::ContractError) -> PeerBridgeError {
    use mgo_core::phase1::error::ContractError;
    match error {
        ContractError::StaleClaim | ContractError::StaleSession => PeerBridgeError::StaleSession,
        ContractError::StaleFence | ContractError::ExpiredLease => PeerBridgeError::StaleFence,
        ContractError::ActorMismatch => PeerBridgeError::PermissionDenied,
        ContractError::IncompatibleVersion | ContractError::VersionMismatch => {
            PeerBridgeError::VersionMismatch
        }
        ContractError::MonotonicOverflow => PeerBridgeError::Internal,
        _ => PeerBridgeError::InvalidRequest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::{MockKey, PairingAuthority, VersionWindow};
    use std::collections::BTreeMap;
    #[test]
    fn capability_view_is_default_deny_and_filtered() {
        let mut a = PairingAuthority::default();
        let c = PeerIdentity::new("c", "desktop").unwrap();
        let p = PeerIdentity::new("p", "phone").unwrap();
        let n = a.begin("nonce-0123456789abcdef", 0, 10).unwrap();
        let id = a
            .authenticate(
                &n,
                &c,
                &c,
                p.clone(),
                b"p",
                b"p",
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
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                100,
            )
            .unwrap();
        a.confirm(&id, &c, 2).unwrap();
        a.confirm(&id, &p, 2).unwrap();
        let audit = RecordingAudit::default();
        let host = HostEndpoint::new(
            vec![Capability::Input, Capability::Terminal],
            Box::new(audit.clone()),
        );
        let view = host.capability_view(a.get(&id).unwrap(), &p, "desktop", 3);
        assert!(view.capabilities.is_empty());
        assert_eq!(audit.events.lock().unwrap().len(), 0);
    }
    #[test]
    fn local_and_remote_sensitive_actions_share_policy_denial() {
        struct Deny;
        impl PeerPolicyHook for Deny {
            fn authorize(
                &self,
                _actor: &ActorIdentity,
                _operation: mgo_core::peer_ports::PeerBridgeOperation,
            ) -> Result<(), mgo_core::peer_ports::PeerBridgeError> {
                Err(mgo_core::peer_ports::PeerBridgeError::PolicyDenied)
            }
        }
        let host = HostEndpoint::new(vec![], Box::new(RecordingAudit::default()));
        let actor = ActorIdentity::ai_or_untrusted_same_user(
            mgo_core::phase1::identity::ActorId::new("actor").unwrap(),
        );
        assert_eq!(
            host.authorize_sensitive(&actor, &Deny),
            Err(mgo_core::peer_ports::PeerBridgeError::PolicyDenied)
        );
        assert_eq!(
            Deny.authorize(
                &actor,
                mgo_core::peer_ports::PeerBridgeOperation::AuthorizeRemoteRequest,
            ),
            Err(mgo_core::peer_ports::PeerBridgeError::PolicyDenied)
        );
    }
    #[test]
    fn audit_has_four_way_attribution_without_action_content() {
        let sink = RecordingAudit::default();
        let host = HostEndpoint::new(vec![], Box::new(sink.clone()));
        host.audit(
            AuditAttribution {
                phone_actor: "actor".into(),
                phone_app: "app".into(),
                paired_computer: "computer".into(),
                human: None,
                target: "desktop".into(),
                session: "s".into(),
                fence: 1,
                capability: "input".into(),
                result: "denied".into(),
                delivery: "not_dispatched".into(),
            },
            None,
        )
        .unwrap();
        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].human, None);
        assert!(!format!("{:?}", events[0]).contains("secret"));
    }

    fn local_scope() -> mgo_core::phase1::domain::AuthorityScope {
        let app_id = mgo_core::phase1::identity::AppId::new("mgo-host-app").unwrap();
        mgo_core::phase1::domain::AuthorityScope {
            target_lineage_id: mgo_core::phase1::identity::TargetLineageId::new("lineage-host")
                .unwrap(),
            target_id: mgo_core::phase1::identity::TargetId::new("target-host").unwrap(),
            target_kind: mgo_core::phase1::domain::TargetKind::DesktopApp,
            deployment_mode: mgo_core::phase1::domain::DeploymentMode::DesktopInstallation,
            control_direction: mgo_core::phase1::domain::ControlDirection::LocalDesktop,
            device_id: None,
            app_id: Some(app_id),
            surface_id: None,
            origin_peer_id: None,
            pairing_id: None,
            remote_principal_id: None,
            remote_session_generation: None,
        }
    }

    fn target_result(scope: mgo_core::phase1::domain::AuthorityScope) -> TargetOperationResult {
        use mgo_core::phase1::delivery::{DeliveryDisposition, EffectConfirmation};
        use mgo_core::phase1::identity::{
            ActorId, ClaimEpoch, ClaimId, FenceEpoch, OperationId, SessionId,
        };
        use mgo_core::phase1::result::{OperationOutcome, OperationState, WasDispatched};
        use mgo_core::phase1::version::SchemaVersion;
        TargetOperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            authority_scope: scope,
            session_id: SessionId::new("session-host").unwrap(),
            claim_id: ClaimId::new("claim-host").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            actor_id: ActorId::new("actor-host").unwrap(),
            operation_id: OperationId::new("00000000-0000-0000-0000-000000000010").unwrap(),
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: DeliveryDisposition::DeliveredUnverified,
            lease_invalidated: false,
            error: None,
            evidence: None,
            accepted_at: TimestampMs(10),
            dispatched_at: Some(TimestampMs(11)),
            finished_at: Some(TimestampMs(12)),
            reconciled_at: None,
        }
    }

    #[test]
    fn host_audit_rejects_malformed_full_target_results_before_recording() {
        use mgo_core::phase1::result::WasDispatched;
        let sink = RecordingAudit::default();
        let host = HostEndpoint::new(vec![], Box::new(sink.clone()));
        let attribution = AuditAttribution {
            phone_actor: "actor".into(),
            phone_app: "app".into(),
            paired_computer: "computer".into(),
            human: None,
            target: "desktop".into(),
            session: "s".into(),
            fence: 1,
            capability: "input".into(),
            result: "completed".into(),
            delivery: "delivered_unverified".into(),
        };
        let result = target_result(local_scope());
        host.audit(attribution.clone(), Some(&result)).unwrap();
        let malformed = TargetOperationResult {
            was_dispatched: WasDispatched::Unknown,
            ..result
        };
        assert!(host.audit(attribution, Some(&malformed)).is_err());
        assert_eq!(sink.events.lock().unwrap().len(), 1);
    }

    #[test]
    fn frozen_audit_context_requires_operation_specific_attribution() {
        let host = HostEndpoint::new(vec![], Box::new(RecordingAudit::default()));
        struct Sink;
        impl PeerAuditHook for Sink {
            fn record(
                &self,
                _operation: mgo_core::peer_ports::PeerBridgeOperation,
                _context: &PeerAuditContext,
                _at: TimestampMs,
            ) {
            }
        }
        assert!(
            host.invoke_audit(
                &Sink,
                mgo_core::peer_ports::PeerBridgeOperation::OpenSession,
                &PeerAuditContext::default(),
                TimestampMs(1),
            )
            .is_err()
        );
        assert!(
            host.invoke_audit(
                &Sink,
                mgo_core::peer_ports::PeerBridgeOperation::Pair,
                &PeerAuditContext::default(),
                TimestampMs(1),
            )
            .is_ok()
        );
    }

    #[test]
    fn emergency_only_fence_requires_policy_and_capability_authorization() {
        use mgo_core::phase1::capability::Sha256;
        use mgo_core::phase1::identity::{
            BackendInstanceId, BootId, ClaimEpoch, ClaimId, DaemonInstanceId, FenceEpoch,
            SessionGeneration, SessionId,
        };
        use mgo_core::phase1::target::{
            TargetAction, TargetCapabilitySnapshot, TargetClaimScope, TargetSessionState,
        };
        use mgo_core::phase1::version::{ProtocolVersion, SchemaVersion};
        let scope = local_scope();
        let session_id = SessionId::new("session-fence").unwrap();
        let capabilities = TargetCapabilitySnapshot {
            authority_scope: scope.clone(),
            session_id: session_id.clone(),
            revision: 1,
            allowed_actions: ["emergency_fence".into()].into(),
            evidence_hash: Sha256::from_bytes([31; 32]),
        };
        let session = TargetSession {
            authority_scope: scope.clone(),
            session_id: session_id.clone(),
            session_generation: SessionGeneration::new(1),
            daemon_boot_id: BootId::new("boot-fence").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-fence").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-fence").unwrap(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            state: TargetSessionState::Ready,
            claim: TargetClaimScope {
                authority_scope: scope.clone(),
                claim_id: ClaimId::new("claim-fence").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                fence_epoch: FenceEpoch::new(1),
                device_id: None,
            },
            actor_id: mgo_core::phase1::identity::ActorId::new("actor-fence").unwrap(),
            capabilities,
            policy: mgo_core::phase1::target::TargetPolicySnapshot {
                authority_scope: scope.clone(),
                revision: 1,
                allowed_actions: [TargetAction::EmergencyFence].into(),
                human_confirmation_required: true,
            },
            local_lease: None,
            remote_lease: None,
        };
        let request = TargetFenceRequest {
            authority_scope: scope,
            session_id,
            daemon_boot_id: session.daemon_boot_id.clone(),
            daemon_instance_id: session.daemon_instance_id.clone(),
            backend_instance_id: session.backend_instance_id.clone(),
            protocol_version: session.protocol_version,
            schema_version: session.schema_version,
            fence_epoch: FenceEpoch::new(2),
            emergency_only: true,
            requested_at: TimestampMs(10),
        };
        let host = HostEndpoint::new(vec![], Box::new(RecordingAudit::default()));
        host.validate_target_fence(&session, &request).unwrap();
        let policy_denied = TargetSession {
            policy: mgo_core::phase1::target::TargetPolicySnapshot {
                allowed_actions: [TargetAction::Observe].into(),
                ..session.policy.clone()
            },
            ..session.clone()
        };
        assert!(
            host.validate_target_fence(&policy_denied, &request)
                .is_err()
        );
        let capability_denied = TargetSession {
            capabilities: TargetCapabilitySnapshot {
                allowed_actions: ["observe".into()].into(),
                ..session.capabilities.clone()
            },
            ..session
        };
        assert!(
            host.validate_target_fence(&capability_denied, &request)
                .is_err()
        );
    }
}
