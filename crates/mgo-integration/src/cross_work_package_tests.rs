use std::sync::Mutex;

use mgo_core::phase1::{
    capability::{EvidenceKind, EvidenceReference, Sha256},
    identity::{
        BootId, CorrelationId, DeviceId, FenceEpoch, MonotonicMillis, RequestId, SessionId,
        TimestampMs,
    },
    version::ProtocolVersion,
};
use mgo_harness::{
    CliAdapter, CommonClient, McpAdapter, ScriptAdapter, SdkClient, SkillAdapter, envelope,
};
use mgo_observation::{
    ObservationScope, ObservationSource, ObservationStamp, StateObservation, StateObservationBuffer,
};
use mgo_phone_runtime::{LocalTarget, PhoneResidentAuthority, run_contract_checks};
use mgo_protocol::phase1::{
    ClientRequest, DiscoveryReply, ProtocolEnvelope, ResponseBody, ResponseData, ServerResponse,
};

struct RecordingClient {
    seen: Mutex<Vec<ProtocolEnvelope<ClientRequest>>>,
}

impl CommonClient for RecordingClient {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, mgo_harness::AdapterError> {
        self.seen.lock().unwrap().push(request.clone());
        Ok(ServerResponse {
            version: request.version,
            request_id: request.request_id.clone(),
            correlation_id: request.correlation_id.clone(),
            body: ResponseBody::Ok {
                data: ResponseData::Targets {
                    discovery: DiscoveryReply {
                        observed_at: TimestampMs(20),
                        targets: Vec::new(),
                    },
                },
            },
        })
    }
}

impl CommonClient for &RecordingClient {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, mgo_harness::AdapterError> {
        RecordingClient::invoke(self, request)
    }
}

#[test]
fn wp2_conformance_and_wp5_adapters_use_the_frozen_protocol_envelope() {
    let report = mgo_conformance::Harness::default()
        .run_suite()
        .expect("WP2 mock conformance suite");
    assert!(report.mock_only);
    assert_eq!(report.passed_check_count, report.checks.len());
    assert!(report.scenario_check_count > 0);

    let payload = ClientRequest::DiscoverTargets {
        request: mgo_protocol::phase1::DiscoveryRequest {
            actor: mgo_core::phase1::human::ActorIdentity::ai_or_untrusted_same_user(
                mgo_core::phase1::identity::ActorId::new("integration-actor").unwrap(),
            ),
            include_unavailable: false,
            limit: 8,
        },
    };
    let request = envelope(
        RequestId::new("integration-request").unwrap(),
        CorrelationId::new("integration-correlation").unwrap(),
        payload,
        ProtocolVersion::CURRENT,
    );
    let client = RecordingClient {
        seen: Mutex::new(Vec::new()),
    };

    let mcp = McpAdapter(&client).call_tool(&request).unwrap();
    assert!(matches!(mcp.body, ResponseBody::Ok { .. }));
    assert!(mgo_harness::discovery_reply(&mcp).is_some());
    let cli = CliAdapter(&client).execute(&request);
    assert_eq!(cli.exit_code, 0);
    assert_eq!(
        ScriptAdapter(&client).call(&request).unwrap().request_id,
        request.request_id
    );
    assert_eq!(
        SdkClient(&client).call(&request).unwrap().correlation_id,
        request.correlation_id
    );
    assert_eq!(
        SkillAdapter(&client)
            .run_step(&request, ProtocolVersion::CURRENT)
            .unwrap()
            .version,
        ProtocolVersion::CURRENT
    );
    let seen = client.seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert!(seen.iter().all(|forwarded| forwarded == &request));
}

#[test]
fn wp4_phone_authority_and_wp4b_peer_bridge_keep_distinct_ownership() {
    let checks = run_contract_checks();
    assert!(!checks.is_empty());
    assert!(checks.iter().all(|check| check.passed), "{checks:#?}");

    fn assert_frozen_peer_port<T: mgo_core::peer_ports::PeerBridgePort>() {}
    assert_frozen_peer_port::<mgo_peer::session::port::PeerBridge>();
    assert_frozen_peer_port::<mgo_peer::session::port::MobilePeerBridge>();

    let auth = mgo_phone_runtime::host_app::MockLocalIpcAuthenticator::new("install-1");
    let actor = mgo_phone_runtime::host_app::LocalIpcAuthenticator::authenticate_app_caller(
        &auth,
        "app-1",
        "install-1",
        "automation-1",
    )
    .unwrap();
    let target = LocalTarget {
        target_id: "phone-app-target".into(),
        surface_id: "surface-main".into(),
        discovery_revision: 1,
    };
    let mut authority = PhoneResidentAuthority::new(vec![target]);
    let session_id = authority
        .open_session("phone-app-target", actor, MonotonicMillis(5_000))
        .unwrap();
    let session = authority.session("phone-app-target").unwrap();
    assert_eq!(session.session_id, session_id);
    assert_eq!(session.fence_epoch, 1);
    assert!(authority.claim("phone-app-target").is_some());
    assert!(authority.lease("phone-app-target").is_some());
}

#[test]
fn wp10_observation_buffer_uses_frozen_clock_and_fence_types() {
    let scope = ObservationScope {
        authority_scope: "connected-phone-authority".into(),
        target_id: "target-observation".into(),
        device_id: DeviceId::new("device-observation").unwrap(),
        session_id: SessionId::new("session-observation").unwrap(),
        fence_epoch: FenceEpoch::new(2),
    };
    let observed_at = TimestampMs(100);
    let evidence = EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new("evidence-observation").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "wp100-integration-test".into(),
        source_version: "1".into(),
        observed_at,
        hash: Sha256::from_bytes([9; 32]),
        interpretation: "deterministic mock observation".into(),
    };
    let observation = StateObservation {
        scope: scope.clone(),
        stream_id: "semantic-state".into(),
        generation: 1,
        stamp: ObservationStamp {
            capture_clock_id: BootId::new("mock-boot").unwrap(),
            captured_at: MonotonicMillis(100),
            observed_at,
            generation: 1,
            transform_generation: None,
            discontinuity: false,
        },
        fresh_until: TimestampMs(200),
        state: ObservationSource::Mock,
        evidence,
    };
    let mut buffer = StateObservationBuffer::default();
    buffer
        .record(observation.clone(), TimestampMs(150))
        .unwrap();
    assert_eq!(
        buffer
            .get(&scope, "semantic-state", TimestampMs(150))
            .unwrap(),
        &observation
    );
    let stale_generation = StateObservation {
        generation: 1,
        ..observation
    };
    assert!(buffer.record(stale_generation, TimestampMs(151)).is_err());
}
