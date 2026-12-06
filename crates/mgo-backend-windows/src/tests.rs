//! Deterministic Windows regressions against the shared item 109 authority seam.
//!
//! These regressions reuse `MockDesktopAuthorityStore` and
//! `DesktopAuthorityRuntime` from `mgo-daemon`. They do not duplicate the
//! durable store, the authority state machine or the idempotency ledger: the
//! Windows backend contributes platform I/O only.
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
    adapter::WindowsDesktopInputAdapter,
    capability::{CapabilityStatus, PermissionState, WindowsPermission},
    mock::{MAX_TEXT_BYTES, MockWindowsBackend, WindowsRecordedAction},
    native::{
        DisplayGeometry, DisplayPoint, EventInjector, NativeWindowsBackend, PermissionProber,
        VirtualKey, key_for,
    },
    port::{WindowsAction, WindowsBackendError, WindowsDesktopPort},
};

fn scope() -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-windows-1").unwrap(),
        TargetId::new("target-windows-1").unwrap(),
        AppId::new("app-windows-1").unwrap(),
    )
}

fn context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("request-windows-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("correlation-windows-{suffix}")).unwrap(),
    }
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new(format!(
            "evidence-windows-{seed}"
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

struct Fixture {
    runtime: DesktopAuthorityRuntime,
    backend: Arc<MockWindowsBackend>,
    clock: Arc<ManualDesktopClock>,
    binding: DesktopBackendBinding,
    actor: ActorIdentity,
    context: DesktopRequestContext,
    claim_epoch: ClaimEpoch,
    session_generation: SessionGeneration,
}

impl Fixture {
    fn new() -> Self {
        let store =
            Arc::new(MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT).unwrap());
        let backend = Arc::new(MockWindowsBackend::granted_session());
        let adapter = Arc::new(WindowsDesktopInputAdapter::new(backend.clone()));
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
            session_id: SessionId::new("desktop-windows-session-1").unwrap(),
            daemon_boot_id: BootId::new("boot-windows-1").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-windows-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-windows-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
            destination_epoch: 0,
        };
        let actor =
            ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-windows-1").unwrap());
        let request_context = context("1");
        assert!(matches!(
            runtime.connect(
                mgo_desktop_runtime::desktop_runtime::model::DesktopConnectRequest {
                    binding: binding.clone(),
                    claim_id: ClaimId::new("claim-windows-1").unwrap(),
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
                claim_id: ClaimId::new("claim-windows-1").unwrap(),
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
            claim_id: ClaimId::new("claim-windows-1").unwrap(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_epoch: self.claim_epoch,
            fence_epoch: FenceEpoch::new(1),
        };
        TargetActionEnvelope {
            authority_scope: self.binding.authority_scope.clone(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_id: ClaimId::new("claim-windows-1").unwrap(),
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
            idempotency_key: IdempotencyKey::new(format!("key-windows-{suffix}")).unwrap(),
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
        vec![WindowsRecordedAction::Click { x: 1, y: 2 }]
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
    // The desktop target keeps `device_id: None`: the Windows backend never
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
fn denied_windows_gate_fails_closed_without_a_host_event() {
    let fixture = Fixture::new();
    fixture.backend.deny(WindowsPermission::InputInjection);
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
fn secure_desktop_input_fails_closed_without_elevation() {
    let fixture = Fixture::new();
    fixture.backend.set_secure_desktop(true);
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
    // The integrity boundary is reported as a permission refusal. The backend
    // never elevates and never reaches the secure desktop.
    assert_eq!(terminal.error, Some(ErrorCode::PermissionDenied));
    assert!(fixture.backend.events().is_empty());
}

#[test]
fn ambiguous_transport_failure_recovers_without_a_second_dispatch() {
    let fixture = Fixture::new();
    fixture
        .backend
        .fail_next_input(WindowsBackendError::TransportFailure);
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
    // but no Windows host was available, so no row may claim host verification.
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
    // The exact Windows gate of the input capabilities is named explicitly.
    let pointer = matrix
        .iter()
        .find(|row| row.capability == "pointer_input")
        .expect("pointer_input row");
    assert!(
        pointer
            .required_permissions
            .contains(&WindowsPermission::InputInjection)
    );
    assert!(
        pointer
            .required_permissions
            .contains(&WindowsPermission::IntegrityLevel)
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn native_fallback_fails_closed_off_windows() {
    let fixture = Fixture::new();
    let backend = NativeWindowsBackend::new();
    assert_eq!(
        backend.permission_state(WindowsPermission::InputInjection),
        PermissionState::NotDetermined
    );
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 1, y: 2 }),
        Err(WindowsBackendError::Unsupported)
    );
    assert_eq!(
        backend.execute(&WindowsAction::Text("hello".to_string())),
        Err(WindowsBackendError::Unsupported)
    );
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(WindowsBackendError::Unsupported)
    );

    let adapter = WindowsDesktopInputAdapter::new(Arc::new(NativeWindowsBackend::new()));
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

/// Deterministic gate prober: one explicit state for each input gate.
struct FakeProber {
    input_injection: PermissionState,
    integrity: PermissionState,
}

impl PermissionProber for FakeProber {
    fn permission_state(&self, permission: WindowsPermission) -> PermissionState {
        match permission {
            WindowsPermission::InputInjection => self.input_injection,
            WindowsPermission::IntegrityLevel => self.integrity,
            // Observation gates are not part of the input path.
            WindowsPermission::ScreenCapture | WindowsPermission::UiAutomation => {
                PermissionState::NotDetermined
            }
        }
    }
}

/// Deterministic display provider: one explicit geometry, or no session.
struct FakeDisplay(Option<DisplayGeometry>);

impl crate::native::DisplayProvider for FakeDisplay {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, WindowsBackendError> {
        self.0.ok_or(WindowsBackendError::NotConnected)
    }
}

/// One event that reached the fake injection boundary. Text and key content is
/// deliberately not retained: only the event kind is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InjectedEvent {
    Click(DisplayPoint),
    Drag(DisplayPoint, DisplayPoint),
    Text,
    Key(&'static str),
}

/// Deterministic injector with optional ambiguous failures.
#[derive(Default)]
struct FakeInjector {
    events: Mutex<Vec<InjectedEvent>>,
    fail_with: Option<WindowsBackendError>,
    release_error: Option<WindowsBackendError>,
}

impl FakeInjector {
    fn failing(error: WindowsBackendError) -> Self {
        Self {
            fail_with: Some(error),
            ..Self::default()
        }
    }

    fn events(&self) -> Vec<InjectedEvent> {
        self.events.lock().expect("fake injector poisoned").clone()
    }

    fn record(&self, event: InjectedEvent) -> Result<(), WindowsBackendError> {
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
    fn click(&self, point: DisplayPoint) -> Result<(), WindowsBackendError> {
        self.record(InjectedEvent::Click(point))
    }

    fn drag(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), WindowsBackendError> {
        self.record(InjectedEvent::Drag(from, to))
    }

    fn text(&self, _text: &str) -> Result<(), WindowsBackendError> {
        self.record(InjectedEvent::Text)
    }

    fn key(&self, key: VirtualKey) -> Result<(), WindowsBackendError> {
        self.record(InjectedEvent::Key(key.name))
    }

    fn release_held(&self) -> Result<(), WindowsBackendError> {
        match self.release_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn fake_geometry() -> DisplayGeometry {
    DisplayGeometry {
        origin_x: 0,
        origin_y: 0,
        width: 1_000,
        height: 800,
    }
}

fn native_backend(
    input_injection: PermissionState,
    integrity: PermissionState,
    geometry: Option<DisplayGeometry>,
    injector: Arc<FakeInjector>,
) -> NativeWindowsBackend {
    NativeWindowsBackend::with_dependencies(
        Arc::new(FakeProber {
            input_injection,
            integrity,
        }),
        Arc::new(FakeDisplay(geometry)),
        injector,
    )
}

fn granted_native(injector: Arc<FakeInjector>) -> NativeWindowsBackend {
    native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        Some(fake_geometry()),
        injector,
    )
}

#[test]
fn native_not_connected_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        None,
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 1, y: 2 }),
        Err(WindowsBackendError::NotConnected)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_undetermined_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::NotDetermined,
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 1, y: 2 }),
        Err(WindowsBackendError::PermissionRequired)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_denied_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Denied,
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&WindowsAction::Text("hello".to_string())),
        Err(WindowsBackendError::PermissionDenied)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_restricted_integrity_maps_to_the_integrity_boundary() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Restricted,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&WindowsAction::Key("return".to_string())),
        Err(WindowsBackendError::IntegrityLevelBlocked)
    );
    // The integrity boundary is a known pre-dispatch failure: no event exists.
    assert!(WindowsBackendError::IntegrityLevelBlocked.is_known_no_effect());
    assert!(injector.events().is_empty());
}

#[test]
fn native_out_of_bounds_coordinates_are_refused_not_clamped() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    // The desktop is 1000x800 pixels. Pixel 1000 is one past the last column
    // and pixel 800 is one past the last row. Neither may be clamped.
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 1_000, y: 0 }),
        Err(WindowsBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 0, y: 800 }),
        Err(WindowsBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&WindowsAction::Drag {
            x1: 0,
            y1: 0,
            x2: 1_000,
            y2: 0,
        }),
        Err(WindowsBackendError::InvalidInput)
    );
    // The gross payload bound is still refused before geometry.
    assert_eq!(
        backend.execute(&WindowsAction::Click { x: 100_001, y: 0 }),
        Err(WindowsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_oversized_text_is_refused_not_truncated() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    let oversized = "a".repeat(MAX_TEXT_BYTES + 1);
    assert_eq!(
        backend.execute(&WindowsAction::Text(oversized)),
        Err(WindowsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_unknown_key_is_refused() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    assert_eq!(
        backend.execute(&WindowsAction::Key("definitely-not-a-key".to_string())),
        Err(WindowsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_key_table_is_closed_and_normalizes_names() {
    assert_eq!(key_for("Return").map(|key| key.virtual_key), Some(0x0D));
    assert_eq!(key_for("page_down").map(|key| key.virtual_key), Some(0x22));
    assert_eq!(key_for("PAGE DOWN").map(|key| key.virtual_key), Some(0x22));
    assert!(key_for("not-a-key").is_none());
    // Extended keys carry the extended flag; ordinary keys do not.
    assert!(key_for("left").is_some_and(|key| key.extended));
    assert!(key_for("return").is_some_and(|key| !key.extended));
}

#[test]
fn native_valid_actions_reach_the_injector_with_mapped_points() {
    let injector = Arc::new(FakeInjector::default());
    let backend = granted_native(injector.clone());
    backend
        .execute(&WindowsAction::Click { x: 10, y: 20 })
        .expect("a validated click is dispatched");
    backend
        .execute(&WindowsAction::Drag {
            x1: 0,
            y1: 0,
            x2: 100,
            y2: 100,
        })
        .expect("a validated drag is dispatched");
    backend
        .execute(&WindowsAction::Text("hello".to_string()))
        .expect("a validated text payload is dispatched");
    backend
        .execute(&WindowsAction::Key("Return".to_string()))
        .expect("a validated key is dispatched");
    // The fake desktop origin is (0, 0), so a device pixel maps to the same
    // absolute desktop pixel.
    assert_eq!(
        injector.events(),
        vec![
            InjectedEvent::Click(DisplayPoint { x: 10, y: 20 }),
            InjectedEvent::Drag(DisplayPoint { x: 0, y: 0 }, DisplayPoint { x: 100, y: 100 }),
            InjectedEvent::Text,
            InjectedEvent::Key("return"),
        ]
    );
    backend
        .cancel_and_confirm()
        .expect("nothing held is an honest confirmation");
}

#[test]
fn native_origin_offset_is_applied_to_the_mapped_point() {
    let injector = Arc::new(FakeInjector::default());
    let geometry = DisplayGeometry {
        origin_x: -1_920,
        origin_y: 0,
        width: 3_840,
        height: 1_080,
    };
    let backend = native_backend(
        PermissionState::Granted,
        PermissionState::Granted,
        Some(geometry),
        injector.clone(),
    );
    backend
        .execute(&WindowsAction::Click { x: 5, y: 7 })
        .expect("a validated click is dispatched");
    assert_eq!(
        injector.events(),
        vec![InjectedEvent::Click(DisplayPoint { x: -1_915, y: 7 })]
    );
}

#[test]
fn native_ambiguous_injector_failure_is_not_a_no_effect_claim() {
    let fixture = Fixture::new();
    let injector = Arc::new(FakeInjector::failing(WindowsBackendError::TransportFailure));
    let adapter = WindowsDesktopInputAdapter::new(Arc::new(granted_native(injector)));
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
    let adapter = WindowsDesktopInputAdapter::new(Arc::new(native_backend(
        PermissionState::Denied,
        PermissionState::Granted,
        Some(fake_geometry()),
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
        release_error: Some(WindowsBackendError::TransportFailure),
        ..FakeInjector::default()
    });
    let backend = granted_native(injector);
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(WindowsBackendError::TransportFailure)
    );
}

/// Opt-in live probe. It is `#[ignore]` so the ordinary suite never touches a
/// real desktop. Run it on Windows with
/// `cargo test -p mgo-backend-windows -- --ignored`.
#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires a real interactive Windows desktop; never part of the ordinary suite"]
fn native_windows_live_probe() {
    let backend = NativeWindowsBackend::new();
    for permission in WindowsPermission::ALL {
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
                "live-probe desktop origin=({}, {}) size={}x{}\n",
                geometry.origin_x, geometry.origin_y, geometry.width, geometry.height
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
