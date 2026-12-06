use mgo_core::{
    peer_ports::{PeerAuditContext, PeerBridgeOperation},
    phase1::{
        audit::{AuditRecord, HumanConfirmationAttribution, PhoneAppRuntimeEvidence},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        identity::{
            ActorId, AppId, AuditEventId, BootId, CorrelationId, DaemonInstanceId, DeviceId,
            EventSequence, GrantId, PairingId, PeerId, RemotePrincipalId, RequestId,
            SessionGeneration, SessionId, TargetId, TargetLineageId, TimestampMs,
        },
        version::SchemaVersion,
    },
};
use serde_json::Value;

fn direction_d_scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-audit-attribution").unwrap(),
        target_id: TargetId::new("target-desktop-audit").unwrap(),
        target_kind: TargetKind::DesktopApp,
        deployment_mode: DeploymentMode::MobileEmbedded,
        control_direction: ControlDirection::ConnectedComputer,
        device_id: None,
        app_id: Some(AppId::new("desktop-app-distinct").unwrap()),
        surface_id: None,
        origin_peer_id: Some(PeerId::new("peer-computer").unwrap()),
        pairing_id: Some(PairingId::new("pairing-audit").unwrap()),
        remote_principal_id: Some(RemotePrincipalId::new("principal-audit").unwrap()),
        remote_session_generation: Some(SessionGeneration::new(2)),
    }
}

fn phone_evidence() -> PhoneAppRuntimeEvidence {
    PhoneAppRuntimeEvidence {
        phone_app_id: AppId::new("phone-app-runtime").unwrap(),
        device_id: DeviceId::new("phone-device-runtime").unwrap(),
        phone_session_id: SessionId::new("phone-session-runtime").unwrap(),
        phone_session_generation: SessionGeneration::new(3),
        daemon_boot_id: BootId::new("phone-boot-runtime").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("phone-daemon-runtime").unwrap(),
        pairing_id: PairingId::new("pairing-audit").unwrap(),
        paired_computer_peer_id: PeerId::new("computer-attribution").unwrap(),
        observed_at: TimestampMs(1),
    }
}

fn audit_record() -> AuditRecord {
    let vector: Value = serde_json::from_str(include_str!(
        "../../mgo-protocol/test-vectors/phase1/canonical-action.json"
    ))
    .unwrap();
    let mut record: AuditRecord = serde_json::from_value(vector["audit_record"].clone()).unwrap();
    let scope = direction_d_scope();
    record.schema_version = SchemaVersion::AUDIT_V1;
    record.event_id = AuditEventId::new("event-audit-attribution").unwrap();
    record.sequence = EventSequence::new(1);
    record.occurred_at = TimestampMs(2);
    record.device_id = None;
    record.target_id = Some(scope.target_id.clone());
    record.target_lineage_id = Some(scope.target_lineage_id.clone());
    record.authority_scope = Some(scope);
    record.pairing_id = Some(PairingId::new("pairing-audit").unwrap());
    record.origin_peer_id = Some(PeerId::new("peer-computer").unwrap());
    record.remote_principal_id = Some(RemotePrincipalId::new("principal-audit").unwrap());
    record.phone_app_id = Some(AppId::new("phone-app-runtime").unwrap());
    record.paired_computer_peer_id = Some(PeerId::new("computer-attribution").unwrap());
    record.phone_app_runtime_evidence = Some(phone_evidence());
    record.human_confirmation = Some(HumanConfirmationAttribution {
        actor_id: ActorId::new("human-audit").unwrap(),
        grant_id: GrantId::new("grant-audit").unwrap(),
        confirmed_at: TimestampMs(1),
    });
    record
}

#[test]
fn audit_phone_app_identity_comes_from_phone_runtime_evidence_not_desktop_authority() {
    let record = audit_record();
    record.validate().unwrap();
    let scope = record.authority_scope.as_ref().unwrap();
    assert_eq!(
        scope.app_id.as_ref().unwrap().as_str(),
        "desktop-app-distinct"
    );
    assert_eq!(
        record.phone_app_id.as_ref().unwrap().as_str(),
        "phone-app-runtime"
    );
    assert_ne!(record.phone_app_id, scope.app_id);

    let mut missing_evidence = record.clone();
    missing_evidence.phone_app_runtime_evidence = None;
    assert!(missing_evidence.validate().is_err());

    let mut mismatched_app = record.clone();
    mismatched_app
        .phone_app_runtime_evidence
        .as_mut()
        .unwrap()
        .phone_app_id = AppId::new("phone-app-other").unwrap();
    assert!(mismatched_app.validate().is_err());

    let mut future_evidence = record.clone();
    future_evidence
        .phone_app_runtime_evidence
        .as_mut()
        .unwrap()
        .observed_at = TimestampMs(3);
    assert!(future_evidence.validate().is_err());

    let mut wrong_computer = record.clone();
    wrong_computer.paired_computer_peer_id = Some(PeerId::new("computer-other").unwrap());
    assert!(wrong_computer.validate().is_err());

    let mut wrong_pairing = record.clone();
    wrong_pairing.pairing_id = Some(PairingId::new("pairing-other").unwrap());
    assert!(wrong_pairing.validate().is_err());

    let mut zero_generation = record;
    zero_generation
        .phone_app_runtime_evidence
        .as_mut()
        .unwrap()
        .phone_session_generation = SessionGeneration::new(0);
    assert!(zero_generation.validate().is_err());
}

#[test]
fn abort_transfer_audit_requires_phone_app_and_computer_independently() {
    let scope = direction_d_scope();
    let context = PeerAuditContext {
        target_id: Some(scope.target_id.clone()),
        target_lineage_id: Some(scope.target_lineage_id.clone()),
        authority_scope: Some(scope),
        pairing_id: Some(PairingId::new("pairing-audit").unwrap()),
        origin_peer_id: Some(PeerId::new("peer-computer").unwrap()),
        remote_principal_id: Some(RemotePrincipalId::new("principal-audit").unwrap()),
        phone_app_id: Some(AppId::new("phone-app-runtime").unwrap()),
        paired_computer_peer_id: Some(PeerId::new("computer-attribution").unwrap()),
        human_confirmation: Some(HumanConfirmationAttribution {
            actor_id: ActorId::new("human-audit").unwrap(),
            grant_id: GrantId::new("grant-audit").unwrap(),
            confirmed_at: TimestampMs(1),
        }),
        request_id: Some(RequestId::new("request-abort-audit").unwrap()),
        correlation_id: Some(CorrelationId::new("correlation-abort-audit").unwrap()),
    };
    context
        .validate_for_operation(PeerBridgeOperation::AbortTransfer)
        .unwrap();

    let mut missing_phone = context.clone();
    missing_phone.phone_app_id = None;
    assert!(
        missing_phone
            .validate_for_operation(PeerBridgeOperation::AbortTransfer)
            .is_err()
    );

    let mut missing_computer = context.clone();
    missing_computer.paired_computer_peer_id = None;
    assert!(
        missing_computer
            .validate_for_operation(PeerBridgeOperation::AbortTransfer)
            .is_err()
    );

    let mut missing_human = context;
    missing_human.human_confirmation = None;
    assert!(
        missing_human
            .validate_for_operation(PeerBridgeOperation::AbortTransfer)
            .is_err()
    );
}
