//! Deterministic Linux regressions against the shared item 109 authority seam.
//!
//! These regressions reuse `MockDesktopAuthorityStore` and
//! `DesktopAuthorityRuntime` from `mgo-daemon`. They do not duplicate the
//! durable store, the authority state machine or the idempotency ledger: the
//! Linux backend contributes platform I/O only.
//!
//! The regressions were written as source only. They were never compiled or
//! executed.

use std::collections::BTreeSet;
use std::sync::Arc;

use mgo_core::phase1::{
    action::ActionPayload,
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
    result::{OperationOutcome, OperationState, WasDispatched},
    target::{TargetAction, TargetActionEnvelope},
    version::{ProtocolVersion, SchemaVersion},
};
use mgo_daemon::desktop_runtime::{
    NoopDesktopAuditSink,
    mock_store::MockDesktopAuthorityStore,
    model::{
        DesktopActivateCommand, DesktopAuthorityConfig, DesktopAuthorityOutcome,
        DesktopBackendBinding, DesktopInputAdapter, DesktopInputOutcome, DesktopRequestContext,
        DesktopReserveCommand,
    },
    runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock},
};

use crate::{
    adapter::LinuxDesktopInputAdapter,
    capability::{CapabilityStatus, LinuxDisplayServer, LinuxPermission},
    mock::{LinuxRecordedAction, MockLinuxBackend},
    native::NativeLinuxBackend,
    port::LinuxBackendError,
};

fn scope() -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-linux-1").unwrap(),
        TargetId::new("target-linux-1").unwrap(),
        AppId::new("app-linux-1").unwrap(),
    )
}

fn context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("request-linux-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("correlation-linux-{suffix}")).unwrap(),
    }
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new(format!("evidence-linux-{seed}"))
            .unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-test".into(),
        source_version: "1".into(),
        observed_at: TimestampMs(1_000),
        hash: Sha256::from_bytes([seed; 32]),
        interpretation: "test-only evidence".into(),
    }
}

struct Fixture {
    runtime: DesktopAuthorityRuntime,
    store: Arc<MockDesktopAuthorityStore>,
    backend: Arc<MockLinuxBackend>,
    clock: Arc<ManualDesktopClock>,
    binding: DesktopBackendBinding,
    actor: ActorIdentity,
    context: DesktopRequestContext,
    claim_epoch: ClaimEpoch,
    session_generation: SessionGeneration,
}

impl Fixture {
    fn new() -> Self {
        Self::with_backend(Arc::new(MockLinuxBackend::granted_session()))
    }

    fn with_backend(backend: Arc<MockLinuxBackend>) -> Self {
        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let adapter = Arc::new(LinuxDesktopInputAdapter::new(backend.clone()));
        let clock = Arc::new(ManualDesktopClock::new(
            TimestampMs(1_000),
            MonotonicMillis(10_000),
        ));
        let runtime = DesktopAuthorityRuntime::new(
            store.clone(),
            Arc::new(NoopDesktopAuditSink),
            clock.clone(),
        )
        .unwrap()
        .with_adapter(adapter);
        let binding = DesktopBackendBinding {
            authority_scope: scope(),
            session_id: SessionId::new("desktop-linux-session-1").unwrap(),
            daemon_boot_id: BootId::new("boot-linux-1").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-linux-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-linux-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
            destination_epoch: 0,
        };
        let actor =
            ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-linux-1").unwrap());
        let request_context = context("1");
        assert!(matches!(
            runtime.connect(mgo_daemon::desktop_runtime::model::DesktopConnectRequest {
                binding: binding.clone(),
                claim_id: ClaimId::new("claim-linux-1").unwrap(),
                actor_id: actor.actor_id.clone(),
                allowed_actions: BTreeSet::from([
                    TargetAction::Observe,
                    TargetAction::Act,
                    TargetAction::HumanTakeover,
                    TargetAction::EmergencyFence,
                ]),
                capability_evidence_hash: Sha256::from_bytes([1; 32]),
                backend_exclusivity: evidence(1),
                requested_claim_ttl_ms: DesktopAuthorityConfig::DEFAULT.claim_ttl_ms,
                wall_at: clock.wall_at(),
                monotonic_at: clock.monotonic_at(),
                context: request_context.clone(),
            }),
            Ok(DesktopAuthorityOutcome::Connected { .. })
        ));
        let DesktopAuthorityOutcome::Activated {
            claim_epoch,
            session_generation,
            ..
        } = runtime
            .activate(DesktopActivateCommand {
                binding: binding.clone(),
                claim_id: ClaimId::new("claim-linux-1").unwrap(),
                claim_epoch: ClaimEpoch::new(1),
                fence_epoch: FenceEpoch::new(1),
                wall_at: clock.wall_at(),
                monotonic_at: clock.monotonic_at(),
                context: request_context.clone(),
            })
            .unwrap()
        else {
            panic!("connect/activate must succeed");
        };
        Self {
            runtime,
            store,
            backend,
            clock,
            binding,
            actor,
            context: request_context,
            claim_epoch,
            session_generation,
        }
    }

    fn envelope(&self, suffix: &str) -> TargetActionEnvelope {
        let original_scope = OriginalOperationScope {
            authority: self.binding.authority_scope.clone(),
            actor_id: self.actor.actor_id.clone(),
            claim_scope: None,
            claim_id: ClaimId::new("claim-linux-1").unwrap(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_epoch: self.claim_epoch,
            fence_epoch: FenceEpoch::new(1),
        };
        TargetActionEnvelope {
            authority_scope: self.binding.authority_scope.clone(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_id: ClaimId::new("claim-linux-1").unwrap(),
            claim_epoch: self.claim_epoch,
            fence_epoch: FenceEpoch::new(1),
            daemon_boot_id: self.binding.daemon_boot_id.clone(),
            daemon_instance_id: self.binding.daemon_instance_id.clone(),
            backend_instance_id: self.binding.backend_instance_id.clone(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            operation_id: OperationId::new(format!("00000000-0000-4000-8000-{suffix}")).unwrap(),
            actor: self.actor.clone(),
            action: ActionPayload::Tap { x: 1, y: 2 },
            original_scope,
            idempotency_key: IdempotencyKey::new(format!("key-linux-{suffix}")).unwrap(),
            canonical_hash: CanonicalRequestHash::from_bytes([2; 32]),
            payload_hash: CanonicalRequestHash::from_bytes([3; 32]),
            remote_lease_id: None,
        }
    }

    fn input(&self, suffix: &str) -> DesktopInputOutcome {
        self.runtime
            .input(DesktopReserveCommand {
                envelope: self.envelope(suffix),
                wall_at: self.clock.wall_at(),
                monotonic_at: self.clock.monotonic_at(),
                context: self.context.clone(),
            })
            .unwrap()
    }
}

#[test]
fn mock_end_to_end_control_dispatch_uses_the_shared_authority() {
    let fixture = Fixture::new();
    let outcome = fixture.input("000000000001");
    let DesktopInputOutcome::Dispatched { record } = outcome else {
        panic!("the shared authority must dispatch the tap");
    };
    assert_eq!(
        fixture.backend.events(),
        vec![LinuxRecordedAction::Tap { x: 1, y: 2 }]
    );
    assert_eq!(fixture.backend.ambiguous_dispatch_count(), 0);
    let terminal = record
        .target_terminal_result
        .as_ref()
        .expect("a committed terminal result");
    assert_eq!(terminal.state, OperationState::Completed);
    assert_eq!(terminal.outcome, OperationOutcome::Completed);
    assert_eq!(terminal.was_dispatched, WasDispatched::True);
    assert_eq!(terminal.error, None);
    // The desktop target keeps `device_id: None`: the Linux backend never
    // creates a synthetic phone identity.
    let snapshot = fixture.runtime.snapshot().unwrap().unwrap();
    assert_eq!(snapshot.claims.len(), 1);
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(snapshot.idempotency.len(), 1);
    let session = snapshot
        .sessions
        .get(&fixture.binding.session_id)
        .expect("the retained session");
    assert_eq!(session.claim.device_id, None);
}

#[test]
fn denied_x11_authorization_fails_closed_without_a_host_event() {
    let fixture = Fixture::new();
    fixture.backend.deny(LinuxPermission::X11Authorization);
    let DesktopInputOutcome::Dispatched { record } = fixture.input("000000000002") else {
        panic!("a known no-effect rejection is still committed by the shared runtime");
    };
    let terminal = record
        .target_terminal_result
        .as_ref()
        .expect("a committed terminal result");
    assert_eq!(terminal.state, OperationState::Failed);
    assert_eq!(terminal.outcome, OperationOutcome::FailedNoEffect);
    assert_eq!(terminal.was_dispatched, WasDispatched::False);
    assert_eq!(terminal.error, Some(ErrorCode::PermissionDenied));
    assert!(fixture.backend.events().is_empty());
}

#[test]
fn wayland_session_fails_closed_for_every_input() {
    let fixture = Fixture::with_backend(Arc::new(MockLinuxBackend::granted_wayland_session()));
    assert_eq!(
        fixture.backend.display_server(),
        LinuxDisplayServer::Wayland
    );
    let DesktopInputOutcome::Dispatched { record } = fixture.input("000000000002") else {
        panic!("a known no-effect rejection is still committed by the shared runtime");
    };
    let terminal = record
        .target_terminal_result
        .as_ref()
        .expect("a committed terminal result");
    assert_eq!(terminal.state, OperationState::Failed);
    assert_eq!(terminal.outcome, OperationOutcome::FailedNoEffect);
    assert_eq!(terminal.was_dispatched, WasDispatched::False);
    // Wayland has no general input injection path. The backend reports the
    // boundary instead of routing input through a mirror window.
    assert_eq!(terminal.error, Some(ErrorCode::UnsupportedCapability));
    assert!(fixture.backend.events().is_empty());
}

#[test]
fn ambiguous_transport_failure_recovers_without_a_second_dispatch() {
    let fixture = Fixture::new();
    fixture
        .backend
        .fail_next_input(LinuxBackendError::TransportFailure);
    let error = fixture
        .runtime
        .input(DesktopReserveCommand {
            envelope: fixture.envelope("000000000003"),
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: fixture.context.clone(),
        })
        .expect_err("an ambiguous backend failure must not be reported as success");
    assert_eq!(error.error_code(), ErrorCode::OutcomeUnknown);
    assert_eq!(
        fixture.runtime.status(),
        mgo_daemon::desktop_runtime::model::DesktopAuthorityStatus::BackendUncertain
    );
    assert_eq!(fixture.backend.ambiguous_dispatch_count(), 1);
    assert_eq!(fixture.backend.events().len(), 1);

    let recovered = fixture.runtime.recover(context("recover")).unwrap();
    let DesktopAuthorityOutcome::Recovered { report } = recovered else {
        panic!("recovery must report its outcome");
    };
    assert!(report.fenced_sessions.contains(&fixture.binding.session_id));
    assert_eq!(report.unknown_operations.len(), 1);
    assert_eq!(fixture.backend.cancel_requests(), 1);

    // The runtime stays fail-closed while the unknown operation is retained,
    // and no further event reaches the host.
    assert_eq!(
        fixture.runtime.status(),
        mgo_daemon::desktop_runtime::model::DesktopAuthorityStatus::BackendUncertain
    );
    let error = fixture
        .runtime
        .input(DesktopReserveCommand {
            envelope: fixture.envelope("000000000004"),
            wall_at: fixture.clock.wall_at(),
            monotonic_at: fixture.clock.monotonic_at(),
            context: fixture.context.clone(),
        })
        .expect_err("a closed admission must refuse new work");
    assert_eq!(error.error_code(), ErrorCode::OutcomeUnknown);
    assert_eq!(fixture.backend.events().len(), 1);
}

#[test]
fn capability_matrix_distinguishes_implemented_blocked_and_unverified() {
    let matrix = crate::capability::capability_matrix();
    assert!(
        matrix
            .iter()
            .any(|row| row.mock_status == CapabilityStatus::Implemented)
    );
    assert!(
        matrix
            .iter()
            .any(|row| row.mock_status == CapabilityStatus::Blocked)
    );
    assert!(
        matrix
            .iter()
            .any(|row| row.native_status == CapabilityStatus::NotRealDeviceVerified)
    );
    assert!(
        matrix
            .iter()
            .all(|row| row.native_status != CapabilityStatus::Implemented)
    );
    assert!(
        matrix
            .iter()
            .filter(|row| row.mock_status == CapabilityStatus::Blocked)
            .all(|row| row.fails_closed)
    );
    // The exact Linux gate of the input capabilities is named explicitly.
    let pointer = matrix
        .iter()
        .find(|row| row.capability == "pointer_input")
        .expect("pointer_input row");
    assert!(
        pointer
            .required_permissions
            .contains(&LinuxPermission::X11Authorization)
    );
    assert!(
        pointer
            .required_permissions
            .contains(&LinuxPermission::X11InputInjection)
    );
    // The Wayland input injection row is blocked on both surfaces.
    let wayland = matrix
        .iter()
        .find(|row| row.capability == "wayland_input_injection")
        .expect("wayland_input_injection row");
    assert_eq!(wayland.mock_status, CapabilityStatus::Blocked);
    assert_eq!(wayland.native_status, CapabilityStatus::Blocked);
    assert!(wayland.fails_closed);
}

#[test]
fn native_scaffold_fails_closed_for_every_action() {
    let fixture = Fixture::new();
    let adapter = LinuxDesktopInputAdapter::new(Arc::new(NativeLinuxBackend::new()));
    let envelope = fixture.envelope("000000000005");
    let dispatch = adapter
        .dispatch(&envelope, fixture.clock.wall_at(), fixture.clock.wall_at())
        .expect("a platform-blocked rejection is a committed no-effect result");
    assert_eq!(dispatch.result.was_dispatched, WasDispatched::False);
    assert_eq!(
        dispatch.result.error,
        Some(ErrorCode::UnsupportedCapability)
    );
    // A native backend that cannot confirm cancellation leaves the shared
    // runtime uncertain instead of claiming a clean stop.
    assert!(
        adapter
            .cancel_and_confirm(&fixture.binding, FenceEpoch::new(1))
            .is_err()
    );
    assert!(fixture.backend.events().is_empty());
}
