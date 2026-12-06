//! Deterministic regressions for the single desktop authority host.
//!
//! These regressions reuse the item 109 `MockDesktopAuthorityStore`,
//! `DesktopAuthorityRuntime` and `ManualDesktopClock` from `mgo-daemon`. The
//! host adds no second authority: it only binds one platform backend to the
//! one shared runtime.
//!
//! The regressions were written as source only. They were never compiled or
//! executed.

use std::collections::BTreeSet;
use std::sync::Arc;

use mgo_core::phase1::{
    action::ActionPayload,
    audit::FenceTrigger,
    capability::{EvidenceKind, EvidenceReference, Sha256},
    domain::AuthorityScope,
    error::ErrorCode,
    human::ActorIdentity,
    idempotency::{CanonicalRequestHash, OriginalOperationScope},
    identity::{
        ActorId, AppId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId,
        DaemonInstanceId, FenceEpoch, IdempotencyKey, MonotonicMillis, OperationId, RequestId,
        SessionGeneration, SessionId, TargetId, TargetLineageId, TimestampMs, TransportGeneration,
    },
    result::WasDispatched,
    target::{TargetAction, TargetActionEnvelope, TargetSessionState},
    version::{ProtocolVersion, SchemaVersion},
};
use mgo_desktop_runtime::desktop_runtime::{
    NoopDesktopAuditSink,
    mock_store::MockDesktopAuthorityStore,
    model::{
        DesktopActivateCommand, DesktopAuthorityConfig, DesktopAuthorityOutcome,
        DesktopAuthorityStore, DesktopBackendBinding, DesktopConnectRequest, DesktopFenceCommand,
        DesktopInputOutcome, DesktopRequestContext, DesktopReserveCommand,
    },
    runtime::{DesktopClock, ManualDesktopClock},
};

use crate::{DesktopBackendMode, DesktopHost, DesktopPlatform, HostCapabilityStatus};

fn scope_for(suffix: &str) -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new(format!("lineage-desktop-{suffix}")).unwrap(),
        TargetId::new(format!("target-desktop-{suffix}")).unwrap(),
        AppId::new(format!("app-desktop-{suffix}")).unwrap(),
    )
}

fn context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("request-desktop-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("correlation-desktop-{suffix}")).unwrap(),
    }
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new(format!(
            "evidence-desktop-{seed}"
        ))
        .unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-test".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([seed; 32]),
        interpretation: "test-only evidence".into(),
    }
}

fn binding(
    scope: &AuthorityScope,
    session: &str,
    backend: &str,
    transport_generation: u64,
) -> DesktopBackendBinding {
    DesktopBackendBinding {
        authority_scope: scope.clone(),
        session_id: SessionId::new(session).unwrap(),
        daemon_boot_id: BootId::new("boot-desktop-1").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-desktop-1").unwrap(),
        backend_instance_id: BackendInstanceId::new(backend).unwrap(),
        transport_generation: TransportGeneration::new(transport_generation),
        destination_epoch: 0,
    }
}

struct Harness {
    store: Arc<MockDesktopAuthorityStore>,
    clock: Arc<ManualDesktopClock>,
}

impl Harness {
    fn new() -> Self {
        Self {
            store: Arc::new(
                MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap(),
            ),
            clock: Arc::new(ManualDesktopClock::new(
                TimestampMs(1_000),
                MonotonicMillis(10_000),
            )),
        }
    }

    fn host(&self, platform: DesktopPlatform, mode: DesktopBackendMode) -> DesktopHost {
        DesktopHost::new(
            self.store.clone(),
            Arc::new(NoopDesktopAuditSink),
            self.clock.clone(),
            platform,
            mode,
        )
        .unwrap()
    }

    fn live_session_count(&self) -> usize {
        let snapshot = self.store.load().unwrap().expect("a durable snapshot");
        snapshot
            .sessions
            .values()
            .filter(|session| {
                matches!(
                    session.state,
                    TargetSessionState::Open
                        | TargetSessionState::Ready
                        | TargetSessionState::Degraded
                )
            })
            .count()
    }

    fn claim_count(&self) -> usize {
        let snapshot = self.store.load().unwrap().expect("a durable snapshot");
        snapshot.claims.len()
    }
}

fn connect(
    harness: &Harness,
    host: &DesktopHost,
    binding: &DesktopBackendBinding,
    claim_id: &str,
    context_suffix: &str,
) -> Result<DesktopAuthorityOutcome, mgo_desktop_runtime::desktop_runtime::model::DesktopRuntimeError>
{
    host.runtime().connect(DesktopConnectRequest {
        binding: binding.clone(),
        claim_id: ClaimId::new(claim_id).unwrap(),
        actor_id: ActorId::new("actor-desktop-1").unwrap(),
        allowed_actions: BTreeSet::from([
            TargetAction::Observe,
            TargetAction::Act,
            TargetAction::HumanTakeover,
            TargetAction::EmergencyFence,
        ]),
        capability_evidence_hash: Sha256::from_bytes([1; 32]),
        backend_exclusivity: evidence(1),
        requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
        wall_at: harness.clock.wall_at(),
        monotonic_at: harness.clock.monotonic_at(),
        context: context(context_suffix),
    })
}

fn activate(
    harness: &Harness,
    host: &DesktopHost,
    binding: &DesktopBackendBinding,
    claim_id: &str,
    claim_epoch: u64,
    fence_epoch: u64,
    context_suffix: &str,
) {
    let outcome = host
        .runtime()
        .activate(DesktopActivateCommand {
            binding: binding.clone(),
            claim_id: ClaimId::new(claim_id).unwrap(),
            claim_epoch: ClaimEpoch::new(claim_epoch),
            fence_epoch: FenceEpoch::new(fence_epoch),
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: context(context_suffix),
        })
        .unwrap();
    let DesktopAuthorityOutcome::Activated { .. } = outcome else {
        panic!("activation must succeed");
    };
}

fn envelope(
    binding: &DesktopBackendBinding,
    actor: &ActorIdentity,
    claim_id: &str,
    session_generation: SessionGeneration,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    suffix: &str,
) -> TargetActionEnvelope {
    let original_scope = OriginalOperationScope {
        authority: binding.authority_scope.clone(),
        actor_id: actor.actor_id.clone(),
        claim_scope: None,
        claim_id: ClaimId::new(claim_id).unwrap(),
        session_id: binding.session_id.clone(),
        session_generation,
        claim_epoch,
        fence_epoch,
    };
    TargetActionEnvelope {
        authority_scope: binding.authority_scope.clone(),
        session_id: binding.session_id.clone(),
        session_generation,
        claim_id: ClaimId::new(claim_id).unwrap(),
        claim_epoch,
        fence_epoch,
        daemon_boot_id: binding.daemon_boot_id.clone(),
        daemon_instance_id: binding.daemon_instance_id.clone(),
        backend_instance_id: binding.backend_instance_id.clone(),
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        operation_id: OperationId::new(format!("00000000-0000-4000-8000-{suffix}")).unwrap(),
        actor: actor.clone(),
        action: ActionPayload::Tap { x: 1, y: 2 },
        original_scope,
        idempotency_key: IdempotencyKey::new(format!("key-desktop-{suffix}")).unwrap(),
        canonical_hash: CanonicalRequestHash::from_bytes([2; 32]),
        payload_hash: CanonicalRequestHash::from_bytes([3; 32]),
        remote_lease_id: None,
    }
}

#[test]
fn one_desktop_authority_per_lineage_is_shared_by_every_platform() {
    let harness = Harness::new();
    let scope = scope_for("shared");
    let actor = ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-desktop-1").unwrap());

    let linux = harness.host(DesktopPlatform::Linux, DesktopBackendMode::Mock);
    let linux_binding = binding(&scope, "desktop-linux-session-1", "backend-linux-1", 1);
    assert!(matches!(
        connect(&harness, &linux, &linux_binding, "claim-linux-1", "1").unwrap(),
        DesktopAuthorityOutcome::Connected { .. }
    ));
    activate(&harness, &linux, &linux_binding, "claim-linux-1", 1, 1, "1");

    // A second platform on the same lineage and the same store is refused:
    // the shared authority already owns the lineage. There is no second
    // claim, session, lease, fence, idempotency ledger, audit trail or human
    // state machine for the second platform.
    let macos = harness.host(DesktopPlatform::MacOs, DesktopBackendMode::Mock);
    let macos_binding = binding(&scope, "desktop-macos-session-1", "backend-macos-1", 2);
    let error = connect(&harness, &macos, &macos_binding, "claim-macos-1", "2")
        .expect_err("a second platform must not take the lineage while the claim is live");
    assert_eq!(error.error_code(), ErrorCode::OwnershipUncertain);
    assert_eq!(harness.claim_count(), 1);
    assert_eq!(harness.live_session_count(), 1);

    // The single authority keeps working for the platform that owns it.
    let dispatched = envelope(
        &linux_binding,
        &actor,
        "claim-linux-1",
        SessionGeneration::new(1),
        ClaimEpoch::new(1),
        FenceEpoch::new(1),
        "000000000001",
    );
    let outcome = linux
        .runtime()
        .input(DesktopReserveCommand {
            envelope: dispatched,
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: context("3"),
        })
        .unwrap();
    let DesktopInputOutcome::Dispatched { .. } = outcome else {
        panic!("the owning platform must dispatch through the shared authority");
    };
    assert_eq!(
        linux.mock().expect("the mock handle").event_count(),
        1,
        "only the owning platform reaches the host"
    );
    assert_eq!(
        macos.mock().expect("the mock handle").event_count(),
        0,
        "the refused platform never reaches the host"
    );

    // After the owner fences the lineage, the next platform may take it over,
    // and there is still exactly one claim and one live session.
    linux
        .runtime()
        .fence(DesktopFenceCommand {
            binding: linux_binding.clone(),
            expected_fence_epoch: FenceEpoch::new(1),
            next_fence_epoch: FenceEpoch::new(2),
            trigger: FenceTrigger::EmergencyFence,
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: context("4"),
        })
        .unwrap();

    let windows = harness.host(DesktopPlatform::Windows, DesktopBackendMode::Mock);
    let windows_binding = binding(&scope, "desktop-windows-session-1", "backend-windows-1", 3);
    assert!(matches!(
        connect(&harness, &windows, &windows_binding, "claim-windows-1", "5").unwrap(),
        DesktopAuthorityOutcome::Connected { .. }
    ));
    activate(
        &harness,
        &windows,
        &windows_binding,
        "claim-windows-1",
        2,
        3,
        "5",
    );
    assert_eq!(harness.claim_count(), 1);
    assert_eq!(harness.live_session_count(), 1);

    // The fenced platform can no longer dispatch through the shared
    // authority.
    let stale = envelope(
        &linux_binding,
        &actor,
        "claim-linux-1",
        SessionGeneration::new(1),
        ClaimEpoch::new(1),
        FenceEpoch::new(1),
        "000000000002",
    );
    let error = linux
        .runtime()
        .input(DesktopReserveCommand {
            envelope: stale,
            wall_at: harness.clock.wall_at(),
            monotonic_at: harness.clock.monotonic_at(),
            context: context("6"),
        })
        .expect_err("the fenced platform must not be able to dispatch");
    assert_eq!(error.error_code(), ErrorCode::StaleSession);
    assert_eq!(
        linux.mock().expect("the mock handle").event_count(),
        1,
        "the fenced platform must not reach the host again"
    );
}

#[test]
fn every_platform_reports_the_same_capability_vocabulary() {
    let harness = Harness::new();
    for platform in DesktopPlatform::ALL {
        let mock = harness.host(platform, DesktopBackendMode::Mock);
        let rows = mock.capability_rows();
        assert!(
            rows.iter()
                .any(|row| row.status == HostCapabilityStatus::Implemented)
        );
        assert!(
            rows.iter()
                .any(|row| row.status == HostCapabilityStatus::Blocked)
        );
        assert!(!mock.blocked_capabilities().is_empty());
        assert!(
            mock.blocked_capabilities()
                .iter()
                .all(|row| row.fails_closed)
        );
        assert!(rows.iter().all(|row| row.platform == platform));

        // On the native surface no row carries the mock `Implemented` status,
        // and no row is reported as simply verified hardware: the macOS
        // vocabulary distinguishes `NativeImplemented` / `VerifiedOnNamedHost`
        // from `NotRealDeviceVerified`, and Windows/Linux remain unverified.
        let native = harness.host(platform, DesktopBackendMode::Native);
        let native_rows = native.capability_rows();
        assert!(
            native_rows
                .iter()
                .all(|row| row.status != HostCapabilityStatus::Implemented)
        );
        assert!(
            native_rows
                .iter()
                .any(|row| row.status == HostCapabilityStatus::NotRealDeviceVerified)
        );
        assert!(native.mock().is_none());

        // The honesty rule: no Windows or Linux row may claim host
        // verification this project never observed.
        if matches!(platform, DesktopPlatform::Windows | DesktopPlatform::Linux) {
            assert!(
                native_rows
                    .iter()
                    .all(|row| row.status != HostCapabilityStatus::VerifiedOnNamedHost),
                "{platform:?} has no named host, so it must not report VerifiedOnNamedHost"
            );
        }
        // The macOS stage did observe a named host, and its rows say so.
        if platform == DesktopPlatform::MacOs {
            assert!(
                native_rows
                    .iter()
                    .any(|row| row.status == HostCapabilityStatus::VerifiedOnNamedHost),
                "the macOS stage recorded a named-host observation"
            );
        }
    }
}

#[test]
fn native_hosts_fail_closed_for_every_input() {
    let harness = Harness::new();
    for platform in DesktopPlatform::ALL {
        // The macOS, Windows and Linux native backends are real
        // implementations now, and the host in this test cannot be given the
        // injected fakes. Dispatching through one on its own platform would
        // inject a real event into the owner's desktop, so each platform's
        // fail-closed paths are driven deterministically with injected fakes in
        // its own crate. This regression still covers every platform whose
        // native backend is a fail-closed scaffold on this host.
        if cfg!(target_os = "macos") && platform == DesktopPlatform::MacOs {
            continue;
        }
        if cfg!(target_os = "windows") && platform == DesktopPlatform::Windows {
            continue;
        }
        if cfg!(target_os = "linux")
            && platform == DesktopPlatform::Linux
            && (std::env::var_os("DISPLAY").is_some()
                || std::env::var_os("WAYLAND_DISPLAY").is_some())
        {
            continue;
        }
        let scope = scope_for(platform.as_str());
        let host = harness.host(platform, DesktopBackendMode::Native);
        let platform_binding = binding(
            &scope,
            match platform.as_str() {
                "macos" => "desktop-macos-session-1",
                "windows" => "desktop-windows-session-1",
                _ => "desktop-linux-session-1",
            },
            match platform.as_str() {
                "macos" => "backend-macos-1",
                "windows" => "backend-windows-1",
                _ => "backend-linux-1",
            },
            1,
        );
        assert!(matches!(
            connect(&harness, &host, &platform_binding, "claim-native-1", "1").unwrap(),
            DesktopAuthorityOutcome::Connected { .. }
        ));
        activate(
            &harness,
            &host,
            &platform_binding,
            "claim-native-1",
            1,
            1,
            "1",
        );
        let actor =
            ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-desktop-1").unwrap());
        let native_envelope = envelope(
            &platform_binding,
            &actor,
            "claim-native-1",
            SessionGeneration::new(1),
            ClaimEpoch::new(1),
            FenceEpoch::new(1),
            "000000000001",
        );
        let outcome = host
            .runtime()
            .input(DesktopReserveCommand {
                envelope: native_envelope,
                wall_at: harness.clock.wall_at(),
                monotonic_at: harness.clock.monotonic_at(),
                context: context("2"),
            })
            .unwrap();
        let DesktopInputOutcome::Dispatched { record } = outcome else {
            panic!("a platform-blocked rejection is still committed by the shared runtime");
        };
        let terminal = record
            .target_terminal_result
            .as_ref()
            .expect("a committed terminal result");
        assert!(
            matches!(
                terminal.error,
                Some(ErrorCode::UnsupportedCapability | ErrorCode::BackendDisconnected)
            ),
            "the native backend must fail closed without a host session: {:?}",
            terminal.error
        );
        assert_eq!(terminal.was_dispatched, WasDispatched::False);
    }
}

#[test]
fn desktop_api_description_is_honest_for_every_platform() {
    let harness = Harness::new();
    for platform in DesktopPlatform::ALL {
        let host = harness.host(platform, DesktopBackendMode::Mock);
        let description = host.description("memory", false);
        assert_eq!(description.platform, platform.as_str());
        assert_eq!(description.mode, "mock");
        assert_eq!(description.control_direction, "local_desktop");
        assert_eq!(description.api_version, "1");
        assert_eq!(description.store, "memory");
        assert!(!description.store_durable);
        assert!(!description.human_takeover_over_api);
        assert_eq!(
            description.capabilities.len(),
            host.capability_rows().len(),
            "the API must not add or drop capability rows"
        );
        let limitations = description.limitations.join(" ");
        assert!(limitations.contains("in-memory and non-durable"));
        assert!(limitations.contains("No desktop human credential"));
        assert!(limitations.contains("Accessibility-tree"));
        assert!(limitations.contains("Screen capture"));
        for row in &description.capabilities {
            if row.status == "blocked" {
                assert!(
                    row.fails_closed,
                    "a blocked capability must fail closed: {row:?}"
                );
            }
            if platform != DesktopPlatform::MacOs {
                assert_ne!(
                    row.status, "verified_on_named_host",
                    "only macOS may carry named-host evidence"
                );
            }
        }
        let api_verified = description
            .capabilities
            .iter()
            .filter(|row| row.status == "verified_on_named_host")
            .count();
        let matrix_verified = host
            .capability_rows()
            .iter()
            .filter(|row| row.status == HostCapabilityStatus::VerifiedOnNamedHost)
            .count();
        assert_eq!(api_verified, matrix_verified);
    }
}

#[test]
fn desktop_api_dispatches_through_the_host_runtime() {
    use mgo_desktop_runtime::api::{DESKTOP_API_VERSION, DesktopApiDispatcher, DesktopApiServer};
    use mgo_desktop_runtime::desktop_runtime::system::MemoryDesktopAuditSink;
    use serde_json::{Value, json};

    let store = Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
    let clock = Arc::new(ManualDesktopClock::new(
        TimestampMs(1_000),
        MonotonicMillis(10_000),
    ));
    let audit = Arc::new(MemoryDesktopAuditSink::new());
    let host = DesktopHost::new(
        store,
        audit.clone(),
        clock.clone(),
        DesktopPlatform::MacOs,
        DesktopBackendMode::Mock,
    )
    .unwrap();
    let dispatcher = DesktopApiDispatcher::new(host.runtime_arc(), clock, audit);
    let server = DesktopApiServer::new(dispatcher, host.description("memory", false));
    assert!(
        Arc::ptr_eq(&host.runtime_arc(), server.dispatcher().runtime()),
        "the API dispatcher and the host must share one runtime"
    );

    let call = |request: Value| -> Value {
        let reply = server.handle_line(&request.to_string());
        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert!(reply.get("error").is_none(), "unexpected error: {reply}");
        reply["outcome"].clone()
    };
    let binding = json!({
        "authority_scope": {
            "target_lineage_id": "lineage-api-1",
            "target_id": "target-api-1",
            "app_id": "app-api-1"
        },
        "session_id": "desktop-api-session-1",
        "daemon_boot_id": "boot-api-1",
        "daemon_instance_id": "daemon-api-1",
        "backend_instance_id": "backend-api-1",
        "transport_generation": 1
    });
    let connected = call(json!({
        "op": "connect",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-api-connect-1",
        "correlation_id": "corr-api-connect-1",
        "request": {
            "binding": binding,
            "claim_id": "claim-api-1",
            "actor_id": "actor-api-1",
            "allowed_actions": ["observe", "act", "human_takeover", "emergency_fence"],
            "capability_evidence_hash": "22".repeat(32),
            "backend_exclusivity": {
                "evidence_id": "evidence-api-1",
                "kind": "mock_contract",
                "source": "deterministic-test",
                "source_version": "1",
                "observed_at_ms": 1_000,
                "hash": "00".repeat(32),
                "interpretation": "mock backend, not a real device"
            },
            "requested_claim_ttl_ms": 30_000
        }
    }));
    assert_eq!(connected["outcome"], "connected");
    let claim_epoch = connected["claim_epoch"].as_u64().unwrap();
    let session_generation = connected["session_generation"].as_u64().unwrap();
    let fence_epoch = connected["fence_epoch"].as_u64().unwrap();
    let activated = call(json!({
        "op": "activate",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-api-activate-1",
        "correlation_id": "corr-api-activate-1",
        "request": {
            "binding": binding,
            "claim_id": "claim-api-1",
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch
        }
    }));
    assert_eq!(activated["outcome"], "activated");
    let submitted = call(json!({
        "op": "submit",
        "api_version": DESKTOP_API_VERSION,
        "request_id": "req-api-submit-1",
        "correlation_id": "corr-api-submit-1",
        "request": {
            "binding": binding,
            "session_generation": session_generation,
            "claim_id": "claim-api-1",
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch,
            "actor": {"actor_id": "actor-api-1"},
            "action": {"action": "tap", "x": 3, "y": 4},
            "operation_id": "00000000-0000-4000-8000-000000000002",
            "idempotency_key": "key-api-1"
        }
    }));
    assert_eq!(submitted["outcome"], "submitted");
    assert_eq!(submitted["disposition"], "dispatched");
    assert_eq!(host.mock().unwrap().event_count(), 1);
    let snapshot = host.runtime().snapshot().unwrap().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.idempotency.len(), 1);
}
