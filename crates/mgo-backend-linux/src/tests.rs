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
use std::sync::{Arc, Mutex};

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
use mgo_desktop_runtime::desktop_runtime::{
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
    capability::{CapabilityStatus, LinuxDisplayServer, LinuxPermission, PermissionState},
    mock::{LinuxRecordedAction, MAX_TEXT_BYTES, MockLinuxBackend},
    native::{
        DisplayGeometry, DisplayPoint, EventInjector, NativeLinuxBackend, PermissionProber,
        VirtualKey, key_for,
    },
    port::{LinuxAction, LinuxBackendError, LinuxDesktopPort},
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
        let runtime =
            DesktopAuthorityRuntime::new(store, Arc::new(NoopDesktopAuditSink), clock.clone())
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
            runtime.connect(
                mgo_desktop_runtime::desktop_runtime::model::DesktopConnectRequest {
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
                }
            ),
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
        mgo_desktop_runtime::desktop_runtime::model::DesktopAuthorityStatus::BackendUncertain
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
        mgo_desktop_runtime::desktop_runtime::model::DesktopAuthorityStatus::BackendUncertain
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
    // The native input path exists in source and is deterministically tested,
    // but no Linux host was available, so no row may claim host verification.
    assert!(
        matrix
            .iter()
            .any(|row| row.native_status == CapabilityStatus::NativeImplemented)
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

#[cfg(not(target_os = "linux"))]
#[test]
fn native_fallback_fails_closed_off_linux() {
    let fixture = Fixture::new();
    let backend = NativeLinuxBackend::new();
    assert_eq!(
        backend.permission_state(LinuxPermission::X11InputInjection),
        PermissionState::NotDetermined
    );
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 1, y: 2 }),
        Err(LinuxBackendError::Unsupported)
    );
    assert_eq!(
        backend.execute(&LinuxAction::Text("hello".to_string())),
        Err(LinuxBackendError::Unsupported)
    );
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(LinuxBackendError::Unsupported)
    );

    let adapter = LinuxDesktopInputAdapter::new(Arc::new(NativeLinuxBackend::new()));
    let envelope = fixture.envelope("000000000005");
    let dispatch = adapter
        .dispatch(&envelope, fixture.clock.wall_at(), fixture.clock.wall_at())
        .expect("an unsupported rejection is a committed no-effect result");
    assert_eq!(dispatch.result.was_dispatched, WasDispatched::False);
    assert_eq!(
        dispatch.result.error,
        Some(ErrorCode::UnsupportedCapability)
    );
    assert!(fixture.backend.events().is_empty());
}

/// The real Linux backend binds X11 at runtime. On a host with no interactive
/// session (the hosted CI runner) it must fail closed without producing an
/// event. This test never runs on a developer host with a live session,
/// because a committed test must never inject into a real desktop.
#[cfg(target_os = "linux")]
#[test]
fn native_linux_backend_fails_closed_without_an_x11_session() {
    if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
        // A live session exists. Do not touch it; the deterministic
        // fake-based regressions below are the authoritative behaviour tests.
        return;
    }
    let backend = NativeLinuxBackend::new();
    let result = backend.execute(&LinuxAction::Tap { x: 1, y: 2 });
    assert!(matches!(
        result,
        Err(LinuxBackendError::NotConnected
            | LinuxBackendError::Unsupported
            | LinuxBackendError::PlatformBlocked)
    ));
    // Nothing is held on a fresh backend, so cancellation is an honest
    // confirmation even when no display can be opened.
    assert!(backend.cancel_and_confirm().is_ok());
    // Read-only probes only.
    let _ = backend.permission_state(LinuxPermission::X11InputInjection);
    let _ = backend.desktop_geometry();
}

/// Deterministic gate prober: one explicit state for each input gate.
struct FakeProber {
    authorization: PermissionState,
    injection: PermissionState,
}

impl PermissionProber for FakeProber {
    fn permission_state(&self, permission: LinuxPermission) -> PermissionState {
        match permission {
            LinuxPermission::X11Authorization => self.authorization,
            LinuxPermission::X11InputInjection => self.injection,
            // Observation gates are not part of the input path.
            LinuxPermission::PortalSession
            | LinuxPermission::ScreenCapture
            | LinuxPermission::Accessibility => PermissionState::NotDetermined,
        }
    }
}

/// Deterministic display provider: one explicit geometry or one explicit
/// pre-dispatch error.
struct FakeDisplay {
    geometry: Option<DisplayGeometry>,
    error: LinuxBackendError,
}

impl FakeDisplay {
    fn available(geometry: DisplayGeometry) -> Self {
        Self {
            geometry: Some(geometry),
            error: LinuxBackendError::NotConnected,
        }
    }

    fn failing(error: LinuxBackendError) -> Self {
        Self {
            geometry: None,
            error,
        }
    }
}

impl crate::native::DisplayProvider for FakeDisplay {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, LinuxBackendError> {
        self.geometry.ok_or(self.error)
    }
}

/// One event that reached the fake injection boundary. Text and key content is
/// deliberately not retained: only the event kind is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InjectedEvent {
    Tap(DisplayPoint),
    Swipe(DisplayPoint, DisplayPoint),
    Text,
    Key(&'static str),
}

/// Deterministic injector with optional ambiguous failures.
#[derive(Default)]
struct FakeInjector {
    events: Mutex<Vec<InjectedEvent>>,
    fail_with: Option<LinuxBackendError>,
    release_error: Option<LinuxBackendError>,
}

impl FakeInjector {
    fn failing(error: LinuxBackendError) -> Self {
        Self {
            fail_with: Some(error),
            ..Self::default()
        }
    }

    fn events(&self) -> Vec<InjectedEvent> {
        self.events.lock().expect("fake injector poisoned").clone()
    }

    fn record(&self, event: InjectedEvent) -> Result<(), LinuxBackendError> {
        self.events
            .lock()
            .expect("fake injector poisoned")
            .push(event);
        match self.fail_with {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl EventInjector for FakeInjector {
    fn tap(&self, point: DisplayPoint) -> Result<(), LinuxBackendError> {
        self.record(InjectedEvent::Tap(point))
    }

    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), LinuxBackendError> {
        self.record(InjectedEvent::Swipe(from, to))
    }

    fn text(&self, _text: &str) -> Result<(), LinuxBackendError> {
        self.record(InjectedEvent::Text)
    }

    fn key(&self, key: VirtualKey) -> Result<(), LinuxBackendError> {
        self.record(InjectedEvent::Key(key.name))
    }

    fn release_held(&self) -> Result<(), LinuxBackendError> {
        match self.release_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn fake_geometry() -> DisplayGeometry {
    DisplayGeometry {
        screen: 0,
        width: 1_000,
        height: 800,
    }
}

fn native_backend(
    authorization: PermissionState,
    injection: PermissionState,
    display: FakeDisplay,
    injector: Arc<FakeInjector>,
) -> NativeLinuxBackend {
    NativeLinuxBackend::with_dependencies(
        Arc::new(FakeProber {
            authorization,
            injection,
        }),
        Arc::new(display),
        injector,
    )
}

fn granted_native(injector: Arc<FakeInjector>) -> NativeLinuxBackend {
    native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        FakeDisplay::available(fake_geometry()),
        injector,
    )
}

#[test]
fn native_not_connected_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        FakeDisplay::failing(LinuxBackendError::NotConnected),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 1, y: 2 }),
        Err(LinuxBackendError::NotConnected)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_undetermined_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::NotDetermined,
        PermissionState::Granted,
        FakeDisplay::available(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 1, y: 2 }),
        Err(LinuxBackendError::PermissionRequired)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_denied_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Denied,
        PermissionState::Granted,
        FakeDisplay::available(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&LinuxAction::Text("hello".to_string())),
        Err(LinuxBackendError::PermissionDenied)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_missing_xtest_maps_to_unsupported() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Restricted,
        FakeDisplay::available(fake_geometry()),
        injector.clone(),
    );
    // XTest is the input API family, not a grantable permission: an absent
    // extension is `Unsupported`, not `PermissionDenied`.
    assert_eq!(
        backend.execute(&LinuxAction::Key("return".to_string())),
        Err(LinuxBackendError::Unsupported)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_wayland_display_is_platform_blocked() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        FakeDisplay::failing(LinuxBackendError::PlatformBlocked),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 1, y: 2 }),
        Err(LinuxBackendError::PlatformBlocked)
    );
    // The Wayland boundary is a known pre-dispatch refusal.
    assert!(LinuxBackendError::PlatformBlocked.is_known_no_effect());
    assert!(injector.events().is_empty());
}

#[test]
fn native_out_of_bounds_coordinates_are_refused_not_clamped() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    // The screen is 1000x800 pixels. Pixel 1000 is one past the last column
    // and pixel 800 is one past the last row. Neither may be clamped.
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 1_000, y: 0 }),
        Err(LinuxBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 0, y: 800 }),
        Err(LinuxBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&LinuxAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 1_000,
            y2: 0,
        }),
        Err(LinuxBackendError::InvalidInput)
    );
    // The gross payload bound is still refused before geometry.
    assert_eq!(
        backend.execute(&LinuxAction::Tap { x: 100_001, y: 0 }),
        Err(LinuxBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_oversized_text_is_refused_not_truncated() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    let oversized = "a".repeat(MAX_TEXT_BYTES + 1);
    assert_eq!(
        backend.execute(&LinuxAction::Text(oversized)),
        Err(LinuxBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_unknown_key_is_refused() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    assert_eq!(
        backend.execute(&LinuxAction::Key("definitely-not-a-key".to_string())),
        Err(LinuxBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_key_table_is_closed_and_normalizes_names() {
    assert_eq!(key_for("Return").map(|key| key.keysym), Some(0xFF0D));
    assert_eq!(key_for("page_down").map(|key| key.keysym), Some(0xFF56));
    assert_eq!(key_for("PAGE DOWN").map(|key| key.keysym), Some(0xFF56));
    assert!(key_for("not-a-key").is_none());
}

#[test]
fn native_valid_actions_reach_the_injector_with_mapped_points() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    backend
        .execute(&LinuxAction::Tap { x: 10, y: 20 })
        .expect("a validated tap is dispatched");
    backend
        .execute(&LinuxAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 100,
            y2: 100,
        })
        .expect("a validated swipe is dispatched");
    backend
        .execute(&LinuxAction::Text("hello".to_string()))
        .expect("a validated text payload is dispatched");
    backend
        .execute(&LinuxAction::Key("Return".to_string()))
        .expect("a validated key is dispatched");
    // X11 screen coordinates are pixels, so a device pixel maps directly.
    assert_eq!(
        injector.events(),
        vec![
            InjectedEvent::Tap(DisplayPoint { x: 10, y: 20 }),
            InjectedEvent::Swipe(DisplayPoint { x: 0, y: 0 }, DisplayPoint { x: 100, y: 100 }),
            InjectedEvent::Text,
            InjectedEvent::Key("return"),
        ]
    );
    backend
        .cancel_and_confirm()
        .expect("nothing held is an honest confirmation");
}

#[test]
fn native_ambiguous_injector_failure_is_not_a_no_effect_claim() {
    let fixture = Fixture::new();
    let injector = Arc::new(FakeInjector::failing(LinuxBackendError::TransportFailure));
    let adapter = LinuxDesktopInputAdapter::new(Arc::new(granted_native(injector)));
    let envelope = fixture.envelope("000000000006");
    let error = adapter
        .dispatch(&envelope, fixture.clock.wall_at(), fixture.clock.wall_at())
        .expect_err("an ambiguous event must not be committed as a no-effect result");
    assert_eq!(error, ErrorCode::OutcomeUnknown);
}

#[test]
fn native_known_no_effect_rejection_is_committed() {
    let fixture = Fixture::new();
    let injector = Arc::new(FakeInjector::default());
    let adapter = LinuxDesktopInputAdapter::new(Arc::new(native_backend(
        PermissionState::Denied,
        PermissionState::Granted,
        FakeDisplay::available(fake_geometry()),
        injector.clone(),
    )));
    let envelope = fixture.envelope("000000000007");
    let dispatch = adapter
        .dispatch(&envelope, fixture.clock.wall_at(), fixture.clock.wall_at())
        .expect("a known pre-dispatch rejection is a committed no-effect result");
    assert_eq!(dispatch.result.was_dispatched, WasDispatched::False);
    assert_eq!(dispatch.result.error, Some(ErrorCode::PermissionDenied));
    assert!(injector.events().is_empty());
}

#[test]
fn native_cancel_reports_an_unconfirmed_release() {
    let injector = Arc::new(FakeInjector {
        release_error: Some(LinuxBackendError::TransportFailure),
        ..FakeInjector::default()
    });
    let backend = granted_native(injector);
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(LinuxBackendError::TransportFailure)
    );
}

/// Opt-in live probe. It is `#[ignore]` so the ordinary suite never touches a
/// real desktop. Run it on Linux with
/// `cargo test -p mgo-backend-linux -- --ignored`.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a real X11 session; never part of the ordinary suite"]
fn native_linux_live_probe() {
    let backend = NativeLinuxBackend::new();
    for permission in LinuxPermission::ALL {
        std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "live-probe permission {} = {:?}\n",
                permission.as_str(),
                backend.permission_state(permission)
            ),
        )
        .expect("write probe output");
    }
    match backend.desktop_geometry() {
        Ok(geometry) => std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "live-probe screen={} size={}x{}\n",
                geometry.screen, geometry.width, geometry.height
            ),
        )
        .expect("write probe output"),
        Err(error) => std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("live-probe desktop unavailable: {error:?}\n"),
        )
        .expect("write probe output"),
    }
    // No input is injected by this probe. It is read-only.
}
