//! Deterministic regressions for the desktop API.
//!
//! These tests use the real `DesktopAuthorityRuntime` over the deterministic
//! mock store and a recording adapter. They assert that the API is a transport
//! and mapping layer only: one runtime, one adapter dispatch, one claim, one
//! idempotency record, and one audit transition per authority change.

use std::sync::{Arc, Mutex};

use mgo_core::phase1::{
    action::{DispatchAcceptance, DispatchReceipt},
    delivery::{DeliveryDisposition, EffectConfirmation},
    error::ErrorCode,
    human::{ActorClass, ActorIdentity},
    identity::{
        ActorId, BackendInstanceId, BootId, DaemonInstanceId, FenceEpoch, MonotonicMillis,
        OsSessionId, OsUserId, SessionId, TimestampMs, TransportGeneration,
    },
    result::{OperationOutcome, OperationState, WasDispatched},
    target::{TargetActionEnvelope, TargetOperationResult},
    version::SchemaVersion,
};
use serde_json::{Value, json};

use super::{
    DESKTOP_API_VERSION, DESKTOP_LIMITATIONS, DesktopApiDispatcher, DesktopApiServer,
    DesktopCapabilityRow, DesktopHostDescription,
};
use crate::desktop_runtime::{
    mock_store::MockDesktopAuthorityStore,
    model::{
        DesktopAdapterDispatch, DesktopAuthorityConfig, DesktopBackendBinding,
        DesktopHumanTakeoverCommand, DesktopInputAdapter, DesktopRequestContext,
    },
    runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock},
    system::MemoryDesktopAuditSink,
};

#[derive(Default)]
struct RecordingAdapter {
    calls: Mutex<usize>,
    cancellations: Mutex<usize>,
}

impl DesktopInputAdapter for RecordingAdapter {
    fn dispatch(
        &self,
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> Result<DesktopAdapterDispatch, ErrorCode> {
        *self.calls.lock().unwrap() += 1;
        Ok(DesktopAdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: dispatched_at,
                accepted_at: Some(accepted_at),
                evidence: None,
            },
            result: TargetOperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                authority_scope: envelope.authority_scope.clone(),
                session_id: envelope.session_id.clone(),
                claim_id: envelope.claim_id.clone(),
                claim_epoch: envelope.claim_epoch,
                fence_epoch: envelope.fence_epoch,
                actor_id: envelope.actor.actor_id.clone(),
                operation_id: envelope.operation_id.clone(),
                state: OperationState::Completed,
                outcome: OperationOutcome::Completed,
                was_dispatched: WasDispatched::True,
                effect_confirmation: EffectConfirmation::Unsupported,
                delivery_disposition: DeliveryDisposition::DeliveredUnverified,
                lease_invalidated: false,
                error: None,
                evidence: None,
                accepted_at,
                dispatched_at: Some(dispatched_at),
                finished_at: Some(dispatched_at),
                reconciled_at: None,
            },
        })
    }

    fn cancel_and_confirm(
        &self,
        _binding: &DesktopBackendBinding,
        _fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        *self.cancellations.lock().unwrap() += 1;
        Ok(())
    }
}

struct Fixture {
    runtime: Arc<DesktopAuthorityRuntime>,
    adapter: Arc<RecordingAdapter>,
    clock: Arc<ManualDesktopClock>,
    audit: Arc<MemoryDesktopAuditSink>,
    server: DesktopApiServer,
    binding: Value,
    claim_epoch: u64,
    session_generation: u64,
    fence_epoch: u64,
}

impl Fixture {
    fn new() -> Self {
        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let adapter = Arc::new(RecordingAdapter::default());
        let audit = Arc::new(MemoryDesktopAuditSink::new());
        let clock = Arc::new(ManualDesktopClock::new(
            TimestampMs(1_000),
            MonotonicMillis(10_000),
        ));
        let runtime = Arc::new(
            DesktopAuthorityRuntime::new(store, audit.clone(), clock.clone())
                .unwrap()
                .with_adapter(adapter.clone()),
        );
        let dispatcher = DesktopApiDispatcher::new(runtime.clone(), clock.clone(), audit.clone());
        let server = DesktopApiServer::new(dispatcher, host_description());
        let binding = binding_json();
        let mut fixture = Self {
            runtime,
            adapter,
            clock,
            audit,
            server,
            binding,
            claim_epoch: 0,
            session_generation: 0,
            fence_epoch: 0,
        };
        let connected = fixture.call(connect_request("claim-1"));
        assert_eq!(connected["outcome"], "connected");
        fixture.claim_epoch = connected["claim_epoch"].as_u64().unwrap();
        fixture.session_generation = connected["session_generation"].as_u64().unwrap();
        fixture.fence_epoch = connected["fence_epoch"].as_u64().unwrap();
        let activated = fixture.call(activate_request(fixture.claim_epoch, fixture.fence_epoch));
        assert_eq!(activated["outcome"], "activated");
        fixture
    }

    fn call(&self, request: Value) -> Value {
        let reply = self.server.handle_line(&request.to_string());
        let reply: Value = serde_json::from_str(&reply).unwrap();
        if let Some(error) = reply.get("error") {
            panic!("unexpected desktop API error: {error}");
        }
        reply["outcome"].clone()
    }

    fn call_error(&self, request: Value) -> Value {
        let reply = self.server.handle_line(&request.to_string());
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert!(
            reply.get("outcome").is_none(),
            "expected an error, got {reply}"
        );
        reply["error"].clone()
    }

    fn submit_request(&self, suffix: &str, fence_epoch: u64) -> Value {
        json!({
            "op": "submit",
            "api_version": DESKTOP_API_VERSION,
            "request_id": format!("req-submit-{suffix}"),
            "correlation_id": format!("corr-submit-{suffix}"),
            "request": {
                "binding": self.binding,
                "session_generation": self.session_generation,
                "claim_id": "claim-1",
                "claim_epoch": self.claim_epoch,
                "fence_epoch": fence_epoch,
                "actor": {"actor_id": "actor-1"},
                "action": {"action": "tap", "x": 10, "y": 20},
                "operation_id": "00000000-0000-4000-8000-000000000001",
                "idempotency_key": "key-1"
            }
        })
    }

    fn adapter_calls(&self) -> usize {
        *self.adapter.calls.lock().unwrap()
    }

    fn cancellations(&self) -> usize {
        *self.adapter.cancellations.lock().unwrap()
    }

    fn audit_high_water(&self) -> u64 {
        self.runtime
            .snapshot()
            .unwrap()
            .expect("store has a snapshot")
            .audit_high_water
    }
}

fn binding_json() -> Value {
    json!({
        "authority_scope": {
            "target_lineage_id": "lineage-1",
            "target_id": "target-1",
            "app_id": "app-1"
        },
        "session_id": "desktop-session-1",
        "daemon_boot_id": "boot-1",
        "daemon_instance_id": "daemon-1",
        "backend_instance_id": "backend-1",
        "transport_generation": 1
    })
}

fn evidence_json() -> Value {
    json!({
        "evidence_id": "evidence-1",
        "kind": "mock_contract",
        "source": "deterministic-test",
        "source_version": "1",
        "observed_at_ms": 1_000,
        "hash": "00".repeat(32),
        "interpretation": "deterministic mock backend, not a real device"
    })
}

fn connect_request(claim_id: &str) -> Value {
    json!({
        "op": "connect",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-connect-1",
        "correlation_id": "corr-connect-1",
        "request": {
            "binding": binding_json(),
            "claim_id": claim_id,
            "actor_id": "actor-1",
            "allowed_actions": ["observe", "act", "human_takeover", "emergency_fence"],
            "capability_evidence_hash": "11".repeat(32),
            "backend_exclusivity": evidence_json(),
            "requested_claim_ttl_ms": 30_000
        }
    })
}

fn activate_request(claim_epoch: u64, fence_epoch: u64) -> Value {
    json!({
        "op": "activate",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-activate-1",
        "correlation_id": "corr-activate-1",
        "request": {
            "binding": binding_json(),
            "claim_id": "claim-1",
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch
        }
    })
}

fn fence_request(trigger: &str) -> Value {
    json!({
        "op": "fence",
        "api_version": DESKTOP_API_VERSION,
        "request_id": format!("req-fence-{trigger}"),
        "correlation_id": format!("corr-fence-{trigger}"),
        "request": {
            "binding": binding_json(),
            "expected_fence_epoch": 1,
            "next_fence_epoch": 2,
            "trigger": trigger
        }
    })
}

fn audit_request(actor_id: &str, limit: u64) -> Value {
    json!({
        "op": "audit_summary",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-audit-1",
        "correlation_id": "corr-audit-1",
        "request": {"actor_id": actor_id, "limit": limit}
    })
}

fn host_description() -> DesktopHostDescription {
    DesktopHostDescription {
        platform: "macos".into(),
        mode: "mock".into(),
        control_direction: "local_desktop".into(),
        api_version: DESKTOP_API_VERSION.into(),
        store: "memory".into(),
        store_durable: false,
        human_takeover_over_api: false,
        capabilities: vec![DesktopCapabilityRow {
            platform: "macos".into(),
            capability: "pointer_input".into(),
            status: "verified_on_named_host".into(),
            required_permissions: vec!["accessibility".into()],
            display_servers: vec![],
            fails_closed: true,
            note: "named-host evidence".into(),
        }],
        limitations: DESKTOP_LIMITATIONS
            .iter()
            .map(|limitation| (*limitation).to_string())
            .collect(),
    }
}

#[test]
fn desktop_api_connects_and_submits_through_the_single_runtime() {
    let fixture = Fixture::new();
    let submitted = fixture.call(fixture.submit_request("1", fixture.fence_epoch));
    assert_eq!(submitted["outcome"], "submitted");
    assert_eq!(submitted["disposition"], "dispatched");
    assert_eq!(fixture.adapter_calls(), 1);
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.idempotency.len(), 1);
    assert!(
        snapshot.audit_high_water >= 3,
        "connect, activate and submit each write an audit record"
    );
}

#[test]
fn two_dispatchers_share_one_runtime_and_one_dispatch() {
    let fixture = Fixture::new();
    let second_dispatcher = DesktopApiDispatcher::new(
        fixture.runtime.clone(),
        fixture.clock.clone(),
        fixture.audit.clone(),
    );
    let second = DesktopApiServer::new(second_dispatcher, host_description());
    let first = fixture.call(fixture.submit_request("1", fixture.fence_epoch));
    let duplicate =
        second.handle_line(&fixture.submit_request("2", fixture.fence_epoch).to_string());
    let duplicate: Value = serde_json::from_str(&duplicate).unwrap();
    assert_eq!(first["disposition"], "dispatched");
    assert_eq!(duplicate["outcome"]["disposition"], "duplicate_terminal");
    assert_eq!(
        duplicate["outcome"]["record"], first["record"],
        "the duplicate must return the same terminal record"
    );
    assert_eq!(fixture.adapter_calls(), 1);
}

#[test]
fn fence_advances_audit_once_and_stales_old_submit() {
    let fixture = Fixture::new();
    let before = fixture.audit_high_water();
    let fenced = fixture.call(fence_request("emergency_fence"));
    assert_eq!(fenced["outcome"], "fenced");
    assert_eq!(fixture.cancellations(), 1);
    let after = fixture.audit_high_water();
    assert_eq!(after, before + 1, "fence writes exactly one audit record");
    let error = fixture.call_error(fixture.submit_request("stale", 1));
    assert!(
        matches!(
            error["code"].as_str(),
            Some("stale_fence" | "stale_session")
        ),
        "a fenced session must reject the old submit: {error}"
    );
    assert_eq!(fixture.adapter_calls(), 0);
    assert_eq!(fixture.audit_high_water(), after);
}

#[test]
fn direct_human_takeover_makes_api_submit_stale() {
    let fixture = Fixture::new();
    let human = ActorIdentity {
        actor_id: ActorId::new("human-1").unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("os-user-1").unwrap()),
        os_session_id: Some(OsSessionId::new("os-session-1").unwrap()),
        harness: None,
    };
    let binding = DesktopBackendBinding {
        authority_scope: mgo_core::phase1::domain::AuthorityScope::local_desktop(
            mgo_core::phase1::identity::TargetLineageId::new("lineage-1").unwrap(),
            mgo_core::phase1::identity::TargetId::new("target-1").unwrap(),
            mgo_core::phase1::identity::AppId::new("app-1").unwrap(),
        ),
        session_id: SessionId::new("desktop-session-1").unwrap(),
        daemon_boot_id: BootId::new("boot-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-1").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-1").unwrap(),
        transport_generation: TransportGeneration::new(1),
        destination_epoch: 0,
    };
    fixture
        .runtime
        .human_takeover(DesktopHumanTakeoverCommand {
            binding,
            actor: human,
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: DesktopRequestContext {
                request_id: mgo_core::phase1::identity::RequestId::new("direct-takeover").unwrap(),
                correlation_id: mgo_core::phase1::identity::CorrelationId::new("direct-takeover")
                    .unwrap(),
            },
        })
        .unwrap();
    let error = fixture.call_error(fixture.submit_request("after-takeover", 1));
    assert!(
        matches!(
            error["code"].as_str(),
            Some("stale_fence" | "stale_session" | "stale_claim")
        ),
        "unexpected error: {error}"
    );
    assert_eq!(fixture.adapter_calls(), 0);
    assert_eq!(fixture.cancellations(), 1);
}

#[test]
fn human_takeover_route_is_explicitly_refused_and_recorded() {
    let fixture = Fixture::new();
    let before = fixture.audit_high_water();
    let error = fixture.call_error(json!({
        "op": "human_takeover",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-takeover-1",
        "correlation_id": "corr-takeover-1",
        "request": {
            "binding": binding_json(),
            "actor": {"actor_id": "actor-1"},
            "credential": {"credential_id": "must-not-be-read"}
        }
    }));
    assert_eq!(error["code"], "human_action_not_authorized");
    assert_eq!(error["reason"], "desktop_human_takeover_not_available");
    assert_eq!(fixture.audit_high_water(), before);
    let summary = fixture.call(audit_request("actor-1", 20));
    assert_eq!(summary["refusals"].as_array().unwrap().len(), 1);
    assert_eq!(summary["refusals"][0]["route"], "human_takeover");
    assert_eq!(
        summary["refusals"][0]["reason"],
        "desktop_human_takeover_not_available"
    );
    let serialized = serde_json::to_string(&summary).unwrap();
    assert!(!serialized.contains("must-not-be-read"));
}

#[test]
fn non_emergency_fence_triggers_are_refused_per_trigger() {
    let fixture = Fixture::new();
    let before = fixture.audit_high_water();
    for trigger in [
        "claim_lost",
        "lease_expired",
        "human_takeover",
        "physical_intervention",
        "session_recovery",
        "backend_failure",
        "transport_changed",
        "permission_lost",
        "shutdown",
    ] {
        let error = fixture.call_error(fence_request(trigger));
        assert_eq!(error["code"], "permission_denied", "trigger {trigger}");
        assert_eq!(
            error["reason"],
            format!("desktop_fence_trigger_{trigger}_not_available"),
            "trigger {trigger}"
        );
    }
    assert_eq!(fixture.audit_high_water(), before);
    assert_eq!(fixture.adapter_calls(), 0);
    assert_eq!(fixture.cancellations(), 0);
    let summary = fixture.call(audit_request("actor-1", 20));
    assert_eq!(summary["refusals"].as_array().unwrap().len(), 9);
}

#[test]
fn caller_clock_and_phone_fields_are_rejected_before_dispatch() {
    let fixture = Fixture::new();
    for (label, mut request) in [
        ("caller wall clock", fixture.submit_request("wall", 1)),
        ("caller monotonic clock", fixture.submit_request("mono", 1)),
        ("phone device id", fixture.submit_request("device", 1)),
    ] {
        match label {
            "caller wall clock" => {
                request["request"]["wall_at"] = json!(1_000);
            }
            "caller monotonic clock" => {
                request["request"]["monotonic_at"] = json!(10_000);
            }
            _ => {
                request["request"]["binding"]["authority_scope"]["device_id"] = json!("device-1");
            }
        }
        let error = fixture.call_error(request);
        assert_eq!(error["code"], "invalid_request", "{label}");
    }
    assert_eq!(fixture.adapter_calls(), 0);
}

#[test]
fn capabilities_states_phase1_limitations() {
    let fixture = Fixture::new();
    let capabilities = fixture.call(json!({
        "op": "capabilities",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-caps-1",
        "correlation_id": "corr-caps-1",
        "request": {}
    }));
    assert_eq!(capabilities["host"]["store"], "memory");
    assert_eq!(capabilities["host"]["store_durable"], false);
    assert_eq!(capabilities["host"]["human_takeover_over_api"], false);
    let limitations = capabilities["host"]["limitations"].as_array().unwrap();
    let joined = limitations
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("in-memory and non-durable"));
    assert!(joined.contains("No desktop human credential"));
    assert!(joined.contains("Accessibility-tree"));
    assert!(joined.contains("Screen capture"));
    let status = fixture.call(json!({
        "op": "status",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-status-1",
        "correlation_id": "corr-status-1",
        "request": {}
    }));
    assert_eq!(status["authority_status"], "available");
    assert_eq!(status["host"]["store_durable"], false);
}

#[test]
fn audit_summary_returns_only_the_actors_records_and_refusals() {
    let fixture = Fixture::new();
    fixture.call(fixture.submit_request("1", fixture.fence_epoch));
    let own = fixture.call(audit_request("actor-1", 20));
    assert!(
        own["records"].as_array().unwrap().len() >= 2,
        "connect and submit are attributed to actor-1: {own}"
    );
    let other = fixture.call(audit_request("actor-2", 20));
    assert_eq!(other["records"].as_array().unwrap().len(), 0);
    assert_eq!(own["truncated"], false);
}

#[test]
fn status_is_available_and_a_second_fence_is_stale() {
    let fixture = Fixture::new();
    fixture.call(fence_request("emergency_fence"));
    let error = fixture.call_error(fence_request("emergency_fence"));
    assert_eq!(error["code"], "stale_fence");
    assert_eq!(fixture.cancellations(), 1);
    assert_eq!(
        fixture.runtime.status(),
        crate::desktop_runtime::model::DesktopAuthorityStatus::Available
    );
}
