use std::{sync::Arc, time::Duration};

use mgo_backend_android::{
    AndroidConnectRequest, MockAndroidTransport, MockFailure, TransportKind,
    transport::ANDROID_PROTOCOL_VERSION,
};
use mgo_backend_harmonyos::MockHarmonyTransport;
use mgo_backend_ios::{IosAdapter, IosVersionWindow, MockIosAdapter, PairingRequest, SecretString};
use mgo_core::phase1::{
    action::ActionEnvelope,
    domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
    error::ErrorCode,
    human::{EmergencyFenceDecision, HumanGrantState},
    identity::{
        BackendInstanceId, BootId, ClaimEpoch, DeviceId, FenceEpoch, MonotonicMillis, TargetId,
        TargetLineageId, TimestampMs,
    },
    session::DeviceSession,
    version::ProtocolVersion,
};
use serde_json::{Value, json};

use super::tests::{
    AllowClaimAuth, MemoryAudit, MemoryJournal, MemoryStorage, MockRemotePrincipals, MockVerifier,
    OP_1, OP_2, OP_3, TestDispatcher, TestRuntime, accepted_grant, context, empty_request,
};
use super::*;
use crate::host_runtime::{
    android::{ANDROID_IO_TIMEOUT, AndroidInputAdapter},
    audit::AuditService,
    claim::{ClaimAuthorityConfig, HostClaimAuthority},
    harmonyos::HarmonyOsInputAdapter,
    ios::{IOS_IO_TIMEOUT, IosInputAdapter},
    runtime::{InputAdapter, RuntimeConfig},
};

const ANDROID_DEVICE: &str = "android-mock-1";
const IOS_DEVICE: &str = "ios-mock-1";
const HARMONYOS_DEVICE: &str = "mock-harmony-1";

struct PlatformFixture<A: InputAdapter> {
    runtime: Arc<TestRuntime>,
    dispatcher: TestDispatcher,
    storage: Arc<MemoryStorage>,
    adapter: Arc<A>,
}

impl<A: InputAdapter + 'static> PlatformFixture<A> {
    fn new(device_id: &str, adapter: Arc<A>) -> Self {
        Self::with_storage(device_id, adapter, Arc::new(MemoryStorage::new()))
    }

    fn with_storage(device_id: &str, adapter: Arc<A>, storage: Arc<MemoryStorage>) -> Self {
        let authority = Arc::new(HostClaimAuthority::new(
            storage.clone(),
            Arc::new(AllowClaimAuth),
            ClaimAuthorityConfig::default(),
        ));
        let audit = Arc::new(MemoryAudit::new());
        let journal = Arc::new(MemoryJournal::default());
        let audit_service = Arc::new(AuditService::new(audit, journal));
        let runtime = Arc::new(
            SessionRuntime::new(
                RuntimeConfig {
                    authority_scope: platform_scope(device_id),
                    daemon_boot_id: BootId::new("boot-1").unwrap(),
                    backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
                    protocol_version: ProtocolVersion::CURRENT,
                },
                authority,
                audit_service,
                adapter.clone(),
                Arc::new(MockVerifier::default()),
                Arc::new(MockRemotePrincipals),
            )
            .unwrap(),
        );
        Self {
            dispatcher: PhoneApiDispatcher::new(runtime.clone()),
            runtime,
            storage,
            adapter,
        }
    }
}

fn platform_scope(device_id: &str) -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-1").unwrap(),
        target_id: TargetId::new("target-1").unwrap(),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(DeviceId::new(device_id).unwrap()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn platform_claim(
    device_id: &str,
    session_id: &str,
    claim_id: &str,
    generation: u64,
    fence: u64,
) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "claim_open",
        "request": {
            "device_id": device_id,
            "session_id": session_id,
            "claim_id": claim_id,
            "actor_id": "actor-1",
            "daemon_instance_id": "daemon-1",
            "os_user_id": "os-user-1",
            "os_session_id": "login-1",
            "transport_generation": generation,
            "fence_epoch": fence,
            "session_generation": generation,
            "capability_revision": generation,
            "backend_exclusivity": {
                "evidence_id": "evidence-1",
                "kind": "mock_contract",
                "source": "phone-api-platform-test",
                "source_version": "1",
                "observed_at_ms": 1_000,
                "hash": "0".repeat(64),
                "interpretation": "deterministic fake backend exclusivity"
            }
        }
    })
}

fn platform_action(session: &DeviceSession, operation_id: &str, key: &str) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "submit_ai",
        "request": {
            "operation_id": operation_id,
            "device_id": session.device_id.as_str(),
            "authority_scope": {
                "target_lineage_id": "lineage-1",
                "target_id": "target-1",
                "target_kind": "connected_phone",
                "deployment_mode": "desktop_installation",
                "control_direction": "connected_phone",
                "device_id": session.device_id.as_str(),
                "app_id": null,
                "surface_id": null,
                "origin_peer_id": null,
                "pairing_id": null,
                "remote_principal_id": null,
                "remote_session_generation": null
            },
            "target_id": "target-1",
            "surface_id": null,
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get(),
            "fence_epoch": session.fence_epoch.get(),
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "action": {"action": "tap", "params": {"x": 3, "y": 4}},
            "preconditions": [{"predicate": {"predicate": "target_available"}}],
            "wait_predicate": null,
            "postconditions": [{"predicate": {"predicate": "target_available"}}],
            "held_inputs": [],
            "deadline": {"clock_id": session.daemon_boot_id.as_str(), "millis": 600},
            "timeout_ms": 500,
            "idempotency_key": key,
            "request_id": "request-1",
            "correlation_id": "correlation-1",
            "cancellation_token": null
        }
    })
}

fn platform_takeover(session: &DeviceSession) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "human_takeover",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "credential": {
                "credential_id": "credential-1",
                "issuer": "mock-broker",
                "subject_actor_id": "human-1",
                "nonce": "nonce-0123456789",
                "device_id": session.device_id.as_str(),
                "session_id": session.session_id.as_str(),
                "claim_id": session.claim_id.as_str(),
                "claim_epoch": session.claim_epoch.get(),
                "os_user_id": "os-user-1",
                "os_session_id": "login-1",
                "issued_at_ms": 1_000,
                "expires_at_ms": 10_000,
                "scope": {"allowed_actions": ["tap"]},
                "proof": {"kind": "os_attestation", "method": "mock", "attestation": "secret-proof"}
            }
        }
    })
}

fn platform_human_action(
    session: &DeviceSession,
    grant: &mgo_core::phase1::human::HumanActionGrant,
) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "submit_human",
        "request": {
            "operation_id": OP_2,
            "idempotency_key": "human-key-1",
            "grant_id": grant.grant_id.as_str(),
            "device_id": session.device_id.as_str(),
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get(),
            "expected_fence_epoch": grant.fence_epoch.get(),
            "action": {"action": "tap", "params": {"x": 5, "y": 6}}
        }
    })
}

fn platform_emergency(session: &DeviceSession) -> Value {
    json!({
        "api_version": PHONE_API_VERSION,
        "op": "emergency_fence",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "device_id": session.device_id.as_str(),
            "session_id": session.session_id.as_str(),
            "claim_id": session.claim_id.as_str(),
            "claim_epoch": session.claim_epoch.get()
        }
    })
}

fn platform_dispatch<A: InputAdapter>(
    fixture: &PlatformFixture<A>,
    request: &Value,
    context: PhoneApiContext,
) -> Result<PhoneApiResponse, PhoneApiError> {
    let bytes = serde_json::to_vec(request).unwrap();
    fixture.dispatcher.dispatch_json(&bytes, context)
}

/// The `claim_open` inputs of one platform session.
struct OpenRequest<'a> {
    device_id: &'a str,
    session_id: &'a str,
    claim_id: &'a str,
    generation: u64,
    fence: u64,
    now: u64,
    at: u64,
}

fn platform_open<A: InputAdapter>(
    fixture: &PlatformFixture<A>,
    open: OpenRequest<'_>,
) -> DeviceSession {
    let OpenRequest {
        device_id,
        session_id,
        claim_id,
        generation,
        fence,
        now,
        at,
    } = open;
    let response = platform_dispatch(
        fixture,
        &platform_claim(device_id, session_id, claim_id, generation, fence),
        context(now, at),
    )
    .unwrap();
    match response.outcome {
        PhoneApiOutcome::ClaimOpened { session } => session,
        _ => panic!("platform claim_open did not return a session"),
    }
}

fn envelope_for(session: &DeviceSession, operation_id: &str, key: &str) -> ActionEnvelope {
    let bytes = serde_json::to_vec(&platform_action(session, operation_id, key)).unwrap();
    let request: PhoneApiRequest = serde_json::from_slice(&bytes).unwrap();
    match request {
        PhoneApiRequest::SubmitAi { request, .. } => (*request)
            .into_envelope(MonotonicMillis(101), TimestampMs(1_001))
            .unwrap(),
        _ => panic!("expected submit_ai request"),
    }
}

fn assert_platform_dispatcher_flow<A: InputAdapter>(fixture: &PlatformFixture<A>, device_id: &str) {
    let session = platform_open(
        fixture,
        OpenRequest {
            device_id,
            session_id: "session-1",
            claim_id: "claim-1",
            generation: 1,
            fence: 1,
            now: 100,
            at: 1_000,
        },
    );
    assert_eq!(session.claim_epoch, ClaimEpoch::new(1));
    assert_eq!(session.fence_epoch, FenceEpoch::new(1));

    let mut stale_session = platform_action(&session, OP_1, "stale-session-key");
    stale_session["request"]["session_id"] = json!("stale-session");
    assert_eq!(
        platform_dispatch(fixture, &stale_session, context(101, 1_001))
            .unwrap_err()
            .code(),
        ErrorCode::StaleSession
    );
    let mut stale_fence = platform_action(&session, OP_1, "stale-fence-key");
    stale_fence["request"]["fence_epoch"] = json!(99);
    assert_eq!(
        platform_dispatch(fixture, &stale_fence, context(101, 1_001))
            .unwrap_err()
            .code(),
        ErrorCode::StaleFence
    );

    let action = platform_action(&session, OP_1, "key-1");
    let first = platform_dispatch(fixture, &action, context(101, 1_001)).unwrap();
    assert!(matches!(
        first.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::Admitted { .. }
        }
    ));
    let duplicate = platform_dispatch(fixture, &action, context(101, 1_001)).unwrap();
    assert!(matches!(
        duplicate.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::DuplicateInProgress { .. }
        }
    ));
    let dispatched = platform_dispatch(
        fixture,
        &empty_request("dispatch_next"),
        context(102, 1_002),
    )
    .unwrap();
    match dispatched.outcome {
        PhoneApiOutcome::Dispatched {
            result: Some(result),
        } => {
            assert_eq!(result.operation_id.as_str(), OP_1);
            assert_eq!(result.actor_id.as_str(), "actor-1");
            assert_eq!(result.fence_epoch, FenceEpoch::new(1));
        }
        _ => panic!("AI action was not dispatched"),
    }
    let terminal = platform_dispatch(fixture, &action, context(102, 1_002)).unwrap();
    assert!(matches!(
        terminal.outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::DuplicateTerminal { .. }
        }
    ));

    let takeover =
        platform_dispatch(fixture, &platform_takeover(&session), context(200, 2_000)).unwrap();
    let grant = accepted_grant(&takeover);
    assert_eq!(grant.fence_epoch, FenceEpoch::new(2));
    assert_eq!(grant.actor_id.as_str(), "human-1");
    let current = fixture.runtime.session().unwrap();
    assert_eq!(current.fence_epoch, FenceEpoch::new(2));

    let human = platform_human_action(&current, &grant);
    let response = platform_dispatch(fixture, &human, context(201, 2_001)).unwrap();
    match response.outcome {
        PhoneApiOutcome::HumanAction { result } => {
            assert_eq!(result.operation_id.as_str(), OP_2);
            assert_eq!(result.actor_id, grant.actor_id);
            assert_eq!(result.fence_epoch, FenceEpoch::new(2));
        }
        _ => panic!("human action was not dispatched"),
    }

    let release = json!({
        "api_version": PHONE_API_VERSION,
        "op": "release_human_grant",
        "request": {"grant_id": grant.grant_id.as_str()}
    });
    let response = platform_dispatch(fixture, &release, context(202, 3_000)).unwrap();
    match response.outcome {
        PhoneApiOutcome::HumanGrantReleased { grant: released } => {
            assert_eq!(released.state, HumanGrantState::Released);
            assert_eq!(released.fence_epoch, FenceEpoch::new(2));
        }
        _ => panic!("human grant was not released"),
    }
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(2)
    );

    // Release revokes only the grant. The same authoritative fence must become
    // usable for AI input again, including on adapters with transient human
    // takeover state.
    let post_release = platform_action(&current, OP_3, "post-release-key");
    assert!(matches!(
        platform_dispatch(fixture, &post_release, context(203, 3_001))
            .unwrap()
            .outcome,
        PhoneApiOutcome::AiAdmission {
            admission: PhoneApiAdmission::Admitted { .. }
        }
    ));
    match platform_dispatch(
        fixture,
        &empty_request("dispatch_next"),
        context(204, 3_002),
    )
    .unwrap()
    .outcome
    {
        PhoneApiOutcome::Dispatched {
            result: Some(result),
        } => {
            assert_eq!(result.operation_id.as_str(), OP_3);
            assert_eq!(result.actor_id.as_str(), "actor-1");
            assert_eq!(result.fence_epoch, FenceEpoch::new(2));
        }
        _ => panic!("post-release AI action was not dispatched"),
    }
    assert_eq!(
        platform_dispatch(fixture, &human, context(205, 3_003))
            .unwrap_err()
            .code(),
        ErrorCode::HumanActionNotAuthorized
    );

    let response =
        platform_dispatch(fixture, &platform_emergency(&current), context(300, 4_000)).unwrap();
    match response.outcome {
        PhoneApiOutcome::EmergencyFence {
            decision:
                EmergencyFenceDecision::Fenced {
                    previous_fence_epoch,
                    fence_epoch,
                    ..
                },
        } => {
            assert_eq!(previous_fence_epoch, FenceEpoch::new(2));
            assert_eq!(fence_epoch, FenceEpoch::new(3));
        }
        _ => panic!("emergency fence did not advance the platform session"),
    }
    assert_eq!(
        fixture.runtime.session().unwrap().fence_epoch,
        FenceEpoch::new(3)
    );
    assert_eq!(
        platform_dispatch(
            fixture,
            &platform_action(
                &session,
                "00000000-0000-4000-8000-000000000003",
                "post-fence"
            ),
            context(301, 4_001),
        )
        .unwrap_err()
        .code(),
        ErrorCode::StaleFence
    );
}

fn android_adapter() -> Arc<AndroidInputAdapter<MockAndroidTransport>> {
    Arc::new(
        AndroidInputAdapter::new(
            Arc::new(MockAndroidTransport::new(MockFailure::None, Duration::ZERO)),
            AndroidConnectRequest {
                device_id: ANDROID_DEVICE.into(),
                transport: TransportKind::Mock,
                endpoint: None,
                expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
            },
            ANDROID_IO_TIMEOUT,
        )
        .unwrap(),
    )
}

fn paired_ios_adapter() -> (Arc<MockIosAdapter>, Arc<IosInputAdapter>) {
    let backend = Arc::new(MockIosAdapter::deterministic());
    let challenge = backend
        .begin_pairing(
            &PairingRequest {
                device_id: IOS_DEVICE.into(),
                pairing_code: SecretString::new("mgo-ios-mock-pair").unwrap(),
                version: IosVersionWindow::default(),
            },
            IOS_IO_TIMEOUT,
        )
        .unwrap();
    backend
        .confirm_pairing(IOS_DEVICE, &challenge.pairing_id, IOS_IO_TIMEOUT)
        .unwrap();
    let adapter = Arc::new(
        IosInputAdapter::new(
            backend.clone(),
            challenge.pairing_id,
            41,
            IosVersionWindow::default(),
            IOS_IO_TIMEOUT,
        )
        .unwrap(),
    );
    (backend, adapter)
}

fn harmonyos_adapter() -> Arc<HarmonyOsInputAdapter<MockHarmonyTransport>> {
    Arc::new(HarmonyOsInputAdapter::connected_mock().unwrap())
}

#[test]
fn android_dispatcher_uses_transport_without_a_second_authority() {
    let adapter = android_adapter();
    let fixture = PlatformFixture::new(ANDROID_DEVICE, adapter);
    assert_platform_dispatcher_flow(&fixture, ANDROID_DEVICE);
}

#[test]
fn iphone_dispatcher_uses_platform_port_without_ios_runtime() {
    let (_backend, adapter) = paired_ios_adapter();
    let fixture = PlatformFixture::new(IOS_DEVICE, adapter);
    assert_platform_dispatcher_flow(&fixture, IOS_DEVICE);
}

#[test]
fn harmonyos_dispatcher_composes_claim_open_with_fence_binding() {
    let adapter = harmonyos_adapter();
    let fixture = PlatformFixture::new(HARMONYOS_DEVICE, adapter.clone());
    assert_platform_dispatcher_flow(&fixture, HARMONYOS_DEVICE);
    assert_eq!(adapter.fence(), 3);
}

fn assert_fresh_process_recovery<A: InputAdapter + 'static>(
    old_fixture: PlatformFixture<A>,
    device_id: &str,
    new_adapter: Arc<A>,
) {
    // A fresh process binds a new platform adapter. Reusing the previous
    // instance would keep the old device authority alive across the restart.
    assert!(
        !Arc::ptr_eq(&old_fixture.adapter, &new_adapter),
        "fresh-process recovery must not reuse the previous adapter instance"
    );
    let old = platform_open(
        &old_fixture,
        OpenRequest {
            device_id,
            session_id: "session-1",
            claim_id: "claim-1",
            generation: 1,
            fence: 1,
            now: 100,
            at: 1_000,
        },
    );
    let old_envelope = envelope_for(&old, OP_1, "recovery-key-1");
    platform_dispatch(
        &old_fixture,
        &platform_action(&old, OP_1, "recovery-key-1"),
        context(101, 1_001),
    )
    .unwrap();
    platform_dispatch(
        &old_fixture,
        &empty_request("dispatch_next"),
        context(102, 1_002),
    )
    .unwrap();

    let storage = old_fixture.storage.clone();
    drop(old_fixture);
    let recovered = PlatformFixture::with_storage(device_id, new_adapter.clone(), storage);
    let response =
        platform_dispatch(&recovered, &empty_request("recover"), context(200, 2_000)).unwrap();
    assert!(matches!(response.outcome, PhoneApiOutcome::Recovered));
    assert!(recovered.runtime.session().is_none());
    assert_eq!(
        new_adapter
            .dispatch(&old_envelope, TimestampMs(2_000))
            .unwrap_err(),
        ErrorCode::InvalidLease
    );

    let fresh = platform_open(
        &recovered,
        OpenRequest {
            device_id,
            session_id: "session-2",
            claim_id: "claim-2",
            generation: 2,
            fence: 2,
            now: 201,
            at: 2_001,
        },
    );
    assert_eq!(fresh.claim_epoch, ClaimEpoch::new(2));
    assert_ne!(fresh.session_id, old.session_id);
    platform_dispatch(
        &recovered,
        &platform_action(&fresh, OP_2, "recovery-key-2"),
        context(202, 2_002),
    )
    .unwrap();
    let dispatched = platform_dispatch(
        &recovered,
        &empty_request("dispatch_next"),
        context(203, 2_003),
    )
    .unwrap();
    assert!(matches!(
        dispatched.outcome,
        PhoneApiOutcome::Dispatched { result: Some(_) }
    ));
}

#[test]
fn android_fresh_process_recovery_binds_cleanup_only_identity() {
    let fixture = PlatformFixture::new(ANDROID_DEVICE, android_adapter());
    assert_fresh_process_recovery(fixture, ANDROID_DEVICE, android_adapter());
}

#[test]
fn iphone_fresh_process_recovery_binds_cleanup_only_identity() {
    let (_backend, adapter) = paired_ios_adapter();
    let fixture = PlatformFixture::new(IOS_DEVICE, adapter);
    let (_new_backend, new_adapter) = paired_ios_adapter();
    assert_fresh_process_recovery(fixture, IOS_DEVICE, new_adapter);
}

#[test]
fn harmonyos_fresh_process_recovery_uses_durable_binding_and_requires_new_claim() {
    let old_adapter = harmonyos_adapter();
    let fixture = PlatformFixture::new(HARMONYOS_DEVICE, old_adapter);
    let new_adapter = harmonyos_adapter();
    assert_fresh_process_recovery(fixture, HARMONYOS_DEVICE, new_adapter.clone());
    assert_eq!(new_adapter.fence(), 2);
}
