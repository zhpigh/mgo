//! Deterministic macOS regressions against the shared item 109 authority seam.
//!
//! These regressions reuse `MockDesktopAuthorityStore` and
//! `DesktopAuthorityRuntime` from `mgo-daemon`. They do not duplicate the
//! durable store, the authority state machine or the idempotency ledger: the
//! macOS backend contributes platform I/O only.
//!
//! The deterministic regressions run on every host, including the Linux CI,
//! because the native failure paths are driven through injected fakes and
//! never need a TCC grant. The one live macOS probe is `#[ignore]` and only
//! runs when explicitly requested on a real macOS GUI session.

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
    adapter::MacOsDesktopInputAdapter,
    capability::{CapabilityStatus, MacOsPermission, PermissionState},
    mock::{MacOsRecordedAction, MockMacOsBackend},
    native::{DisplayGeometry, DisplayPoint, NativeMacOsBackend, VirtualKey},
    port::{MacOsAction, MacOsBackendError, MacOsDesktopPort},
};

fn scope() -> AuthorityScope {
    AuthorityScope::local_desktop(
        TargetLineageId::new("lineage-macos-1").unwrap(),
        TargetId::new("target-macos-1").unwrap(),
        AppId::new("app-macos-1").unwrap(),
    )
}

fn context(suffix: &str) -> DesktopRequestContext {
    DesktopRequestContext {
        request_id: RequestId::new(format!("request-macos-{suffix}")).unwrap(),
        correlation_id: CorrelationId::new(format!("correlation-macos-{suffix}")).unwrap(),
    }
}

fn evidence(seed: u8) -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new(format!("evidence-macos-{seed}"))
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
    backend: Arc<MockMacOsBackend>,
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
        let backend = Arc::new(MockMacOsBackend::granted_session());
        let adapter = Arc::new(MacOsDesktopInputAdapter::new(backend.clone()));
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
            session_id: SessionId::new("desktop-macos-session-1").unwrap(),
            daemon_boot_id: BootId::new("boot-macos-1").unwrap(),
            daemon_instance_id: DaemonInstanceId::new("daemon-macos-1").unwrap(),
            backend_instance_id: BackendInstanceId::new("backend-macos-1").unwrap(),
            transport_generation: TransportGeneration::new(1),
            destination_epoch: 0,
        };
        let actor =
            ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-macos-1").unwrap());
        let request_context = context("1");
        assert!(matches!(
            runtime.connect(
                mgo_desktop_runtime::desktop_runtime::model::DesktopConnectRequest {
                    binding: binding.clone(),
                    claim_id: ClaimId::new("claim-macos-1").unwrap(),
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
                claim_id: ClaimId::new("claim-macos-1").unwrap(),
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
            claim_id: ClaimId::new("claim-macos-1").unwrap(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_epoch: self.claim_epoch,
            fence_epoch: FenceEpoch::new(1),
        };
        TargetActionEnvelope {
            authority_scope: self.binding.authority_scope.clone(),
            session_id: self.binding.session_id.clone(),
            session_generation: self.session_generation,
            claim_id: ClaimId::new("claim-macos-1").unwrap(),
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
            idempotency_key: IdempotencyKey::new(format!("key-macos-{suffix}")).unwrap(),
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
        vec![MacOsRecordedAction::Tap { x: 1, y: 2 }]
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
    // The desktop target keeps `device_id: None`: the macOS backend never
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
fn denied_tcc_permission_fails_closed_without_a_host_event() {
    let fixture = Fixture::new();
    fixture.backend.deny(MacOsPermission::Accessibility);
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
fn ambiguous_transport_failure_recovers_without_a_second_dispatch() {
    let fixture = Fixture::new();
    fixture
        .backend
        .fail_next_input(MacOsBackendError::TransportFailure);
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
    // The exact TCC gate of the input capabilities is named explicitly.
    let pointer = matrix
        .iter()
        .find(|row| row.capability == "pointer_input")
        .expect("pointer_input row");
    assert!(
        pointer
            .required_permissions
            .contains(&MacOsPermission::Accessibility)
    );
    assert!(
        pointer
            .required_permissions
            .contains(&MacOsPermission::InputMonitoring)
    );
}

/// Deterministic permission prober: reports one explicit state.
struct FakeProber(PermissionState);

impl crate::native::PermissionProber for FakeProber {
    fn permission_state(&self, _permission: MacOsPermission) -> PermissionState {
        self.0
    }
}

/// Deterministic display provider: one explicit geometry, or no session.
struct FakeDisplay(Option<DisplayGeometry>);

impl crate::native::DisplayProvider for FakeDisplay {
    fn main_display(&self) -> Result<DisplayGeometry, MacOsBackendError> {
        self.0.ok_or(MacOsBackendError::NotConnected)
    }
}

/// One event that reached the fake injection boundary. Text and key content
/// is deliberately not retained: only the event kind is recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
enum InjectedEvent {
    Tap(DisplayPoint),
    Swipe(DisplayPoint, DisplayPoint),
    Text,
    Key(&'static str),
}

/// Deterministic injector with an optional ambiguous failure.
#[derive(Default)]
struct FakeInjector {
    events: Mutex<Vec<InjectedEvent>>,
    fail_with: Option<MacOsBackendError>,
    release_error: Option<MacOsBackendError>,
}

impl FakeInjector {
    fn failing(error: MacOsBackendError) -> Self {
        Self {
            fail_with: Some(error),
            ..Self::default()
        }
    }

    fn events(&self) -> Vec<InjectedEvent> {
        self.events.lock().expect("fake injector poisoned").clone()
    }

    fn record(&self, event: InjectedEvent) -> Result<(), MacOsBackendError> {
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

impl crate::native::EventInjector for FakeInjector {
    fn tap(&self, point: DisplayPoint) -> Result<(), MacOsBackendError> {
        self.record(InjectedEvent::Tap(point))
    }

    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), MacOsBackendError> {
        self.record(InjectedEvent::Swipe(from, to))
    }

    fn text(&self, _text: &str) -> Result<(), MacOsBackendError> {
        self.record(InjectedEvent::Text)
    }

    fn key(&self, key: VirtualKey) -> Result<(), MacOsBackendError> {
        self.record(InjectedEvent::Key(key.name))
    }

    fn release_held(&self) -> Result<(), MacOsBackendError> {
        match self.release_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

fn fake_geometry() -> DisplayGeometry {
    DisplayGeometry {
        display_id: 1,
        origin_x: 0.0,
        origin_y: 0.0,
        width_points: 500.0,
        height_points: 400.0,
        pixel_width: 1_000,
        pixel_height: 800,
        scale: 2.0,
    }
}

fn native_backend(
    permission: PermissionState,
    geometry: Option<DisplayGeometry>,
    injector: Arc<FakeInjector>,
) -> NativeMacOsBackend {
    NativeMacOsBackend::with_dependencies(
        Arc::new(FakeProber(permission)),
        Arc::new(FakeDisplay(geometry)),
        injector,
    )
}

#[test]
fn native_not_connected_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(PermissionState::Granted, None, injector.clone());
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 1, y: 2 }),
        Err(MacOsBackendError::NotConnected)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_undetermined_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::NotDetermined,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 1, y: 2 }),
        Err(MacOsBackendError::PermissionRequired)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_denied_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Denied,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&MacOsAction::Text("hello".to_string())),
        Err(MacOsBackendError::PermissionDenied)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_restricted_permission_fails_closed_before_any_event() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Restricted,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&MacOsAction::Key("return".to_string())),
        Err(MacOsBackendError::PermissionDenied)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_out_of_bounds_coordinates_are_refused_not_clamped() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    // The main display is 1000x800 pixels. Pixel `1000` is one past the last
    // column and pixel 800 is one past the last row. Neither may be clamped.
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 1_000, y: 0 }),
        Err(MacOsBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 0, y: 800 }),
        Err(MacOsBackendError::InvalidInput)
    );
    assert_eq!(
        backend.execute(&MacOsAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 1_000,
            y2: 0,
        }),
        Err(MacOsBackendError::InvalidInput)
    );
    // The gross payload bound is still refused before geometry.
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 100_001, y: 0 }),
        Err(MacOsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_oversized_text_is_refused_not_truncated() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    let oversized = "a".repeat(crate::mock::MAX_TEXT_BYTES + 1);
    assert_eq!(
        backend.execute(&MacOsAction::Text(oversized)),
        Err(MacOsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_unknown_key_is_refused() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    assert_eq!(
        backend.execute(&MacOsAction::Key("definitely-not-a-key".to_string())),
        Err(MacOsBackendError::InvalidInput)
    );
    assert!(injector.events().is_empty());
}

#[test]
fn native_valid_actions_reach_the_injector_with_mapped_points() {
    let injector = Arc::new(FakeInjector::default());
    let backend = native_backend(
        PermissionState::Granted,
        Some(fake_geometry()),
        injector.clone(),
    );
    backend
        .execute(&MacOsAction::Tap { x: 10, y: 20 })
        .expect("a validated tap is dispatched");
    backend
        .execute(&MacOsAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 100,
            y2: 100,
        })
        .expect("a validated swipe is dispatched");
    backend
        .execute(&MacOsAction::Text("hello".to_string()))
        .expect("a validated text payload is dispatched");
    backend
        .execute(&MacOsAction::Key("Return".to_string()))
        .expect("a validated key is dispatched");
    // 2x scale means pixel 10 lands at the centre of point 5.25, pixel 20 at
    // 10.25. The main display origin is (0, 0).
    assert_eq!(
        injector.events(),
        vec![
            InjectedEvent::Tap(DisplayPoint { x: 5.25, y: 10.25 }),
            InjectedEvent::Swipe(
                DisplayPoint { x: 0.25, y: 0.25 },
                DisplayPoint { x: 50.25, y: 50.25 },
            ),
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
    let injector = Arc::new(FakeInjector::failing(MacOsBackendError::TransportFailure));
    let adapter = MacOsDesktopInputAdapter::new(Arc::new(native_backend(
        PermissionState::Granted,
        Some(fake_geometry()),
        injector,
    )));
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
    let adapter = MacOsDesktopInputAdapter::new(Arc::new(native_backend(
        PermissionState::Denied,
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
        release_error: Some(MacOsBackendError::TransportFailure),
        ..FakeInjector::default()
    });
    let backend = native_backend(PermissionState::Granted, Some(fake_geometry()), injector);
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(MacOsBackendError::TransportFailure)
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn native_fallback_fails_closed_off_macos() {
    let backend = NativeMacOsBackend::new();
    assert_eq!(
        backend.permission_state(MacOsPermission::Accessibility),
        PermissionState::NotDetermined
    );
    assert_eq!(
        backend.execute(&MacOsAction::Tap { x: 1, y: 2 }),
        Err(MacOsBackendError::Unsupported)
    );
    assert_eq!(
        backend.execute(&MacOsAction::Text("hello".to_string())),
        Err(MacOsBackendError::Unsupported)
    );
    assert_eq!(
        backend.cancel_and_confirm(),
        Err(MacOsBackendError::Unsupported)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn native_macos_geometry_is_live_and_valid() {
    let backend = NativeMacOsBackend::new();
    // A macOS host can run this suite with no GUI session attached: a
    // background agent, a CI runner, or an SSH shell. In that case the
    // display is genuinely not connected and the backend reports the honest
    // pre-dispatch failure `NotConnected`. That is not a defect in the
    // transport, so it must not fail the ordinary suite. The ordinary suite
    // still asserts the geometry contract through the injected fake above;
    // this test only reports what the live host actually has.
    let geometry = match backend.display_geometry() {
        Ok(geometry) => geometry,
        Err(MacOsBackendError::NotConnected) => {
            eprintln!(
                "macos live geometry: skipped, this session has no connected \
                 main display (headless, background or SSH session)"
            );
            return;
        }
        Err(error) => panic!("display geometry failed with an unexpected error: {error:?}"),
    };
    assert!(geometry.pixel_width > 0);
    assert!(geometry.pixel_height > 0);
    assert!(geometry.width_points > 0.0);
    assert!(geometry.height_points > 0.0);
    assert!(geometry.scale > 0.0);
    // Every permission report is one of the four honest states; the probe
    // never prompts and never invents `Granted`.
    for permission in MacOsPermission::ALL {
        let _ = backend.permission_state(permission);
    }
}

/// Opt-in live behaviour probe. It is `#[ignore]` so the ordinary suite never
/// touches the real desktop. Run it on macOS with
/// `cargo test -p mgo-backend-macos --target aarch64-apple-darwin -- --ignored`.
///
/// Setting `MGO_MACOS_SCRATCH_PID` to a scratch process we own confines a real
/// text/key injection to that process with `CGEventPostToPid`; without it, the
/// probe only reports the read-only permission and display observations.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a real macOS GUI session; injection additionally needs MGO_MACOS_SCRATCH_PID"]
fn native_macos_live_behaviour_probe() {
    let backend = NativeMacOsBackend::new();
    for permission in MacOsPermission::ALL {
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
    let geometry = match backend.display_geometry() {
        Ok(geometry) => geometry,
        Err(MacOsBackendError::NotConnected) => {
            std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!(
                    "live-probe skipped: this session has no connected main \
                     display (headless, background or SSH session)\n"
                ),
            )
            .expect("write probe output");
            return;
        }
        Err(error) => panic!("display geometry failed with an unexpected error: {error:?}"),
    };
    std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "live-probe display id={} points={}x{} pixels={}x{} scale={}\n",
            geometry.display_id,
            geometry.width_points,
            geometry.height_points,
            geometry.pixel_width,
            geometry.pixel_height,
            geometry.scale
        ),
    )
    .expect("write probe output");

    let Ok(pid) = std::env::var("MGO_MACOS_SCRATCH_PID") else {
        return;
    };
    let pid: i32 = pid.parse().expect("MGO_MACOS_SCRATCH_PID must be a number");
    let (prober, display, _) = crate::native::native_macos::system_dependencies();
    let confined = NativeMacOsBackend::with_dependencies(
        prober,
        display,
        Arc::new(crate::native::native_macos::MacOsEventInjector::for_process(pid)),
    );
    match confined.execute(&MacOsAction::Text("mgo-probe".to_string())) {
        Ok(()) => std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("live-probe injection dispatched to pid {pid}\n"),
        )
        .expect("write probe output"),
        Err(error) => std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("live-probe injection refused: {error:?}\n"),
        )
        .expect("write probe output"),
    }
    let _ = confined.execute(&MacOsAction::Key("return".to_string()));
    // A caller that owns a scratch window can also ask the probe to send a
    // pointer tap at a pixel coordinate inside that window. The injector is
    // still confined to the scratch pid, so no other application is touched.
    if let (Ok(x), Ok(y)) = (
        std::env::var("MGO_MACOS_SCRATCH_TAP_X"),
        std::env::var("MGO_MACOS_SCRATCH_TAP_Y"),
    ) {
        let x: u32 = x.parse().expect("MGO_MACOS_SCRATCH_TAP_X must be a number");
        let y: u32 = y.parse().expect("MGO_MACOS_SCRATCH_TAP_Y must be a number");
        let result = confined.execute(&MacOsAction::Tap { x, y });
        std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("live-probe pointer tap ({x},{y}) => {result:?}\n"),
        )
        .expect("write probe output");
    }
}
