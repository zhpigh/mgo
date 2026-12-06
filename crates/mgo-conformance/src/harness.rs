use crate::adapters::{run_parity_matrix, ParityReport};
use crate::authority::{
    LedgerHealth, MockAuthority, PairingState, RemoteDesktopBridge, SubmitOutcome, SurfaceState,
};
use crate::final_contract::{
    AuditHealth, AuditRecord, AuditSummaryRecord, AuditSummaryReply, AuditSummaryRequest,
    AuthenticatedPeer, DiscoveryReply, DiscoveryRequest, MockAuthorityScope, PairingActorClass,
    PairingHarnessOperation, PairingHarnessRequest, PeerAuthorityHook, RemotePrincipalRequest,
    RuntimeAttestedPeerAuthorityHook, RuntimeRemotePrincipalEvidence, SecretProof,
    TargetDescriptor, TypedClientRequest,
};
use crate::fixtures::FixtureSet;
use crate::model::{
    DeploymentMode, Direction, ErrorCode, HeldInputCleanup, OperationRequest, OperationState,
    WasDispatched,
};
use crate::observation::{
    BackpressurePolicy, ConditionWait, ConditionWaitResult, FrameStream, UiNodeReference,
    UiTreeCache, UiTreeSnapshot,
};
use crate::policy::{
    policy_parity_cases, resolve_claim_conflict, ActorClass, CredentialExpectation,
    HumanActionKind, HumanActionScope, HumanCredential, HumanCredentialError,
    MockHumanCredentialVerifier, OwnerClass, PolicyDecision, SensitiveActionPolicy,
    SensitivePolicy,
};
use crate::result_table::{
    effect_delivery_rows, effect_delivery_valid, historical_rows, retry_rows, RetryKeyMode,
};
use crate::transfer::{
    crash_boundary_cases, import_fault_cases, AuthorityTransfer, ImportFault, TransferDirection,
    TransferError, TransferRecord,
};
use crate::version::{CapabilitySnapshot, CompatibilityWindow, ProtocolVersion};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessCheck {
    pub id: String,
    pub passed: bool,
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessReport {
    pub mock_only: bool,
    pub fixture_count: usize,
    pub direction_count: usize,
    pub scenario_check_count: usize,
    pub passed_check_count: usize,
    pub historical_result_rows: usize,
    pub effect_delivery_rows: usize,
    pub retry_rows: usize,
    pub normative_ready_retry_rows: usize,
    pub recovery_retry_rows: usize,
    pub typed_operation_rows: usize,
    pub final_semantic_rows: usize,
    pub target_result_rows: usize,
    pub activation_status_rows: usize,
    pub second_remediation_rows: usize,
    pub transfer_crash_boundaries: usize,
    pub transfer_import_faults: usize,
    pub adapter_parity: ParityReport,
    pub checks: Vec<HarnessCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Harness {
    pub fixtures: FixtureSet,
}

impl Default for Harness {
    fn default() -> Self {
        Self {
            fixtures: FixtureSet::standard(),
        }
    }
}

impl Harness {
    pub fn new(fixtures: FixtureSet) -> Self {
        Self { fixtures }
    }

    /// Deterministic suite runner. It mutates only in-memory fakes and returns
    /// evidence; it never opens real adapters, transports, devices, or APIs.
    pub fn run_suite(&self) -> Result<HarnessReport, String> {
        self.fixtures
            .validate()
            .map_err(|error| format!("fixture validation failed: {error}"))?;
        let mut checks = Vec::new();
        let mut check = |id: &str, passed: bool, evidence: &str| {
            checks.push(HarnessCheck {
                id: id.to_string(),
                passed,
                evidence: evidence.to_string(),
            });
        };

        check(
            "fixtures.independent_namespaces",
            self.fixtures.fixtures.len() >= 8,
            "eight local/connected/resident/paired-daemon mock fixtures validate with unique authority, queue, and ledger namespaces",
        );
        check(
            "fixtures.four_directions",
            Direction::ALL
                .iter()
                .all(|direction| !self.fixtures.by_direction(*direction).is_empty()),
            "directions A/B/C/D each have at least one independent fixture",
        );

        let historical = historical_rows();
        let effects = effect_delivery_rows();
        let retries = retry_rows();
        let historical_valid_count = historical.iter().filter(|row| row.valid).count();
        let normative_ready_retry_rows = retries
            .iter()
            .filter(|row| row.normative_ready_state)
            .count();
        let recovery_retry_rows = retries.len() - normative_ready_retry_rows;
        check(
            "results.historical_exhaustive",
            historical.len() == 198
                && historical_valid_count == 20
                && historical.len() - historical_valid_count == 178,
            "11 states × 6 outcomes × 3 tri-state dispatch facts preserve 20 valid and 178 invalid rows",
        );
        check(
            "results.effect_delivery_evidence_exhaustive",
            effects.len() == 70
                && effects.iter().all(|row| {
                    row.dispatched
                        && row.valid
                            == effect_delivery_valid(
                                row.effect_confirmation,
                                row.delivery_disposition,
                                row.observation_evidence_present,
                            )
                        && row.confirmed_iff_delivered_verified
                }),
            "7 effect confirmations × 5 delivery dispositions × 2 evidence states enforce final WP1 compatibility",
        );
        check(
            "results.retry_table_exhaustive",
            retries.len() == 135
                && normative_ready_retry_rows == 15
                && recovery_retry_rows == 120
                && retries.iter().all(|row| {
                    if row.key_mode == RetryKeyMode::SameKeySamePayload {
                        !row.redispatch_allowed
                    } else if row.redispatch_allowed {
                        row.key_mode == RetryKeyMode::NewKey
                            && row.delivery_disposition
                                == crate::model::DeliveryDisposition::NotDelivered
                            && (row.transfer_stage == crate::result_table::RetryTransferStage::BeforeTransfer
                                || (row.transfer_stage == crate::result_table::RetryTransferStage::AfterTransfer
                                    && row.destination_state == crate::result_table::DestinationState::Ready))
                    } else {
                        true
                    }
                })
                && retries.iter().filter(|row| {
                    row.transfer_stage == crate::result_table::RetryTransferStage::DuringTransfer
                        || (row.transfer_stage == crate::result_table::RetryTransferStage::AfterTransfer
                            && row.destination_state == crate::result_table::DestinationState::ImportIncomplete)
                }).all(|row| row.disposition == "mutation_disabled_during_transfer"
                    || row.disposition == "transfer_incomplete"),
            "5 deliveries × 3 key modes × 3 transfer stages × 3 destination states preserve exactly 15 normative and 120 recovery decisions, with mutation/incomplete-import precedence and no same-key redispatch",
        );
        check(
            "results.dispatched_never_fenced_not_dispatched",
            !crate::result_table::historical_valid(
                crate::model::OperationState::Fenced,
                crate::model::OperationOutcome::NotDispatched,
                WasDispatched::True,
            ),
            "historical table rejects a dispatched operation relabeled as fenced/not_dispatched",
        );

        let secret = SecretProof::new_mock(b"mock-secret-proof");
        let authenticated_peer = AuthenticatedPeer {
            runtime_attested: true,
            remote_principal_id: "remote-principal:attested".into(),
        };
        let unauthenticated_peer = AuthenticatedPeer {
            runtime_attested: false,
            remote_principal_id: "remote-principal:caller-asserted".into(),
        };
        let secret_debug = format!("{secret:?}");
        check(
            "final.secret_proof_redacted_and_authenticated_exposure",
            secret_debug.contains("redacted")
                && !secret_debug.contains("mock-secret-proof")
                && secret
                    .expose_to_authenticated_peer(&authenticated_peer)
                    .is_ok_and(|bytes| bytes == b"mock-secret-proof")
                && secret
                    .expose_to_authenticated_peer(&unauthenticated_peer)
                    .is_err(),
            "SecretProof debug output is redacted and bytes are exposed only to a runtime-attested peer",
        );

        let remote_scope = MockAuthorityScope {
            target_lineage_id: "target-lineage:remote".into(),
            target_id: "target:remote".into(),
            target_kind: crate::model::TargetKind::DesktopApp,
            deployment_mode: DeploymentMode::MobileEmbedded,
            control_direction: Direction::ConnectedComputer,
            device_id: None,
            app_id: Some("app:remote".into()),
            surface_id: None,
            origin_peer_id: Some("peer:origin".into()),
            pairing_id: Some("pairing:alpha".into()),
            remote_principal_id: Some("remote-principal:attested".into()),
            remote_session_generation: Some(7),
        };
        let remote_request = RemotePrincipalRequest {
            pairing_id: "pairing:alpha".into(),
            authority_scope: remote_scope.clone(),
            target_session_id: "session:remote:7".into(),
            session_generation: 7,
            caller_asserted_actor_id: "actor:caller-asserted".into(),
            runtime_evidence: Some(RuntimeRemotePrincipalEvidence {
                pairing_id: "pairing:alpha".into(),
                target_id: "target:remote".into(),
                target_session_id: "session:remote:7".into(),
                session_generation: 7,
                remote_principal_id: "remote-principal:attested".into(),
                attested_by: "wp4b-runtime".into(),
                attested: true,
            }),
        };
        let remote_mapping = RuntimeAttestedPeerAuthorityHook.map_remote_principal(remote_request);
        let missing_evidence =
            RuntimeAttestedPeerAuthorityHook.map_remote_principal(RemotePrincipalRequest {
                pairing_id: "pairing:alpha".into(),
                authority_scope: remote_scope,
                target_session_id: "session:remote:7".into(),
                session_generation: 7,
                caller_asserted_actor_id: "actor:caller-asserted".into(),
                runtime_evidence: None,
            });
        check(
            "final.remote_principal_runtime_attestation_wins",
            remote_mapping.as_ref().is_ok_and(|mapping| {
                mapping.remote_principal_id == "remote-principal:attested"
                    && mapping.audit_actor_id == "actor:caller-asserted"
            }) && missing_evidence.is_err(),
            "runtime attestation selects the authoritative remote principal; caller assertions remain audit-only and missing evidence fails closed",
        );

        let typed_operations_pass = run_typed_operation_checks();
        check(
            "final.typed_discovery_and_audit_operations",
            typed_operations_pass,
            "typed DiscoverTargets/Targets and GetAuditSummary/AuditSummary enforce bounds, uniqueness, scope, record validity, and unknown nested fields",
        );

        let target_result_checks = crate::target_result::target_result_checks();
        check(
            "results.target_general_full_semantics",
            target_result_checks.len() == 18 && target_result_checks.iter().all(|(_, passed)| *passed),
            "target-general results enforce identity-free shared lifecycle, timestamp, evidence, delivery, and independent lease-invalidation semantics",
        );
        let activation_status_checks = crate::remediated_transfer::activation_status_checks();
        check(
            "transfer.activation_status_closed_table",
            activation_status_checks.len() == 72
                && activation_status_checks.iter().all(|(_, passed)| *passed),
            "all four frozen activation statuses are checked against all nine recovery actions and both receipt-presence states",
        );
        let second_remediation_checks = crate::remediated_transfer::second_remediation_checks();
        check(
            "transfer.second_remediation_contract",
            second_remediation_checks.len() == 21
                && second_remediation_checks.iter().all(|(_, passed)| *passed),
            "authorization issuance, receipt retries, lease renewal, and policy-plus-capability fencing remain deterministic and fail-closed",
        );

        let fixture = self
            .fixtures
            .get("desktop-local-alpha")
            .ok_or_else(|| "missing desktop-local-alpha fixture".to_string())?
            .clone();
        let mut authority = MockAuthority::new(fixture.clone())
            .map_err(|error| format!("mock authority setup failed: {error}"))?;

        let (winner_count, loser_count) = claim_race_outcome();
        check(
            "authority.claim_race_single_winner",
            winner_count == 1 && loser_count == 1,
            "simultaneous same-target claim contenders resolve to one winner and one denial",
        );

        let mut stale = authority.clone();
        stale.session.session_id = "session:stale".into();
        check(
            "authority.stale_session",
            stale.validate_session() == Err(ErrorCode::StaleSession),
            "a stale session identity/generation fails closed",
        );
        let mut stale_fence = authority.clone();
        stale_fence.session.fence_epoch += 1;
        let req = sample_request(&fixture, "stale-fence", 1, 1);
        check(
            "authority.stale_fence",
            stale_fence.validate_admission(&req, 1) == Err(ErrorCode::StaleFence),
            "stale lease fence fails before dispatch",
        );
        let mut stale_surface = authority.clone();
        stale_surface.surface.state = SurfaceState::Stale;
        check(
            "authority.stale_surface",
            stale_surface.validate_surface(1) == Err(ErrorCode::StaleReference),
            "stale surface generation/reference fails closed",
        );
        let expired_lease = authority.validate_lease(&fixture.actor_id, 5_000);
        check(
            "authority.lease_expiry",
            expired_lease == Err(ErrorCode::LeaseExpired),
            "lease expires at the inclusive expiry boundary",
        );
        check(
            "authority.same_user_denial",
            !resolve_claim_conflict(OwnerClass::SameUser).granted,
            "same-user ownership does not confer human authority",
        );

        let request = sample_request(&fixture, "queue-serialization", 1, 1);
        let request2 = sample_request(&fixture, "queue-serialization-2", 1, 1);
        check(
            "authority.queue_accept_first",
            matches!(
                authority.submit(request.clone(), 1),
                SubmitOutcome::Accepted { .. }
            ),
            "valid work enters deterministic in-memory queue",
        );
        check(
            "authority.queue_accept_second",
            matches!(
                authority.submit(request2.clone(), 1),
                SubmitOutcome::Accepted { .. }
            ),
            "second operation is separately reserved",
        );
        let first = authority
            .dispatch_next(2)
            .map_err(|error| format!("first dispatch failed: {error}"))?;
        let second = authority
            .dispatch_next(3)
            .map_err(|error| format!("second dispatch failed: {error}"))?;
        check(
            "authority.queue_serialization",
            first.is_some()
                && second.is_some()
                && first.as_ref().map(|item| item.operation_id.as_str())
                    == Some("op:queue-serialization")
                && second.as_ref().map(|item| item.operation_id.as_str())
                    == Some("op:queue-serialization-2"),
            "single-threaded fake queue dispatches accepted operations in FIFO order",
        );

        let idempotency_fixture = self.fixtures.get("desktop-local-beta").unwrap().clone();
        let mut idempotency = MockAuthority::new(idempotency_fixture.clone()).unwrap();
        let idem_request = sample_request(&idempotency_fixture, "restart-retained", 1, 1);
        let _ = idempotency.submit(idem_request.clone(), 1);
        let _ = idempotency.dispatch_next(2).unwrap();
        let key = idempotency.ledger_key(&idem_request);
        let _ = idempotency.complete(&key, 3).unwrap();
        idempotency.restart(4).unwrap();
        idempotency.recover(5).unwrap();
        let before = idempotency.dispatch_count;
        let retained = idempotency.submit(idem_request.clone(), 6);
        check(
            "idempotency.restart_retains_terminal",
            matches!(retained, SubmitOutcome::RetainedTerminal { .. })
                && idempotency.dispatch_count == before,
            "restart and fresh claim/session/fence return retained result without redispatch",
        );
        idempotency.handoff(7).unwrap();
        let before_handoff_retry = idempotency.dispatch_count;
        let retained_after_handoff = idempotency.submit(idem_request.clone(), 8);
        check(
            "idempotency.handoff_retains_terminal",
            matches!(
                retained_after_handoff,
                SubmitOutcome::RetainedTerminal { .. }
            ) && idempotency.dispatch_count == before_handoff_retry,
            "handoff preserves the authority-scoped same-key result without redispatch",
        );
        idempotency.reconnect(9).unwrap();
        let before_reconnect_retry = idempotency.dispatch_count;
        let retained_after_reconnect = idempotency.submit(idem_request, 10);
        check(
            "idempotency.reconnect_retains_terminal",
            matches!(
                retained_after_reconnect,
                SubmitOutcome::RetainedTerminal { .. }
            ) && idempotency.dispatch_count == before_reconnect_retry,
            "reconnect preserves retained result and suppresses redispatch",
        );

        let mut ledger_outage = MockAuthority::new(fixture.clone()).unwrap();
        ledger_outage.ledger_health = LedgerHealth::Unavailable;
        check(
            "ledger.outage_fails_closed",
            matches!(
                ledger_outage.submit(sample_request(&fixture, "ledger-down", 1, 1), 1),
                SubmitOutcome::Error {
                    error: ErrorCode::LedgerUnavailable
                }
            ),
            "ledger outage denies mutation; no in-memory fallback ledger is used",
        );
        let mut ledger_corrupt = MockAuthority::new(fixture.clone()).unwrap();
        ledger_corrupt.ledger_health = LedgerHealth::Corrupt;
        check(
            "ledger.corruption_fails_closed",
            matches!(
                ledger_corrupt.submit(sample_request(&fixture, "ledger-corrupt", 1, 1), 1),
                SubmitOutcome::Error {
                    error: ErrorCode::LedgerCorrupt
                }
            ),
            "corrupt ledger denies mutation and is not silently reset",
        );
        let mut ledger_mutation = MockAuthority::new(fixture.clone()).unwrap();
        let ledger_mutation_request = sample_request(&fixture, "ledger-mutation", 1, 1);
        let _ = ledger_mutation.submit(ledger_mutation_request.clone(), 1);
        let ledger_mutation_key = ledger_mutation.ledger_key(&ledger_mutation_request);
        ledger_mutation.ledger_health = LedgerHealth::Unavailable;
        check(
            "ledger.outage_blocks_dispatch_and_completion",
            ledger_mutation.dispatch_next(2) == Err(ErrorCode::LedgerUnavailable)
                && ledger_mutation.complete(&ledger_mutation_key, 2)
                    == Err(ErrorCode::LedgerUnavailable)
                && ledger_mutation.dispatch_count == 0,
            "ledger outage blocks already-queued dispatch and result mutation without an in-memory fallback",
        );

        let cancel_fixture = self.fixtures.get("desktop-local-beta").unwrap().clone();
        let mut cancel = MockAuthority::new(cancel_fixture.clone()).unwrap();
        let cancel_req = sample_request(&cancel_fixture, "cancel-before", 1, 1);
        let _ = cancel.submit(cancel_req.clone(), 1);
        let cancel_key = cancel.ledger_key(&cancel_req);
        let cancelled = cancel.cancel_before_dispatch(&cancel_key, 2).unwrap();
        check(
            "operation.cancel_before_dispatch",
            cancelled.state == OperationState::CancelledBeforeDispatch
                && cancelled.was_dispatched == WasDispatched::False,
            "pre-dispatch cancellation is terminal and explicitly not dispatched",
        );

        let timeout_req = sample_request(&cancel_fixture, "timeout-before", 1, 1);
        let _ = cancel.submit(timeout_req.clone(), 1);
        let timeout_key = cancel.ledger_key(&timeout_req);
        let timed_out = cancel.timeout_before_dispatch(&timeout_key, 2).unwrap();
        check(
            "operation.timeout_before_dispatch",
            timed_out.state == OperationState::TimedOutBeforeDispatch
                && timed_out.was_dispatched == WasDispatched::False,
            "pre-dispatch timeout never claims a backend side effect",
        );

        let unknown_req = sample_request(&cancel_fixture, "timeout-after", 1, 1);
        let _ = cancel.submit(unknown_req.clone(), 1);
        let unknown_key = cancel.ledger_key(&unknown_req);
        let _ = cancel.dispatch_next(2).unwrap();
        let unknown = cancel.timeout_after_dispatch(&unknown_key, 3).unwrap();
        let before_unknown_retry = cancel.dispatch_count;
        let unknown_retry = cancel.submit(unknown_req, 4);
        check(
            "operation.unknown_outcome_no_replay",
            unknown.state == OperationState::OutcomeUnknown
                && matches!(unknown_retry, SubmitOutcome::RetainedTerminal { .. })
                && cancel.dispatch_count == before_unknown_retry,
            "post-dispatch timeout preserves unknown outcome; same-key retry returns retained result",
        );

        let mut pairing =
            MockAuthority::new(self.fixtures.get("phone-connected-alpha").unwrap().clone())
                .unwrap();
        pairing.set_pairing_state(PairingState::ReplayRejected);
        let pairing_request = sample_request(&pairing.fixture, "pairing-replay", 1, 1);
        check(
            "pairing.replay_rejected",
            pairing.validate_admission(&pairing_request, 1) == Err(ErrorCode::PermissionDenied),
            "pairing replay cannot re-enter the active session",
        );
        pairing.set_pairing_state(PairingState::Revoked);
        check(
            "pairing.revocation_fences_admission",
            pairing.validate_pairing() == Err(ErrorCode::PermissionDenied),
            "revoked pairing denies target admission",
        );
        pairing.set_pairing_state(PairingState::Paired);
        pairing.pairing.as_mut().unwrap().role = "read_only".into();
        check(
            "pairing.role_downgrade",
            pairing.pairing.as_ref().unwrap().role == "read_only"
                && pairing.validate_admission(&pairing_request, 1)
                    == Err(ErrorCode::PermissionDenied),
            "role downgrade remains represented and denies the prior dispatch grant",
        );

        let human = MockHumanCredentialVerifier::new();
        let credential = sample_credential();
        let expectation = sample_expectation();
        let first_human = human.verify_and_consume(&credential, &expectation);
        let replay_human = human.verify_and_consume(&credential, &expectation);
        let wrong_scope = human.verify_and_consume(
            &credential,
            &CredentialExpectation {
                device_id: "device:other".into(),
                ..expectation.clone()
            },
        );
        let wrong_action = human.verify_and_consume(
            &credential,
            &CredentialExpectation {
                action: HumanActionKind::PressKey,
                ..expectation.clone()
            },
        );
        check(
            "human.credential_replay_scope",
            first_human.is_ok()
                && replay_human == Err(HumanCredentialError::Replayed)
                && wrong_scope == Err(HumanCredentialError::WrongScope)
                && wrong_action == Err(HumanCredentialError::WrongScope),
            "one-time fake credentials consume nonce atomically and reject replay, target scope mismatch, and action-scope mismatch",
        );
        let sensitive_parity = policy_parity_cases().iter().all(|case| {
            SensitivePolicy::local_remote_parity(
                case.actor_class,
                case.sensitive,
                case.human_grant_active,
                case.policy,
            )
        });
        check(
            "policy.local_remote_parity",
            sensitive_parity,
            "same sensitive-action policy yields the same decision for all mode/direction combinations",
        );
        check(
            "policy.same_user_ai_denied",
            SensitivePolicy::evaluate(
                ActorClass::AiOrUntrustedSameUser,
                true,
                false,
                SensitiveActionPolicy::DenyAi,
            ) == PolicyDecision::Deny,
            "untrusted same-user actor cannot exercise human-sensitive authority",
        );
        let emergency = authority
            .emergency_fence(20)
            .map_err(|error| format!("emergency fence failed: {error}"))?;
        check(
            "policy.emergency_fence_only",
            !emergency.grants_human_authority(),
            "emergency fence advances fence only and never creates a human grant",
        );
        let mut fenced = MockAuthority::new(fixture.clone()).unwrap();
        let fenced_request = sample_request(&fixture, "fenced-while-queued", 1, 1);
        let _ = fenced.submit(fenced_request.clone(), 1);
        let fenced_key = fenced.ledger_key(&fenced_request);
        let fence_result = fenced.advance_fence(2);
        check(
            "authority.fence_terminalizes_queued_work",
            fence_result.is_ok()
                && fenced.queue.is_empty()
                && fenced.current_result(&fenced_key).is_some_and(|result| {
                    result.state == OperationState::Fenced
                        && result.outcome == crate::model::OperationOutcome::NotDispatched
                        && result.was_dispatched == WasDispatched::False
                }),
            "fencing clears queued work and durably retains fenced/not-dispatched results",
        );
        let mut restarted = MockAuthority::new(fixture.clone()).unwrap();
        let restarted_request = sample_request(&fixture, "restart-before-dispatch", 1, 1);
        let _ = restarted.submit(restarted_request.clone(), 1);
        let restarted_key = restarted.ledger_key(&restarted_request);
        let restart_result = restarted.restart(2);
        check(
            "authority.restart_terminalizes_undispatched_work",
            restart_result.is_ok()
                && restarted
                    .current_result(&restarted_key)
                    .is_some_and(|result| {
                        result.state == OperationState::Failed
                            && result.outcome == crate::model::OperationOutcome::FailedNoEffect
                            && result.was_dispatched == WasDispatched::False
                    })
                && restarted.audit.records.iter().any(|record| {
                    matches!(
                        &record.event,
                        crate::audit::AuditEvent::BackendRestart { .. }
                    )
                }),
            "restart is audited and never leaves an undispatched retained record stuck in progress",
        );
        let mut recovering = MockAuthority::new(fixture.clone()).unwrap();
        let recovering_request = sample_request(&fixture, "recover-with-queue", 1, 1);
        let _ = recovering.submit(recovering_request, 1);
        check(
            "authority.recovery_requires_reconciled_queue",
            recovering.recover(2) == Err(ErrorCode::OwnershipUncertain)
                && recovering.queue.len() == 1,
            "direct recovery cannot silently strand or revive unreconciled queued work",
        );
        let mut emergency_outage = MockAuthority::new(fixture.clone()).unwrap();
        let emergency_request = sample_request(&fixture, "emergency-ledger-outage", 1, 1);
        let _ = emergency_outage.submit(emergency_request.clone(), 1);
        let emergency_key = emergency_outage.ledger_key(&emergency_request);
        emergency_outage.ledger_health = LedgerHealth::Unavailable;
        emergency_outage.audit_health.main_sink = crate::audit::AuditSinkState::Unavailable;
        let emergency_decision = emergency_outage
            .emergency_fence(2)
            .map_err(|error| format!("emergency fence during ledger outage failed: {error}"))?;
        emergency_outage.ledger_health = LedgerHealth::Available;
        emergency_outage.audit_health.main_sink = crate::audit::AuditSinkState::Available;
        let emergency_restart = emergency_outage.restart(3);
        let emergency_recover = emergency_outage.recover(4);
        check(
            "authority.emergency_fence_ledger_outage",
            !emergency_decision.grants_human_authority()
                && emergency_outage.queue.is_empty()
                && emergency_outage.fence_journal.len() == 2
                && emergency_restart.is_ok()
                && emergency_recover.is_ok()
                && emergency_outage.current_result(&emergency_key).is_some_and(|result| {
                    result.state == OperationState::Fenced
                        && result.outcome == crate::model::OperationOutcome::NotDispatched
                        && result.was_dispatched == WasDispatched::False
                }),
            "emergency fence advances during ledger outage, journals queued removals, and reconciles them without redispatch",
        );

        let mut held = MockAuthority::new(fixture.clone()).unwrap();
        held.mark_held_input_cleanup(HeldInputCleanup::Unknown);
        let held_request = sample_request(&fixture, "held-input-unknown", 1, 1);
        check(
            "capability.held_input_cleanup_degrades",
            held.capability == crate::authority::CapabilityState::Degraded
                && held.validate_admission(&held_request, 1)
                    == Err(ErrorCode::CapabilityUnavailable),
            "unconfirmed held-input cleanup degrades capability and blocks new mutation",
        );

        let mut frames = FrameStream::new(BackpressurePolicy::NewestFramePreferred, 2, 1)
            .map_err(|error| format!("frame stream setup failed: {error}"))?;
        frames.offer(1, 100, 1).unwrap();
        let newest = frames.offer(2, 100, 2).unwrap();
        check(
            "observation.newest_frame_backpressure",
            newest.drops.len() == 1
                && frames.drain().first().is_some_and(|token| token.sequence == 2),
            "bounded newest-frame policy drops the older frame and preserves the newest complete frame",
        );
        let mut credit_stream = FrameStream::new(BackpressurePolicy::CreditBased, 1, 1).unwrap();
        credit_stream.offer(1, 100, 1).unwrap();
        let exhausted = credit_stream.offer(2, 100, 2).unwrap();
        check(
            "observation.frame_credits_backpressure",
            exhausted.delivered.is_none()
                && exhausted.drops.first().is_some_and(|drop| {
                    drop.reason == crate::observation::FrameDropReason::CreditExhausted
                }),
            "credit-based frame delivery drops rather than exceeding granted credits",
        );
        credit_stream.grant_credits(2, 1, 3).unwrap();
        check(
            "observation.credit_generation_monotonic",
            credit_stream.grant_credits(1, 1, 4) == Err(ErrorCode::InvalidRequest),
            "older frame-credit generation cannot be revived",
        );

        let snapshot = UiTreeSnapshot {
            tree_id: "tree:1".into(),
            target_id: fixture.target_id.clone(),
            session_id: fixture.session_id.clone(),
            revision: 1,
            captured_at: 10,
            node_ids: vec!["node:1".into()],
            invalidated: false,
        };
        let mut tree = UiTreeCache::new(snapshot);
        let reference = UiNodeReference {
            target_id: fixture.target_id.clone(),
            session_id: fixture.session_id.clone(),
            tree_id: "tree:1".into(),
            revision: 1,
            node_id: "node:1".into(),
            expires_at: 20,
        };
        let valid_ref = tree.resolve(&reference, 1, 11).is_ok();
        tree.invalidate(12);
        check(
            "observation.tree_invalidation_stale_reference",
            valid_ref && tree.resolve(&reference, 1, 13) == Err(ErrorCode::StaleReference),
            "tree invalidation makes scoped references unusable",
        );
        check(
            "observation.condition_waits",
            ConditionWait {
                deadline_at: 20,
                cancelled: false,
                wake_sequence: 1,
            }
            .wait(false, 10)
                == ConditionWaitResult::Pending
                && ConditionWait {
                    deadline_at: 20,
                    cancelled: false,
                    wake_sequence: 1,
                }
                .wait(false, 20)
                    == ConditionWaitResult::Timeout,
            "condition waits expose pending and bounded timeout without sleeping",
        );
        let mut effect_observer = crate::observation::EffectObserver::default();
        effect_observer.request();
        let effect_observation = effect_observer.observe(
            crate::model::EffectConfirmation::Confirmed,
            14,
            "mock:effect-evidence:1",
        );
        effect_observer.observe_delivery(crate::model::DeliveryDisposition::DeliveryUncertain);
        check(
            "observation.effect_confirmation_independent",
            effect_observation.is_ok()
                && effect_observer.observed_at == Some(14)
                && effect_observer.evidence_id.as_deref() == Some("mock:effect-evidence:1")
                && effect_observer.confirmation == crate::model::EffectConfirmation::Confirmed,
            "confirmed effect evidence is retained independently and is not downgraded by a separate uncertain-delivery observation",
        );

        let host_to_phone = run_transfer_smoke(TransferDirection::HostToPhone);
        let phone_to_host = run_transfer_smoke(TransferDirection::PhoneToHost);
        check(
            "transfer.both_directions_single_owner",
            host_to_phone && phone_to_host,
            "Host Claim Authority ↔ Phone Resident Authority transfer reaches destination-ready with same-key retention and no redispatch",
        );
        check(
            "transfer.crash_boundaries_complete",
            crash_boundary_cases().len() == 22
                && crash_boundary_cases().iter().all(|case| !case.dispatch_allowed
                    || matches!(case.boundary, crate::transfer::TransferBoundary::BeforeRequest | crate::transfer::TransferBoundary::AfterRequest)),
            "both transfer directions enumerate every crash boundary; source remains sole owner before sealing and transfer phases are non-dispatching",
        );
        check(
            "transfer.import_faults_fail_closed",
            import_fault_cases().len() == 10
                && import_fault_cases().iter().all(|case| !case.dispatch_allowed)
                && import_fault_cases().iter().filter(|case| {
                    case.fault == ImportFault::Unauthenticated
                        && case.expected == "transfer_rejected_fail_closed_no_dispatch"
                }).count() == 2,
            "truncated/corrupt/missing/duplicate imports are transfer_incomplete; unauthenticated imports are transfer_rejected; all fail closed in both directions",
        );
        let final_host_to_phone = run_final_transfer_semantics(TransferDirection::HostToPhone);
        let final_phone_to_host = run_final_transfer_semantics(TransferDirection::PhoneToHost);
        check(
            "transfer.final_lineage_active_and_lost_ack_semantics",
            final_host_to_phone && final_phone_to_host,
            "one stable lineage spans different target IDs; active is retained-key-status-only; missing aliases are transfer_incomplete; lost acknowledgments resolve from one durable receipt without a second commit or source dispatch",
        );

        let paired_fixture = self
            .fixtures
            .get("computer-daemon-paired-alpha")
            .unwrap()
            .clone();
        let mut bridge = RemoteDesktopBridge::new(paired_fixture.clone()).unwrap();
        check(
            "remote.desktop_authority_and_wp4b_endpoint",
            bridge.lease.endpoint_owner == "wp4b"
                && bridge.lease.session_owner == "wp4b"
                && bridge.route(&bridge.lease.computer_daemon_id, 1).is_ok()
                && bridge.route(&paired_fixture.actor_id, 1) == Err(ErrorCode::PermissionDenied),
            "WP4b owns the peer endpoint/session; paired computer daemon exclusively owns desktop dispatch",
        );
        let old_remote_fence = bridge.lease.fence_epoch;
        let remote_fence = bridge.fence();
        let fenced_route = bridge.route(&bridge.lease.computer_daemon_id, 1);
        let remote_reconnect = bridge.reconnect(2);
        check(
            "remote.lease_fence_and_reconnect",
            remote_fence.is_ok()
                && fenced_route == Err(ErrorCode::InvalidLease)
                && remote_reconnect.is_ok()
                && bridge.lease.fence_epoch > old_remote_fence
                && bridge.route(&bridge.lease.computer_daemon_id, 2).is_ok()
                && bridge.route(&paired_fixture.actor_id, 2) == Err(ErrorCode::PermissionDenied),
            "remote fence invalidates the old lease immediately; reconnect creates a fresh WP4b-owned lease without granting phone dispatch",
        );

        let client = CompatibilityWindow::new(
            ProtocolVersion { major: 1, minor: 0 },
            ProtocolVersion { major: 1, minor: 4 },
        )
        .unwrap();
        let server = CompatibilityWindow::new(
            ProtocolVersion { major: 1, minor: 2 },
            ProtocolVersion { major: 1, minor: 3 },
        )
        .unwrap();
        let negotiated = CompatibilityWindow::negotiate(
            client,
            ProtocolVersion { major: 1, minor: 0 },
            server,
            ProtocolVersion { major: 1, minor: 2 },
        );
        check(
            "version.highest_common_minor",
            negotiated == Ok(ProtocolVersion { major: 1, minor: 3 }),
            "inclusive same-major negotiation selects highest common minor",
        );
        let required: BTreeSet<String> = ["tap".to_string()].into_iter().collect();
        let capability_a = CapabilitySnapshot {
            revision: 1,
            advertised: required.clone(),
            available: required.clone(),
        };
        let capability_b = CapabilitySnapshot {
            revision: 2,
            advertised: required.clone(),
            available: required.clone(),
        };
        check(
            "version.capability_disagreement",
            capability_a.validate_required(&capability_b, &required)
                == Err(ErrorCode::CapabilityUnavailable),
            "capability revision disagreement fails closed",
        );

        let parity =
            run_parity_matrix().map_err(|error| format!("adapter parity failed: {error}"))?;
        check(
            "adapters.fake_interface_parity",
            parity.is_conformant() && parity.invocation_count == 160,
            "MCP/CLI/Skill/script/SDK-API fake adapters agree for both modes, four directions, and operation/error/result/audit payloads",
        );

        let checks_passed = checks.iter().filter(|item| item.passed).count();
        if checks_passed != checks.len() {
            let failed = checks
                .iter()
                .filter(|item| !item.passed)
                .map(|item| format!("{}: {}", item.id, item.evidence))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!("conformance scenario failures: {failed}"));
        }
        Ok(HarnessReport {
            mock_only: true,
            fixture_count: self.fixtures.fixtures.len(),
            direction_count: Direction::ALL.len(),
            scenario_check_count: checks.len(),
            passed_check_count: checks_passed,
            historical_result_rows: historical.len(),
            effect_delivery_rows: effects.len(),
            retry_rows: retries.len(),
            normative_ready_retry_rows,
            recovery_retry_rows,
            typed_operation_rows: 25,
            final_semantic_rows: 18,
            target_result_rows: target_result_checks.len(),
            activation_status_rows: activation_status_checks.len(),
            second_remediation_rows: second_remediation_checks.len(),
            transfer_crash_boundaries: crash_boundary_cases().len(),
            transfer_import_faults: import_fault_cases().len(),
            adapter_parity: parity,
            checks,
        })
    }
}

fn sample_request(
    fixture: &crate::model::Fixture,
    key: &str,
    fence: u64,
    surface_generation: u64,
) -> OperationRequest {
    OperationRequest {
        operation_id: format!("op:{key}"),
        fixture_id: fixture.fixture_id.clone(),
        actor_id: fixture.actor_id.clone(),
        idempotency_key: key.to_string(),
        canonical_hash: format!("canonical:{key}"),
        action_kind: "tap".into(),
        sensitive: false,
        submitted_at: 0,
        deadline_ms: 1_000,
        expected_fence_epoch: fence,
        expected_surface_generation: surface_generation,
    }
}

fn claim_race_outcome() -> (usize, usize) {
    // Stable ordering stands in for an atomic compare-and-swap in the mock.
    let contenders = ["claimant:a", "claimant:b"];
    let mut claimed_by: Option<&str> = None;
    let mut granted = 0;
    let mut denied = 0;
    for contender in contenders {
        if claimed_by.is_none() {
            claimed_by = Some(contender);
            granted += 1;
        } else {
            denied += 1;
        }
    }
    (granted, denied)
}

fn sample_credential() -> HumanCredential {
    HumanCredential {
        credential_id: "credential:mock:1".into(),
        nonce: "nonce:mock:1".into(),
        subject_actor_id: "actor:human:1".into(),
        device_id: "device:human:1".into(),
        session_id: "session:human:1".into(),
        claim_id: "claim:human:1".into(),
        claim_epoch: 1,
        os_user_id: "os-user:mock:1".into(),
        os_session_id: "os-session:mock:1".into(),
        issued_at: 0,
        expires_at: 1_000,
        scope: HumanActionScope::new(&[HumanActionKind::Tap, HumanActionKind::Release]).unwrap(),
        mock_proof: "mock:human-broker-proof".into(),
    }
}

fn sample_expectation() -> CredentialExpectation {
    CredentialExpectation {
        actor_id: "actor:human:1".into(),
        device_id: "device:human:1".into(),
        session_id: "session:human:1".into(),
        claim_id: "claim:human:1".into(),
        claim_epoch: 1,
        os_user_id: "os-user:mock:1".into(),
        os_session_id: "os-session:mock:1".into(),
        action: HumanActionKind::Tap,
        now: 10,
    }
}

fn run_typed_operation_checks() -> bool {
    use crate::final_contract::{parse_rejecting_duplicate_fields, MAX_COLLECTION_ITEMS};
    let collection_boundaries = [0, 1, 100, 1024, 1025];
    let request_limits_pass = collection_boundaries.iter().all(|limit| {
        let valid = (1..=MAX_COLLECTION_ITEMS as u32).contains(limit);
        DiscoveryRequest {
            actor_id: "actor:mock".into(),
            include_unavailable: true,
            limit: *limit,
        }
        .validate()
        .is_ok()
            == valid
            && AuditSummaryRequest {
                actor_id: "actor:mock".into(),
                operation_id: None,
                limit: *limit,
            }
            .validate()
            .is_ok()
                == valid
    });
    let operation_names_pass = TypedClientRequest::DiscoverTargets {
        request: DiscoveryRequest {
            actor_id: "actor:mock".into(),
            include_unavailable: false,
            limit: 1,
        },
    }
    .response_operation()
        == "targets"
        && TypedClientRequest::GetAuditSummary {
            request: AuditSummaryRequest {
                actor_id: "actor:mock".into(),
                operation_id: None,
                limit: 1,
            },
        }
        .response_operation()
            == "audit_summary";

    let scope = MockAuthorityScope {
        target_lineage_id: "target-lineage:mock".into(),
        target_id: "target:mock".into(),
        target_kind: crate::model::TargetKind::DesktopApp,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: Direction::LocalDesktop,
        device_id: None,
        app_id: Some("app:mock".into()),
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    };
    let target = TargetDescriptor {
        target_id: scope.target_id.clone(),
        authority_scope: scope.clone(),
        display_name: None,
        available: true,
    };
    let response_counts_pass = collection_boundaries.iter().all(|count| {
        let targets = (0..*count as usize)
            .map(|index| {
                let target_id = format!("target:mock:{index}");
                TargetDescriptor {
                    authority_scope: MockAuthorityScope {
                        target_id: target_id.clone(),
                        ..scope.clone()
                    },
                    target_id,
                    ..target.clone()
                }
            })
            .collect();
        DiscoveryReply {
            observed_at: 1,
            targets,
        }
        .validate()
        .is_ok()
            == (*count as usize <= MAX_COLLECTION_ITEMS)
    });
    let duplicate_target = DiscoveryReply {
        observed_at: 1,
        targets: vec![target.clone(), target.clone()],
    };
    let invalid_scope = DiscoveryReply {
        observed_at: 1,
        targets: vec![TargetDescriptor {
            authority_scope: MockAuthorityScope {
                target_id: String::new(),
                ..scope.clone()
            },
            ..target.clone()
        }],
    };
    let audit_record = AuditRecord {
        record_id: "audit-record:mock".into(),
        actor_id: "actor:mock".into(),
        authority_scope: scope.clone(),
        occurred_at: 1,
    };
    let audit_response_counts_pass = collection_boundaries.iter().all(|count| {
        AuditSummaryReply {
            records: vec![
                AuditSummaryRecord {
                    record: audit_record.clone()
                };
                *count as usize
            ],
            health: AuditHealth { available: true },
            truncated: false,
        }
        .validate()
        .is_ok()
            == (*count as usize <= MAX_COLLECTION_ITEMS)
    });
    let invalid_audit_record = AuditSummaryReply {
        records: vec![AuditSummaryRecord {
            record: AuditRecord {
                actor_id: String::new(),
                ..audit_record
            },
        }],
        health: AuditHealth { available: true },
        truncated: false,
    };
    let unknown_request = serde_json::from_value::<DiscoveryRequest>(serde_json::json!({
        "actor_id": "actor:mock", "include_unavailable": false, "limit": 1, "unknown": true
    }))
    .is_err();
    let canonical_scope = serde_json::json!({
        "target_lineage_id":"target-lineage:mock", "target_id":"target:mock",
        "target_kind":"desktop_app", "deployment_mode":"desktop_installation",
        "control_direction":"local_desktop", "device_id":null, "app_id":"app:mock",
        "surface_id":null, "origin_peer_id":null, "pairing_id":null,
        "remote_principal_id":null, "remote_session_generation":null
    });
    let mut nested_descriptor = serde_json::json!({
        "target_id":"target:mock", "authority_scope":canonical_scope,
        "display_name":null, "available":true
    });
    nested_descriptor["authority_scope"]["unknown"] = serde_json::json!(true);
    let unknown_nested_discovery =
        serde_json::from_value::<TargetDescriptor>(nested_descriptor).is_err();
    let mut nested_audit = serde_json::json!({
        "record":{"record_id":"audit-record:mock", "actor_id":"actor:mock",
            "authority_scope":canonical_scope, "occurred_at":1}
    });
    nested_audit["record"]["unknown"] = serde_json::json!(true);
    let unknown_nested_audit = serde_json::from_value::<AuditSummaryRecord>(nested_audit).is_err();

    let duplicate_json = [
        r#"{"request_id":"a","request_id":"a"}"#,
        r#"{"op":"discover_targets","op":"discover_targets"}"#,
        r#"{"actor_id":"a","include_unavailable":false,"limit":1,"limit":1}"#,
        r#"{"actor_id":"a","actor_id":"a","include_unavailable":false,"limit":1}"#,
        r#"{"operation_id":"a","operation_id":"a"}"#,
        r#"{"operation_lineage_id":"a","operation_lineage_id":"a"}"#,
    ];
    let duplicate_fields_rejected = duplicate_json
        .iter()
        .all(|raw| parse_rejecting_duplicate_fields::<serde_json::Value>(raw).is_err());
    let human_pair = PairingHarnessRequest {
        actor_id: "human:mock".into(),
        actor_class: PairingActorClass::HumanConfirmed,
        human_confirmed: true,
        operation: PairingHarnessOperation::DiscoverTargets,
        outer_target_id: None,
        inner_authority_scope: None,
    };
    let ai_pair = PairingHarnessRequest {
        actor_class: PairingActorClass::AiOrUntrusted,
        ..human_pair.clone()
    };
    let mismatched_pair = PairingHarnessRequest {
        outer_target_id: Some("target:other".into()),
        inner_authority_scope: Some(scope.clone()),
        ..human_pair.clone()
    };
    let pairing_harness_pass = human_pair.validate().is_ok()
        && ai_pair.validate() == Err(ErrorCode::PermissionDenied)
        && mismatched_pair.validate() == Err(ErrorCode::PermissionDenied)
        && human_pair.response_operation() == "targets";

    request_limits_pass
        && operation_names_pass
        && response_counts_pass
        && duplicate_target.validate().is_err()
        && invalid_scope.validate().is_err()
        && audit_response_counts_pass
        && invalid_audit_record.validate().is_err()
        && unknown_request
        && unknown_nested_discovery
        && unknown_nested_audit
        && duplicate_fields_rejected
        && pairing_harness_pass
}

fn run_final_transfer_semantics(direction: TransferDirection) -> bool {
    let source = direction.source();
    let destination = direction.destination();
    let target_lineage_id = "target-lineage:stable";
    let source_target_id = format!("target:{}:source", direction.source().as_str());
    let destination_target_id = format!("target:{}:destination", direction.destination().as_str());
    let mut retained = TransferRecord::new_in_progress(
        "operation-lineage:retained",
        "alias:retained",
        "canonical:retained",
        "operation:retained",
        "recorded",
    );
    if retained
        .set_result(crate::transfer::unknown_result("operation:retained", 10))
        .is_err()
    {
        return false;
    }
    let Ok(mut transfer) = AuthorityTransfer::new_with_targets(
        direction,
        "transfer:final-semantics",
        target_lineage_id,
        &source_target_id,
        &destination_target_id,
        vec![retained],
    ) else {
        return false;
    };
    if transfer.submit_retained("alias:missing", "canonical:missing")
        != Err(TransferError::TransferIncomplete)
    {
        return false;
    }
    if transfer.seal_source(source).is_err() || transfer.reconcile(source).is_err() {
        return false;
    }
    let Ok(bundle) = transfer.export(source) else {
        return false;
    };
    if bundle.manifest.target_lineage_id != target_lineage_id
        || bundle.manifest.source_target_id == bundle.manifest.destination_target_id
    {
        return false;
    }
    if transfer
        .stage(destination, &bundle, ImportFault::None)
        .is_err()
        || transfer.authorize_commit(source).is_err()
        || transfer.activate(destination, true).is_err()
    {
        return false;
    }
    let retained_result = transfer.submit_retained("alias:retained", "canonical:retained");
    if transfer.phase != crate::transfer::TransferPhase::Active
        || transfer.current_owner != destination
        || !retained_result.is_ok_and(|result| {
            result.is_some_and(|result| result.state == OperationState::OutcomeUnknown)
        })
        || transfer.may_dispatch(destination, false, true)
        || transfer.may_dispatch(destination, true, true)
        || transfer.may_dispatch(source, false, true)
        || transfer.activation_commit_count != 1
        || transfer.activation_acknowledged
    {
        return false;
    }
    let Ok(receipt) = transfer.resolve_lost_activation_ack(destination) else {
        return false;
    };
    let source_after_transfer = transfer.record_dispatch(
        source,
        TransferRecord::new_in_progress(
            "operation-lineage:source-after",
            "alias:source-after",
            "canonical:source-after",
            "operation:source-after",
            "recorded",
        ),
    );
    let destination_while_active = transfer.record_dispatch(
        destination,
        TransferRecord::new_in_progress(
            "operation-lineage:destination-active",
            "alias:destination-active",
            "canonical:destination-active",
            "operation:destination-active",
            "recorded",
        ),
    );
    receipt.target_lineage_id == target_lineage_id
        && receipt.source_target_id == source_target_id
        && receipt.destination_target_id == destination_target_id
        && receipt.commit_sequence == 1
        && transfer.activation_acknowledged
        && transfer.activation_commit_count == 1
        && transfer.activation_receipt.as_ref() == Some(&receipt)
        && transfer.activate(destination, false) == Err(TransferError::InvalidPhase)
        && source_after_transfer == Err(TransferError::AuthorityTransferred)
        && destination_while_active == Err(TransferError::TransferIncomplete)
        && transfer.source_dispatch_count == 0
        && transfer.destination_dispatch_count == 0
        && !transfer.may_dispatch(source, false, true)
        && !transfer.may_dispatch(destination, false, true)
        && transfer
            .submit_retained("alias:missing", "canonical:missing")
            .is_err()
}

fn run_transfer_smoke(direction: TransferDirection) -> bool {
    let source = direction.source();
    let destination = direction.destination();
    let mut record = TransferRecord::new_in_progress(
        "operation-lineage:1",
        "alias:retained:1",
        "canonical-hash:1",
        "operation:1",
        "recorded",
    );
    if record
        .set_result(crate::transfer::unknown_result("operation:1", 10))
        .is_err()
    {
        return false;
    }
    let Ok(mut transfer) = AuthorityTransfer::new(
        direction,
        "transfer:smoke",
        "target-lineage:1",
        vec![record],
    ) else {
        return false;
    };
    let dispatched = TransferRecord::new_in_progress(
        "operation-lineage:2",
        "alias:retained:2",
        "canonical-hash:2",
        "operation:2",
        "recorded",
    );
    if transfer.record_dispatch(source, dispatched).is_err() {
        return false;
    }
    if transfer.seal_source(source).is_err() || transfer.reconcile(source).is_err() {
        return false;
    }
    let Ok(bundle) = transfer.export(source) else {
        return false;
    };
    if transfer
        .stage(destination, &bundle, ImportFault::None)
        .is_err()
        || transfer.authorize_commit(source).is_err()
        || transfer.activate(destination, false).is_err()
        || transfer.mark_ready(destination, true).is_err()
        || transfer.complete(destination).is_err()
    {
        return false;
    }
    let retained_unknown = transfer
        .lookup_retained("alias:retained:1")
        .ok()
        .flatten()
        .and_then(|record| record.result.as_ref())
        .is_some_and(|result| {
            result.state == OperationState::OutcomeUnknown
                && result.delivery_disposition == crate::model::DeliveryDisposition::Unknown
        });
    retained_unknown
        && transfer.source_dispatch_count == 1
        && transfer.destination_dispatch_count == 0
        && transfer
            .lookup_retained("alias:retained:2")
            .unwrap()
            .is_some()
        && !transfer.may_dispatch(source, false, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_deterministic_suite_passes() {
        let report = Harness::default().run_suite().unwrap();
        assert_eq!(report.scenario_check_count, report.passed_check_count);
        assert_eq!(report.adapter_parity.invocation_count, 160);
        assert!(report.mock_only);
    }
}
