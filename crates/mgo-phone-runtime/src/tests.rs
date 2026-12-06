use mgo_core::phase1::{
    identity::OperationId,
    result::{OperationOutcome, OperationState, WasDispatched},
    version::ProtocolVersion,
};

use crate::{
    EmbeddedRuntime,
    authority::AuthorityError,
    harness::{EmbeddedSurface, HarnessSeam, VersionedGuidance},
    host_app::{HostAppContract, MockLocalIpcAuthenticator},
    lifecycle,
    model::{ActorClass, HostAppIdentity, LifecycleEvent, LocalActor, LocalTarget},
    native::{MockNativeBridge, NativeExecution},
    recovery::recover_after_process_death,
};

fn target() -> LocalTarget {
    LocalTarget {
        target_id: "phone-app".into(),
        surface_id: "main".into(),
        discovery_revision: 1,
    }
}

fn actor(id: &str, class: ActorClass) -> LocalActor {
    LocalActor::new(id.into(), class)
}

fn operation() -> OperationId {
    OperationId::new("11111111-1111-1111-1111-111111111111").unwrap()
}

#[test]
fn one_authority_serializes_and_retains_operations() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let host = actor("host", ActorClass::HostApp);
    runtime
        .open_session("phone-app", host.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", host.clone(), operation(), 50)
        .unwrap();
    let result = runtime.execute(&native, "phone-app", &operation()).unwrap();
    assert_eq!(result.state, OperationState::Completed);
    assert_eq!(result.outcome, OperationOutcome::Completed);
    assert_eq!(result.was_dispatched, WasDispatched::True);
    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::AlreadyExists)
    );
    assert!(
        runtime
            .authority()
            .retained("phone-app", &operation())
            .is_some()
    );
    assert_eq!(
        runtime
            .authority()
            .audit()
            .iter()
            .filter(|line| line.contains("operation.dispatch_intent"))
            .count(),
        1
    );
}

#[test]
fn idempotent_retry_does_not_redispatch() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("host", ActorClass::HostApp);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", owner.clone(), operation(), 50)
        .unwrap();
    runtime.execute(&native, "phone-app", &operation()).unwrap();
    runtime.submit("phone-app", owner, operation(), 50).unwrap();
    assert_eq!(
        runtime
            .authority()
            .audit()
            .iter()
            .filter(|line| line.contains("operation.queue"))
            .count(),
        1
    );
}

#[test]
fn human_approval_is_state_bound_single_use_and_required_before_dispatch() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let automation = actor("automation", ActorClass::EmbeddedAutomation);
    let human = actor("human", ActorClass::LocalHuman);
    runtime.open_session("phone-app", automation, 100).unwrap();
    runtime
        .submit(
            "phone-app",
            actor("automation", ActorClass::EmbeddedAutomation),
            operation(),
            50,
        )
        .unwrap();
    let approval = runtime
        .request_consent("phone-app", operation(), "digest".into(), 50)
        .unwrap();

    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::ApprovalRequired)
    );
    assert_eq!(
        runtime.approve_and_consume(
            &approval,
            &actor("automation", ActorClass::EmbeddedAutomation),
            &operation(),
            "digest",
        ),
        Err(AuthorityError::AutomationCannotApprove)
    );
    runtime
        .approve_and_consume(&approval, &human, &operation(), "digest")
        .unwrap();
    assert_eq!(
        runtime
            .execute(&native, "phone-app", &operation())
            .unwrap()
            .state,
        OperationState::Completed
    );
    assert_eq!(
        runtime.approve_and_consume(&approval, &human, &operation(), "digest"),
        Err(AuthorityError::InvalidApproval)
    );
}

#[test]
fn approval_expiry_uses_authority_clock_and_blocks_dispatch() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let automation = actor("automation", ActorClass::EmbeddedAutomation);
    let human = actor("human", ActorClass::LocalHuman);
    runtime
        .open_session("phone-app", automation.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", automation, operation(), 50)
        .unwrap();
    let approval = runtime
        .request_consent("phone-app", operation(), "digest".into(), 10)
        .unwrap();

    runtime.advance_ms(10);
    assert_eq!(
        runtime.approve_and_consume(&approval, &human, &operation(), "digest"),
        Err(AuthorityError::InvalidApproval)
    );
    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::ApprovalRequired)
    );
}

#[test]
fn cancelled_operation_cannot_consume_approval() {
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let automation = actor("automation", ActorClass::EmbeddedAutomation);
    let human = actor("human", ActorClass::LocalHuman);
    runtime
        .open_session("phone-app", automation.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", automation, operation(), 50)
        .unwrap();
    let approval = runtime
        .request_consent("phone-app", operation(), "digest".into(), 50)
        .unwrap();
    runtime
        .request_cancellation("phone-app", &operation())
        .unwrap();
    assert_eq!(
        runtime.approve_and_consume(&approval, &human, &operation(), "digest"),
        Err(AuthorityError::InvalidApproval)
    );
}

#[test]
fn takeover_requests_native_cancellation_without_claiming_it_completed() {
    let native = MockNativeBridge::with_execution(NativeExecution::Pending);
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let automation = actor("automation", ActorClass::EmbeddedAutomation);
    let human = actor("human", ActorClass::LocalHuman);
    runtime
        .open_session("phone-app", automation.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", automation, operation(), 50)
        .unwrap();
    assert_eq!(
        runtime
            .execute(&native, "phone-app", &operation())
            .unwrap()
            .state,
        OperationState::Dispatched
    );

    runtime
        .begin_human_takeover("phone-app", &human, &native)
        .unwrap();
    let status = runtime.authority().queue("phone-app")[0].status;
    assert_eq!(status.state, OperationState::CancelRequested);
    assert_eq!(status.was_dispatched, WasDispatched::True);
    assert!(status.lease_invalidated);
    assert_eq!(native.cancellations(), vec![operation().to_string()]);
    assert!(
        !runtime
            .authority()
            .audit()
            .iter()
            .any(|line| line.contains("operation.cancellation_reported"))
    );

    runtime
        .report_cancellation("phone-app", &operation())
        .unwrap();
    let status = runtime.authority().queue("phone-app")[0].status;
    assert_eq!(status.state, OperationState::CancelledByBackend);
    assert_eq!(status.outcome, OperationOutcome::Unknown);
    assert!(status.lease_invalidated);
}

#[test]
fn lifecycle_fences_queued_work_and_releases_held_input() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 50).unwrap();
    runtime
        .lifecycle("phone-app", LifecycleEvent::Backgrounded, &native)
        .unwrap();
    assert_eq!(
        runtime.authority().session("phone-app").unwrap().state,
        crate::model::LocalSessionState::Backgrounded
    );
    let status = runtime.authority().queue("phone-app")[0].status;
    assert_eq!(status.state, OperationState::Fenced);
    assert_eq!(status.outcome, OperationOutcome::NotDispatched);
    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::LifecycleFenced)
    );
    assert_eq!(native.held_input_release_count(), 1);
}

#[test]
fn process_death_reconciles_pending_dispatch_as_unknown() {
    let native = MockNativeBridge::with_execution(NativeExecution::Pending);
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 50).unwrap();
    runtime.execute(&native, "phone-app", &operation()).unwrap();

    let report = lifecycle::restart(&mut runtime, &native).unwrap();
    assert_eq!(report.restored_leases, 0);
    assert_eq!(report.restored_queues, 0);
    assert_eq!(report.restored_approvals, 0);
    assert!(report.held_input_released);
    assert!(!report.cancellation_failed);
    assert_eq!(
        report.pending_operations[0].state,
        OperationState::OutcomeUnknown
    );
    assert_eq!(
        report.pending_operations[0].was_dispatched,
        WasDispatched::True
    );
    assert_eq!(
        runtime.authority().session("phone-app").unwrap().state,
        crate::model::LocalSessionState::ProcessDied
    );
    assert_eq!(runtime.authority().lease("phone-app"), None);
    assert_eq!(native.cancellations(), vec![operation().to_string()]);
}

#[test]
fn watchdog_fences_and_marks_expired_dispatched_outcome_unknown() {
    let native = MockNativeBridge::with_execution(NativeExecution::Pending);
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 10).unwrap();
    runtime.execute(&native, "phone-app", &operation()).unwrap();
    runtime.advance_ms(10);
    runtime.watchdog(&native).unwrap();
    let status = runtime.authority().queue("phone-app")[0].status;
    assert_eq!(status.state, OperationState::OutcomeUnknown);
    assert_eq!(status.was_dispatched, WasDispatched::True);
    assert!(status.lease_invalidated);
    assert_eq!(runtime.authority().lease("phone-app"), None);
    assert_eq!(native.cancellations(), vec![operation().to_string()]);
}

#[test]
fn emergency_fence_does_not_grant_human_authority() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 50).unwrap();
    runtime.emergency_fence("phone-app", &native).unwrap();
    assert_eq!(runtime.authority().lease("phone-app"), None);
    assert!(
        !runtime
            .authority()
            .audit()
            .iter()
            .any(|line| line.contains("takeover.human_control"))
    );
    assert_eq!(
        runtime.authority().queue("phone-app")[0].status.state,
        OperationState::Fenced
    );
}

#[test]
fn host_cannot_bypass_actor_bound_lease_or_replay_another_actors_result() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("owner", ActorClass::EmbeddedAutomation);
    let outsider = actor("host-outsider", ActorClass::HostApp);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    assert_eq!(
        runtime.submit("phone-app", outsider.clone(), operation(), 50),
        Err(AuthorityError::HostBypassForbidden)
    );
    runtime
        .submit("phone-app", owner.clone(), operation(), 50)
        .unwrap();
    runtime.execute(&native, "phone-app", &operation()).unwrap();
    assert_eq!(
        runtime.submit("phone-app", outsider, operation(), 50),
        Err(AuthorityError::HostBypassForbidden)
    );
}

#[test]
fn host_shell_consent_uses_authenticated_human_boundary() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let automation = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", automation.clone(), 100)
        .unwrap();
    runtime
        .submit("phone-app", automation, operation(), 50)
        .unwrap();
    let approval = runtime
        .request_consent("phone-app", operation(), "digest".into(), 50)
        .unwrap();
    let authenticator = MockLocalIpcAuthenticator::new("installation");
    let contract = HostAppContract::new(
        HostAppIdentity {
            app_id: "emo".into(),
            installation_id: "installation".into(),
            display_name: "emo".into(),
        },
        ProtocolVersion::new(1, 0),
        &authenticator,
    );
    assert_eq!(
        contract.authenticate_local_actor("caller").unwrap().class(),
        ActorClass::HostApp
    );
    assert!(contract.authenticate_local_human("").is_err());
    contract
        .confirm_consent(&mut runtime, &approval, "human", &operation(), "digest")
        .unwrap();
    assert_eq!(
        runtime
            .execute(&native, "phone-app", &operation())
            .unwrap()
            .state,
        OperationState::Completed
    );
}

#[test]
fn queued_work_expiring_before_dispatch_is_not_dispatched() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 10).unwrap();
    runtime.advance_ms(10);
    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::DeadlineExceeded)
    );
    let status = runtime.authority().queue("phone-app")[0].status;
    assert_eq!(status.state, OperationState::TimedOutBeforeDispatch);
    assert_eq!(status.was_dispatched, WasDispatched::False);
}

trait TestAuthorityMut {
    fn authority_mut_for_test(&mut self) -> &mut crate::authority::PhoneResidentAuthority;
}

impl TestAuthorityMut for EmbeddedRuntime {
    fn authority_mut_for_test(&mut self) -> &mut crate::authority::PhoneResidentAuthority {
        self.authority_mut()
    }
}

#[test]
fn audit_failure_fails_closed() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.authority_mut_for_test().set_audit_health(false);
    assert_eq!(
        runtime.submit("phone-app", owner, operation(), 50),
        Err(AuthorityError::AuditUnavailable)
    );
    assert_eq!(
        runtime.execute(&native, "phone-app", &operation()),
        Err(AuthorityError::NotFound)
    );
}

#[test]
fn phone_runtime_contains_no_peer_internals_or_mutable_host_bypass() {
    let checks = crate::run_contract_checks();
    assert!(crate::contract_checks::all_passed(&checks), "{checks:?}");
}

#[test]
fn embedded_surfaces_require_matched_guidance_versions() {
    let version = ProtocolVersion::new(1, 0);
    let guidance = VersionedGuidance {
        runtime_version: version,
        sdk_api_version: version,
        skill_version: version,
        harness_version: version,
        guidance_revision: "v1".into(),
    };
    for surface in [
        EmbeddedSurface::SdkApi,
        EmbeddedSurface::Skill,
        EmbeddedSurface::OnDeviceHarness,
    ] {
        assert!(
            HarnessSeam {
                surface,
                guidance: guidance.clone()
            }
            .validate(version)
            .is_ok()
        );
    }
    let mismatched = VersionedGuidance {
        skill_version: ProtocolVersion::new(1, 1),
        ..guidance
    };
    assert!(
        HarnessSeam {
            surface: EmbeddedSurface::Skill,
            guidance: mismatched
        }
        .validate(version)
        .is_err()
    );
}

#[test]
fn process_death_recovery_reports_queued_work_as_not_dispatched() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime
        .open_session("phone-app", owner.clone(), 100)
        .unwrap();
    runtime.submit("phone-app", owner, operation(), 50).unwrap();
    let report = recover_after_process_death(runtime.authority_mut(), &native).unwrap();
    assert_eq!(report.pending_operations[0].state, OperationState::Fenced);
    assert_eq!(
        report.pending_operations[0].was_dispatched,
        WasDispatched::False
    );
    assert!(report.held_input_released);
}

#[test]
fn local_clock_uses_shared_monotonic_type() {
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    runtime.open_session("phone-app", owner, 100).unwrap();
    assert!(runtime.authority().now().0 < 100);
}

#[test]
fn zero_ttl_and_exact_expiry_boundaries_fail_before_dispatch() {
    let native = MockNativeBridge::default();
    let mut runtime = EmbeddedRuntime::new(vec![target()]);
    let owner = actor("automation", ActorClass::EmbeddedAutomation);
    assert_eq!(
        runtime.open_session("phone-app", owner.clone(), 0),
        Err(AuthorityError::DeadlineExceeded)
    );
    assert!(runtime.authority().session("phone-app").is_none());
    runtime
        .open_session("phone-app", owner.clone(), 10)
        .unwrap();
    assert_eq!(
        runtime.submit("phone-app", owner.clone(), operation(), 0),
        Err(AuthorityError::DeadlineExceeded)
    );
    assert!(runtime.authority().queue("phone-app").is_empty());
    runtime.advance_ms(10);
    assert_eq!(
        runtime.submit("phone-app", owner, operation(), 50),
        Err(AuthorityError::StaleLease)
    );
    assert!(runtime.authority().queue("phone-app").is_empty());
    assert_eq!(native.cancellations(), Vec::<String>::new());
}
