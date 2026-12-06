use mgo_core::{
    peer_ports::{
        AuthenticateReply, AuthorizeRemoteRequest, CommitActivationRequest,
        DestinationReadyRequest, IssueRemoteLeaseRequest, NegotiateReply, PeerAuditContext,
        PeerBridgeError, PeerBridgeOperation, PeerBridgeReply, PeerBridgeRequest,
        PeerSessionHandle, RemotePrincipalRequest, RenewRemoteLeaseRequest,
        RevokeRemoteLeaseRequest, SecretProof,
    },
    phase1::{
        action::{
            ActionPayload, DispatchAcceptance, DispatchReceipt, HeldInputKind, InputCleanupOutcome,
            InputCleanupResult,
        },
        capability::{EvidenceKind, EvidenceReference, Sha256},
        claim::ClaimScope,
        delivery::{
            AuthorityTransferStage, DeliveryDisposition, DestinationAuthorityState,
            EffectConfirmation, RetryDisposition, RetryKeyMode, retry_decision,
        },
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::{ContractError, ErrorCode},
        human::{ActorClass, ActorIdentity},
        idempotency::{
            CanonicalRequestHash, DispatchIntent, IdempotencyRecord, IdempotencyRecordState,
            OriginalOperationScope,
        },
        identity::{
            ActorId, AppId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, CorrelationId,
            DaemonInstanceId, DeviceId, FenceEpoch, GrantId, IdempotencyAliasId, IdempotencyKey,
            LeaseId, OperationId, OperationLineageId, OsSessionId, OsUserId, PairingId, PeerId,
            RemotePrincipalId, RequestId, SessionGeneration, SessionId, SurfaceId, TargetId,
            TargetLineageId, TimestampMs, TransferId, TransportGeneration, UiGeneration,
        },
        interface::{HarnessOperation, HarnessRequest, InterfaceAuditContext, InterfaceKind},
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        target::{
            RemoteLease, TargetAction, TargetCancelRequest, TargetCancellation,
            TargetCapabilitySnapshot, TargetClaimScope, TargetDiscoveryEvent, TargetFenceRequest,
            TargetHumanGrant, TargetObservation, TargetOperationResult, TargetPolicySnapshot,
            TargetSession, TargetSessionState,
        },
        transfer::{
            ActivationAuthorization, ActivationReceipt, DestinationAliasAuthorization,
            DestinationAliasResolution, DestinationGenerationEvidence, DestinationReadinessReceipt,
            DestinationRetryIdentity, DirectionalTransferGrant, IdempotencyAlias,
            SourceSealReceipt, TransferAbortProof, TransferAuthenticationContext,
            TransferAuthenticator, TransferEndpoint, TransferLedgerOwner, TransferManifest,
            TransferOrientation, TransferPhase, TransferRecord, TransferRecoveryAction,
            TransferredOperationRecord, compute_manifest_hash, compute_transferred_record_hash,
            resolve_destination_alias_with_record, validate_transfer_alias,
        },
        version::SchemaVersion,
    },
};

fn evidence() -> EvidenceReference {
    EvidenceReference {
        evidence_id: mgo_core::phase1::identity::EvidenceId::new("evidence-rescope").unwrap(),
        kind: EvidenceKind::MockContract,
        source: "deterministic-rescope".to_string(),
        source_version: "1".to_string(),
        observed_at: TimestampMs(15),
        hash: Sha256::from_bytes([3; 32]),
        interpretation: "Contract-only observation.".to_string(),
    }
}

fn scope(direction: ControlDirection) -> AuthorityScope {
    let (target_kind, device_id, app_id, surface_id) = match direction {
        ControlDirection::LocalDesktop | ControlDirection::ConnectedComputer => (
            TargetKind::DesktopApp,
            None,
            Some(AppId::new("app-a").unwrap()),
            None,
        ),
        ControlDirection::ConnectedPhone => (
            TargetKind::ConnectedPhone,
            Some(DeviceId::new("device-a").unwrap()),
            None,
            None,
        ),
        ControlDirection::LocalPhone => (
            TargetKind::PhoneAppSurface,
            None,
            Some(AppId::new("app-a").unwrap()),
            Some(SurfaceId::new("surface-a").unwrap()),
        ),
    };
    let deployment_mode = direction.deployment_mode();
    AuthorityScope {
        target_lineage_id: TargetLineageId::new("lineage-a").unwrap(),
        target_id: TargetId::new("target-a").unwrap(),
        target_kind,
        deployment_mode,
        control_direction: direction,
        device_id,
        app_id,
        surface_id,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn claim_scope() -> ClaimScope {
    ClaimScope {
        device_id: DeviceId::new("device-a").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        daemon_instance_id: DaemonInstanceId::new("daemon-a").unwrap(),
        os_user_id: OsUserId::new("user-a").unwrap(),
        os_session_id: OsSessionId::new("login-a").unwrap(),
        transport_generation: TransportGeneration::new(2),
    }
}

fn original_scope(authority: AuthorityScope) -> OriginalOperationScope {
    let claim_scope = authority.device_id.as_ref().map(|device_id| {
        let mut claim = claim_scope();
        claim.device_id = device_id.clone();
        claim.claim_epoch = ClaimEpoch::new(4);
        claim
    });
    let session_generation = authority
        .remote_session_generation
        .unwrap_or_else(|| SessionGeneration::new(1));
    OriginalOperationScope {
        authority,
        actor_id: ActorId::new("actor-a").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_scope,
        session_id: SessionId::new("session-original").unwrap(),
        session_generation,
        fence_epoch: FenceEpoch::new(9),
    }
}

fn result_for(
    state: OperationState,
    outcome: OperationOutcome,
    was_dispatched: WasDispatched,
) -> OperationResult {
    let terminal = state.is_terminal();
    OperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174101").unwrap(),
        device_id: DeviceId::new("device-a").unwrap(),
        session_id: SessionId::new("session-original").unwrap(),
        claim_id: ClaimId::new("claim-a").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        fence_epoch: FenceEpoch::new(9),
        actor_id: ActorId::new("actor-a").unwrap(),
        state,
        outcome,
        was_dispatched,
        effect_confirmation: if state == OperationState::OutcomeUnknown {
            EffectConfirmation::Unknown
        } else {
            match was_dispatched {
                WasDispatched::False | WasDispatched::True => EffectConfirmation::NotRequested,
                WasDispatched::Unknown => EffectConfirmation::Unknown,
            }
        },
        delivery_disposition: if state == OperationState::OutcomeUnknown {
            DeliveryDisposition::Unknown
        } else {
            match was_dispatched {
                WasDispatched::False => DeliveryDisposition::NotDelivered,
                WasDispatched::True => DeliveryDisposition::DeliveredUnverified,
                WasDispatched::Unknown => DeliveryDisposition::Unknown,
            }
        },
        lease_invalidated: false,
        error: None,
        evidence: None,
        accepted_at: TimestampMs(10),
        dispatched_at: (was_dispatched == WasDispatched::True).then_some(TimestampMs(12)),
        finished_at: terminal.then_some(TimestampMs(20)),
        reconciled_at: (state == OperationState::OutcomeUnknown).then_some(TimestampMs(30)),
    }
}

fn target_result_for(
    scope: AuthorityScope,
    state: OperationState,
    outcome: OperationOutcome,
    was_dispatched: WasDispatched,
) -> TargetOperationResult {
    let result = result_for(state, outcome, was_dispatched);
    TargetOperationResult {
        schema_version: result.schema_version,
        authority_scope: scope,
        session_id: result.session_id,
        claim_id: result.claim_id,
        claim_epoch: result.claim_epoch,
        fence_epoch: result.fence_epoch,
        actor_id: result.actor_id,
        operation_id: result.operation_id,
        state: result.state,
        outcome: result.outcome,
        was_dispatched: result.was_dispatched,
        effect_confirmation: result.effect_confirmation,
        delivery_disposition: result.delivery_disposition,
        lease_invalidated: result.lease_invalidated,
        error: result.error,
        evidence: result.evidence,
        accepted_at: result.accepted_at,
        dispatched_at: result.dispatched_at,
        finished_at: result.finished_at,
        reconciled_at: result.reconciled_at,
    }
}

#[test]
fn target_results_enforce_full_observation_delivery_and_time_semantics() {
    let base = target_result_for(
        scope(ControlDirection::LocalDesktop),
        OperationState::Completed,
        OperationOutcome::Completed,
        WasDispatched::True,
    );
    base.validate().unwrap();

    for effect in [
        EffectConfirmation::Confirmed,
        EffectConfirmation::NotObserved,
        EffectConfirmation::Contradicted,
    ] {
        let mut missing_evidence = base.clone();
        missing_evidence.effect_confirmation = effect;
        assert!(missing_evidence.validate().is_err(), "{effect:?}");
        let mut evidenced = missing_evidence;
        evidenced.evidence = Some(evidence());
        if effect == EffectConfirmation::Confirmed {
            evidenced.delivery_disposition = DeliveryDisposition::DeliveredVerified;
        }
        evidenced.validate().unwrap();
    }

    let mut contradictory = base.clone();
    contradictory.effect_confirmation = EffectConfirmation::Confirmed;
    contradictory.evidence = Some(evidence());
    assert!(contradictory.validate().is_err());
    contradictory.delivery_disposition = DeliveryDisposition::DeliveredVerified;
    contradictory.validate().unwrap();
    contradictory.effect_confirmation = EffectConfirmation::NotRequested;
    assert!(contradictory.validate().is_err());

    let mut no_dispatch_time = base.clone();
    no_dispatch_time.dispatched_at = None;
    assert!(no_dispatch_time.validate().is_err());
    let mut dispatch_before_acceptance = base.clone();
    dispatch_before_acceptance.dispatched_at = Some(TimestampMs(9));
    assert!(dispatch_before_acceptance.validate().is_err());
    let mut finish_before_dispatch = base.clone();
    finish_before_dispatch.finished_at = Some(TimestampMs(11));
    assert!(finish_before_dispatch.validate().is_err());
    let mut nonterminal_with_finish = base.clone();
    nonterminal_with_finish.state = OperationState::Dispatched;
    nonterminal_with_finish.outcome = OperationOutcome::Pending;
    assert!(nonterminal_with_finish.validate().is_err());
    let mut completed_without_finish = base.clone();
    completed_without_finish.finished_at = None;
    assert!(completed_without_finish.validate().is_err());
    let mut unjustified_reconciliation = base.clone();
    unjustified_reconciliation.reconciled_at = Some(TimestampMs(30));
    assert!(unjustified_reconciliation.validate().is_err());
    let mut reconciled_before_finish = target_result_for(
        base.authority_scope.clone(),
        OperationState::OutcomeUnknown,
        OperationOutcome::Unknown,
        WasDispatched::True,
    );
    reconciled_before_finish.reconciled_at = Some(TimestampMs(19));
    assert!(reconciled_before_finish.validate().is_err());
}

#[test]
fn delivery_uncertain_keeps_adapter_dispatch_and_backend_delivery_independent() {
    let mut uncertain = target_result_for(
        scope(ControlDirection::LocalPhone),
        OperationState::Failed,
        OperationOutcome::Unknown,
        WasDispatched::True,
    );
    uncertain.delivery_disposition = DeliveryDisposition::DeliveryUncertain;
    uncertain.effect_confirmation = EffectConfirmation::Unknown;
    uncertain.validate().unwrap();

    let mut undelivered = target_result_for(
        scope(ControlDirection::LocalDesktop),
        OperationState::Accepted,
        OperationOutcome::Pending,
        WasDispatched::False,
    );
    undelivered.delivery_disposition = DeliveryDisposition::DeliveryUncertain;
    undelivered.validate().unwrap();
}

#[test]
fn activation_status_replies_have_a_closed_status_recovery_table() {
    use TransferRecoveryAction::*;
    use mgo_core::phase1::transfer::{ActivationStatus, ActivationStatusReply};

    let manifest = manifest(false);
    let transfer_id = manifest.transfer_id.clone();
    let committed_receipt = activation_receipt(&manifest);
    let allowed = [
        (ActivationStatus::NotAuthorized, ResumeSourceSeal),
        (ActivationStatus::NotAuthorized, ReconcileAndExport),
        (ActivationStatus::NotAuthorized, ResumeCompleteExport),
        (ActivationStatus::NotAuthorized, ResumeStagingSameManifest),
        (ActivationStatus::OutcomeUnknown, ResolveActivationCommit),
        (
            ActivationStatus::Committed,
            RevalidateDestinationBeforeReady,
        ),
        (ActivationStatus::Committed, DestinationAuthority),
        (
            ActivationStatus::Aborted,
            ResumeSourceOnlyWithProofNoActivation,
        ),
    ];
    for (status, recovery_action) in allowed {
        let reply = ActivationStatusReply {
            transfer_id: transfer_id.clone(),
            status,
            receipt: None,
            recovery_action,
        };
        if status == ActivationStatus::Committed {
            assert!(reply.validate().is_err());
            ActivationStatusReply {
                receipt: Some(committed_receipt.clone()),
                ..reply
            }
            .validate()
            .unwrap();
        } else {
            reply.validate().unwrap();
        }
    }
    for (status, recovery_action) in [
        (ActivationStatus::NotAuthorized, ResolveActivationCommit),
        (ActivationStatus::NotAuthorized, DestinationAuthority),
        (ActivationStatus::OutcomeUnknown, ResumeSourceSeal),
        (ActivationStatus::Aborted, ReconcileAndExport),
        (ActivationStatus::Committed, ResolveActivationCommit),
    ] {
        assert!(
            ActivationStatusReply {
                transfer_id: transfer_id.clone(),
                status,
                receipt: None,
                recovery_action,
            }
            .validate()
            .is_err()
        );
    }
}

#[test]
fn domain_scope_vectors_cover_both_modes_all_directions_and_remote_context() {
    assert_eq!(DeploymentMode::ALL.len(), 2);
    assert_eq!(ControlDirection::ALL.len(), 4);
    for direction in ControlDirection::ALL {
        let mut value = scope(direction);
        value.validate().unwrap();
        assert_eq!(value.deployment_mode, direction.deployment_mode());

        value.origin_peer_id = Some(PeerId::new("peer-remote").unwrap());
        value.pairing_id = Some(PairingId::new("pairing-a").unwrap());
        value.remote_principal_id = Some(RemotePrincipalId::new("principal-a").unwrap());
        value.remote_session_generation = Some(SessionGeneration::new(2));
        value.validate().unwrap();

        // Target discovery may precede a remote session, but a durable original
        // operation scope must retain the authenticated session generation.
        value.remote_session_generation = None;
        value.validate().unwrap();
        assert_eq!(
            original_scope(value).validate(),
            Err(ContractError::InvalidScope)
        );
    }
}

#[test]
fn historical_result_table_and_delivery_effect_deltas_are_exhaustive() {
    let valid_rows = [
        (
            OperationState::Accepted,
            OperationOutcome::Pending,
            WasDispatched::False,
        ),
        (
            OperationState::Queued,
            OperationOutcome::Pending,
            WasDispatched::False,
        ),
        (
            OperationState::Dispatched,
            OperationOutcome::Pending,
            WasDispatched::True,
        ),
        (
            OperationState::Completed,
            OperationOutcome::Completed,
            WasDispatched::True,
        ),
        (
            OperationState::Failed,
            OperationOutcome::FailedNoEffect,
            WasDispatched::False,
        ),
        (
            OperationState::Failed,
            OperationOutcome::FailedNoEffect,
            WasDispatched::True,
        ),
        (
            OperationState::Failed,
            OperationOutcome::PartialEffect,
            WasDispatched::True,
        ),
        (
            OperationState::Failed,
            OperationOutcome::Unknown,
            WasDispatched::Unknown,
        ),
        (
            OperationState::Failed,
            OperationOutcome::Unknown,
            WasDispatched::True,
        ),
        (
            OperationState::CancelRequested,
            OperationOutcome::Pending,
            WasDispatched::False,
        ),
        (
            OperationState::CancelRequested,
            OperationOutcome::Pending,
            WasDispatched::True,
        ),
        (
            OperationState::CancelledBeforeDispatch,
            OperationOutcome::NotDispatched,
            WasDispatched::False,
        ),
        (
            OperationState::CancelledByBackend,
            OperationOutcome::FailedNoEffect,
            WasDispatched::True,
        ),
        (
            OperationState::CancelledByBackend,
            OperationOutcome::PartialEffect,
            WasDispatched::True,
        ),
        (
            OperationState::CancelledByBackend,
            OperationOutcome::Completed,
            WasDispatched::True,
        ),
        (
            OperationState::CancelledByBackend,
            OperationOutcome::Unknown,
            WasDispatched::True,
        ),
        (
            OperationState::TimedOutBeforeDispatch,
            OperationOutcome::NotDispatched,
            WasDispatched::False,
        ),
        (
            OperationState::Fenced,
            OperationOutcome::NotDispatched,
            WasDispatched::False,
        ),
        (
            OperationState::OutcomeUnknown,
            OperationOutcome::Unknown,
            WasDispatched::Unknown,
        ),
        (
            OperationState::OutcomeUnknown,
            OperationOutcome::Unknown,
            WasDispatched::True,
        ),
    ];
    assert_eq!(valid_rows.len(), 20);
    for state in OperationState::ALL {
        for outcome in OperationOutcome::ALL {
            for was_dispatched in [
                WasDispatched::False,
                WasDispatched::True,
                WasDispatched::Unknown,
            ] {
                let result = result_for(state, outcome, was_dispatched);
                assert_eq!(
                    result.validate().is_ok(),
                    valid_rows.contains(&(state, outcome, was_dispatched)),
                    "unexpected historical row {state:?}/{outcome:?}/{was_dispatched:?}"
                );
            }
        }
    }

    for effect in EffectConfirmation::ALL {
        for delivery in DeliveryDisposition::ALL {
            for with_evidence in [false, true] {
                let mut result = result_for(
                    OperationState::Completed,
                    OperationOutcome::Completed,
                    WasDispatched::True,
                );
                result.effect_confirmation = effect;
                result.delivery_disposition = delivery;
                result.evidence = with_evidence.then(evidence);
                let expected = matches!(
                    delivery,
                    DeliveryDisposition::DeliveryUncertain
                        | DeliveryDisposition::DeliveredUnverified
                        | DeliveryDisposition::DeliveredVerified
                        | DeliveryDisposition::Unknown
                ) && (!effect.requires_observation_evidence() || with_evidence)
                    && ((effect == EffectConfirmation::Confirmed)
                        == (delivery == DeliveryDisposition::DeliveredVerified));
                assert_eq!(
                    result.validate().is_ok(),
                    expected,
                    "unexpected delivery/effect row {effect:?}/{delivery:?}/evidence={with_evidence}"
                );
            }
        }
    }
}

#[test]
fn retry_decision_table_is_exhaustive_and_never_redispatches_same_key() {
    let mut normative_rows = 0;
    let mut total_rows = 0;
    for delivery in DeliveryDisposition::ALL {
        for key_mode in [
            RetryKeyMode::SameKeySamePayload,
            RetryKeyMode::SameKeyDifferentPayload,
            RetryKeyMode::NewKey,
        ] {
            for stage in [
                AuthorityTransferStage::BeforeTransfer,
                AuthorityTransferStage::DuringTransfer,
                AuthorityTransferStage::AfterTransfer,
            ] {
                for destination_state in DestinationAuthorityState::ALL {
                    let decision = retry_decision(delivery, key_mode, stage, destination_state);
                    total_rows += 1;
                    if stage == AuthorityTransferStage::AfterTransfer
                        && destination_state == DestinationAuthorityState::Ready
                    {
                        normative_rows += 1;
                    }
                    assert!(
                        !decision.redispatch_allowed
                            || matches!(
                                (delivery, key_mode, stage, destination_state),
                                (
                                    DeliveryDisposition::NotDelivered,
                                    RetryKeyMode::NewKey,
                                    AuthorityTransferStage::BeforeTransfer,
                                    _
                                ) | (
                                    DeliveryDisposition::NotDelivered,
                                    RetryKeyMode::NewKey,
                                    AuthorityTransferStage::AfterTransfer,
                                    DestinationAuthorityState::Ready
                                )
                            )
                    );
                    match key_mode {
                        RetryKeyMode::SameKeyDifferentPayload
                            if stage == AuthorityTransferStage::AfterTransfer
                                && destination_state
                                    == DestinationAuthorityState::ImportIncomplete =>
                        {
                            assert_eq!(decision.disposition, RetryDisposition::TransferIncomplete);
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::SameKeyDifferentPayload => {
                            assert_eq!(
                                decision.disposition,
                                if stage == AuthorityTransferStage::DuringTransfer {
                                    RetryDisposition::MutationDisabledDuringTransfer
                                } else {
                                    RetryDisposition::IdempotencyConflict
                                }
                            );
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::SameKeySamePayload
                            if stage == AuthorityTransferStage::DuringTransfer =>
                        {
                            assert_eq!(
                                decision.disposition,
                                RetryDisposition::MutationDisabledDuringTransfer
                            );
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::SameKeySamePayload
                            if stage == AuthorityTransferStage::AfterTransfer
                                && destination_state
                                    == DestinationAuthorityState::ImportIncomplete =>
                        {
                            assert_eq!(decision.disposition, RetryDisposition::TransferIncomplete);
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::SameKeySamePayload => {
                            assert_eq!(
                                decision.disposition,
                                if delivery == DeliveryDisposition::NotDelivered {
                                    RetryDisposition::ReturnRetained
                                } else {
                                    RetryDisposition::ObserveAndReconcile
                                }
                            );
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::NewKey if stage == AuthorityTransferStage::DuringTransfer => {
                            assert_eq!(
                                decision.disposition,
                                RetryDisposition::MutationDisabledDuringTransfer
                            );
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::NewKey
                            if stage == AuthorityTransferStage::AfterTransfer
                                && destination_state
                                    == DestinationAuthorityState::ImportIncomplete =>
                        {
                            assert_eq!(decision.disposition, RetryDisposition::TransferIncomplete);
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::NewKey
                            if stage == AuthorityTransferStage::AfterTransfer
                                && destination_state == DestinationAuthorityState::Active =>
                        {
                            assert_eq!(
                                decision.disposition,
                                RetryDisposition::MutationDisabledDuringTransfer
                            );
                            assert!(!decision.redispatch_allowed);
                        }
                        RetryKeyMode::NewKey if delivery == DeliveryDisposition::NotDelivered => {
                            assert_eq!(decision.disposition, RetryDisposition::AdmitNewOperation);
                            assert!(decision.redispatch_allowed);
                        }
                        RetryKeyMode::NewKey => {
                            assert_eq!(decision.disposition, RetryDisposition::ObserveAndReconcile);
                            assert!(!decision.redispatch_allowed);
                        }
                    }
                }
            }
        }
    }
    assert_eq!(normative_rows, 15);
    assert_eq!(total_rows, 135);
}

fn endpoint(authority: AuthorityScope, peer_id: &str, epoch: u64) -> TransferEndpoint {
    TransferEndpoint {
        target_id: authority.target_id.clone(),
        authority_scope: authority,
        epoch,
        peer_id: PeerId::new(peer_id).unwrap(),
    }
}

fn transferred_record(authority: AuthorityScope) -> TransferredOperationRecord {
    let original = original_scope(authority.clone());
    let source_authority_scope = authority.clone();
    let record = IdempotencyRecord {
        device_id: authority.device_id.clone(),
        actor_id: original.actor_id.clone(),
        original_scope: original.clone(),
        idempotency_key: IdempotencyKey::new("retry-a").unwrap(),
        canonical_hash: CanonicalRequestHash::from_bytes([8; 32]),
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174101").unwrap(),
        state: IdempotencyRecordState::InProgress,
        accepted_at: TimestampMs(10),
        dispatch_intent: DispatchIntent::Recorded,
        backend_receipt: Some(DispatchReceipt {
            acceptance: DispatchAcceptance::Accepted,
            observed_at: TimestampMs(12),
            accepted_at: Some(TimestampMs(11)),
            evidence: None,
        }),
        terminal_result: None,
        target_terminal_result: None,
    };
    let alias = IdempotencyAlias {
        alias_id: IdempotencyAliasId::new("alias-a").unwrap(),
        original_authority_scope: authority,
        original_target_id: original.authority.target_id,
        actor_id: original.actor_id,
        idempotency_key: record.idempotency_key.clone(),
        canonical_hash: record.canonical_hash,
        original_payload_hash: CanonicalRequestHash::from_bytes([21; 32]),
        operation_lineage_id: OperationLineageId::new("operation-lineage-a").unwrap(),
    };
    let mut transferred = TransferredOperationRecord {
        operation_lineage_id: alias.operation_lineage_id.clone(),
        alias,
        record,
        source_authority_scope,
        effect_confirmation: EffectConfirmation::Unknown,
        delivery_disposition: DeliveryDisposition::Unknown,
        required_input_cleanup: [HeldInputKind::Key].into(),
        record_hash: Sha256::from_bytes([9; 32]),
    };
    transferred.record_hash = compute_transferred_record_hash(&transferred).unwrap();
    transferred
}

fn transfer_scope(direction: ControlDirection, target_id: &str, peer_id: &str) -> AuthorityScope {
    let mut authority = scope(direction);
    authority.target_id = TargetId::new(target_id).unwrap();
    if direction == ControlDirection::ConnectedPhone {
        authority.origin_peer_id = Some(PeerId::new(peer_id).unwrap());
        authority.pairing_id = Some(PairingId::new("pairing-a").unwrap());
        authority.remote_principal_id = Some(RemotePrincipalId::new("principal-a").unwrap());
        authority.remote_session_generation = Some(SessionGeneration::new(2));
    }
    authority
}

fn manifest(reverse: bool) -> TransferManifest {
    let (source_direction, destination_direction) = if reverse {
        (
            ControlDirection::LocalPhone,
            ControlDirection::ConnectedPhone,
        )
    } else {
        (
            ControlDirection::ConnectedPhone,
            ControlDirection::LocalPhone,
        )
    };
    let source = endpoint(
        transfer_scope(source_direction, "target-source", "peer-source"),
        "peer-source",
        4,
    );
    let destination = endpoint(
        transfer_scope(
            destination_direction,
            "target-destination",
            "peer-destination",
        ),
        "peer-destination",
        1,
    );
    let pairing_id = PairingId::new("pairing-a").unwrap();
    let transfer_grant = DirectionalTransferGrant {
        grant_id: mgo_core::phase1::identity::GrantId::new("grant-transfer-a").unwrap(),
        pairing_id: pairing_id.clone(),
        source_peer_id: source.peer_id.clone(),
        destination_peer_id: destination.peer_id.clone(),
        target_lineage_id: TargetLineageId::new("lineage-a").unwrap(),
        source_target_id: source.target_id.clone(),
        destination_target_id: destination.target_id.clone(),
        orientation: if reverse {
            TransferOrientation::PhoneToHost
        } else {
            TransferOrientation::HostToPhone
        },
        remote_principal_id: RemotePrincipalId::new("principal-a").unwrap(),
        issued_at: TimestampMs(1),
        expires_at: TimestampMs(1000),
    };
    let mut manifest = TransferManifest {
        schema_version: SchemaVersion::PROTOCOL_V1,
        transfer_id: TransferId::new("transfer-a").unwrap(),
        target_lineage_id: TargetLineageId::new("lineage-a").unwrap(),
        pairing_id,
        transfer_grant,
        source,
        destination,
        source_epoch: 4,
        destination_epoch: 1,
        retention_until: TimestampMs(1000),
        record_count: 1,
        records: vec![transferred_record(transfer_scope(
            source_direction,
            "target-source",
            "peer-source",
        ))],
        manifest_hash: Sha256::from_bytes([10; 32]),
        authenticated_by: PeerId::new("peer-source").unwrap(),
    };
    manifest.manifest_hash = compute_manifest_hash(&manifest).unwrap();
    manifest
}

fn generation_evidence(manifest: &TransferManifest) -> DestinationGenerationEvidence {
    DestinationGenerationEvidence {
        destination_epoch: manifest.destination_epoch,
        session_id: SessionId::new("session-destination").unwrap(),
        session_generation: SessionGeneration::new(8),
        claim_id: ClaimId::new("claim-destination").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        fence_epoch: FenceEpoch::new(10),
        daemon_boot_id: BootId::new("boot-destination").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-destination").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-destination").unwrap(),
        observed_at: TimestampMs(25),
    }
}

fn activation_authorization(manifest: &TransferManifest) -> ActivationAuthorization {
    let mut authorization = ActivationAuthorization {
        transfer_id: manifest.transfer_id.clone(),
        manifest_hash: manifest.manifest_hash,
        source_epoch: manifest.source_epoch,
        destination_epoch: manifest.destination_epoch,
        destination_session_id: SessionId::new("session-destination").unwrap(),
        destination_session_generation: SessionGeneration::new(8),
        claim_id: ClaimId::new("claim-destination").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        fence_epoch: FenceEpoch::new(10),
        generation_evidence: generation_evidence(manifest),
        nonce: vec![1, 2, 3],
        issued_at: TimestampMs(26),
        expires_at: TimestampMs(100),
        authorization_hash: Sha256::from_bytes([12; 32]),
    };
    authorization.authorization_hash = authorization.compute_hash().unwrap();
    authorization
}

fn activation_receipt(manifest: &TransferManifest) -> ActivationReceipt {
    let authorization = activation_authorization(manifest);
    let mut receipt = ActivationReceipt {
        transfer_id: manifest.transfer_id.clone(),
        manifest_hash: manifest.manifest_hash,
        destination_epoch: manifest.destination_epoch,
        session_id: authorization.destination_session_id,
        session_generation: authorization.destination_session_generation,
        claim_id: authorization.claim_id,
        claim_epoch: authorization.claim_epoch,
        fence_epoch: authorization.fence_epoch,
        generation_evidence: authorization.generation_evidence,
        authorization_nonce: authorization.nonce,
        activated_at: TimestampMs(35),
        receipt_hash: Sha256::from_bytes([11; 32]),
    };
    receipt.receipt_hash = receipt.compute_hash().unwrap();
    receipt
}

fn readiness_receipt(manifest: &TransferManifest) -> DestinationReadinessReceipt {
    let activation = activation_receipt(manifest);
    DestinationReadinessReceipt {
        transfer_id: manifest.transfer_id.clone(),
        manifest_hash: manifest.manifest_hash,
        destination_epoch: manifest.destination_epoch,
        session_id: activation.session_id,
        session_generation: activation.session_generation,
        claim_id: activation.claim_id,
        claim_epoch: activation.claim_epoch,
        fence_epoch: activation.fence_epoch,
        generation_evidence: activation.generation_evidence,
        backend_identity_revalidated: true,
        backend_exclusive: true,
        permissions_revalidated: true,
        audit_checked: true,
        expected_input_cleanup: vec![HeldInputKind::Key],
        held_input_cleanup: vec![InputCleanupResult {
            kind: HeldInputKind::Key,
            outcome: InputCleanupOutcome::Confirmed,
            evidence: Some(evidence()),
        }],
        ready_at: TimestampMs(38),
    }
}

fn source_seal(manifest: &TransferManifest) -> SourceSealReceipt {
    SourceSealReceipt {
        transfer_id: manifest.transfer_id.clone(),
        target_lineage_id: manifest.target_lineage_id.clone(),
        source_epoch: manifest.source_epoch,
        session_id: SessionId::new("session-source").unwrap(),
        session_generation: SessionGeneration::new(7),
        claim_epoch: ClaimEpoch::new(3),
        fence_epoch: FenceEpoch::new(9),
        queued_work_rejected: true,
        cancellation_requested_at: TimestampMs(20),
        held_input_cleanup_requested_at: TimestampMs(20),
        expected_input_cleanup: manifest.records[0]
            .required_input_cleanup
            .iter()
            .copied()
            .collect(),
        sealed_at: TimestampMs(21),
    }
}

fn requested_record(manifest: &TransferManifest) -> TransferRecord {
    TransferRecord {
        transfer_id: manifest.transfer_id.clone(),
        target_lineage_id: manifest.target_lineage_id.clone(),
        source: manifest.source.clone(),
        destination: manifest.destination.clone(),
        phase: TransferPhase::Requested,
        manifest_hash: None,
        record_count: None,
        retention_until: manifest.retention_until,
        source_seal: None,
        frozen_manifest: None,
        activation_authorization: None,
        activation_receipt: None,
        readiness_receipt: None,
        abort_proof: None,
        updated_at: TimestampMs(10),
    }
}

fn record_at(manifest: &TransferManifest, phase: TransferPhase) -> TransferRecord {
    let needs_manifest = matches!(
        phase,
        TransferPhase::Reconciled
            | TransferPhase::Exported
            | TransferPhase::Staged
            | TransferPhase::CommitAuthorized
            | TransferPhase::Active
            | TransferPhase::Ready
            | TransferPhase::Completed
    );
    let needs_activation = matches!(
        phase,
        TransferPhase::Active | TransferPhase::Ready | TransferPhase::Completed
    );
    let needs_source_seal = !matches!(phase, TransferPhase::Requested | TransferPhase::Aborted);
    let needs_authorization = matches!(
        phase,
        TransferPhase::CommitAuthorized
            | TransferPhase::Active
            | TransferPhase::Ready
            | TransferPhase::Completed
    );
    let needs_readiness = matches!(phase, TransferPhase::Ready | TransferPhase::Completed);
    let updated_at = TimestampMs(match phase {
        TransferPhase::Requested => 10,
        TransferPhase::SourceSealed => 21,
        TransferPhase::Reconciled => 22,
        TransferPhase::Exported => 23,
        TransferPhase::Staged => 25,
        TransferPhase::CommitAuthorized => 26,
        TransferPhase::Active => 36,
        TransferPhase::Ready => 39,
        TransferPhase::Completed => 40,
        TransferPhase::Aborted => 25,
    });
    TransferRecord {
        transfer_id: manifest.transfer_id.clone(),
        target_lineage_id: manifest.target_lineage_id.clone(),
        source: manifest.source.clone(),
        destination: manifest.destination.clone(),
        phase,
        manifest_hash: needs_manifest.then_some(manifest.manifest_hash),
        record_count: needs_manifest.then_some(manifest.record_count),
        retention_until: manifest.retention_until,
        source_seal: needs_source_seal.then_some(SourceSealReceipt {
            transfer_id: manifest.transfer_id.clone(),
            target_lineage_id: manifest.target_lineage_id.clone(),
            source_epoch: manifest.source_epoch,
            session_id: SessionId::new("session-source").unwrap(),
            session_generation: SessionGeneration::new(7),
            claim_epoch: ClaimEpoch::new(3),
            fence_epoch: FenceEpoch::new(9),
            queued_work_rejected: true,
            cancellation_requested_at: TimestampMs(20),
            held_input_cleanup_requested_at: TimestampMs(20),
            expected_input_cleanup: vec![HeldInputKind::Key],
            sealed_at: TimestampMs(21),
        }),
        frozen_manifest: needs_manifest.then_some(manifest.clone()),
        activation_authorization: needs_authorization.then_some(activation_authorization(manifest)),
        activation_receipt: needs_activation.then_some(activation_receipt(manifest)),
        readiness_receipt: needs_readiness.then_some(readiness_receipt(manifest)),
        abort_proof: None,
        updated_at,
    }
}

struct TestAuthenticator(bool);

impl TransferAuthenticator for TestAuthenticator {
    fn verify_manifest(&self, _manifest: &TransferManifest) -> bool {
        self.0
    }
}

fn authentication_context(manifest: &TransferManifest) -> TransferAuthenticationContext {
    TransferAuthenticationContext {
        pairing_id: manifest.pairing_id.clone(),
        expected_grant: manifest.transfer_grant.clone(),
        authenticated_at: TimestampMs(25),
    }
}

#[test]
fn transfer_vectors_cover_both_orientations_single_owner_and_fail_closed_recovery() {
    let phases = [
        TransferPhase::Requested,
        TransferPhase::SourceSealed,
        TransferPhase::Reconciled,
        TransferPhase::Exported,
        TransferPhase::Staged,
        TransferPhase::CommitAuthorized,
        TransferPhase::Active,
        TransferPhase::Ready,
        TransferPhase::Completed,
    ];
    for reverse in [false, true] {
        let manifest = manifest(reverse);
        assert_ne!(manifest.source.target_id, manifest.destination.target_id);
        manifest.validate().unwrap();
        mgo_core::phase1::transfer::validate_authenticated_manifest(
            &manifest,
            &TestAuthenticator(true),
            &authentication_context(&manifest),
        )
        .unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::validate_authenticated_manifest(
                &manifest,
                &TestAuthenticator(false),
                &authentication_context(&manifest),
            ),
            Err(ErrorCode::TransferRejected)
        );

        let records: Vec<_> = phases
            .iter()
            .map(|phase| record_at(&manifest, *phase))
            .collect();
        for record in &records {
            record.validate().unwrap();
            assert_eq!(
                record.ledger_owner(),
                if matches!(
                    record.phase,
                    TransferPhase::Active | TransferPhase::Ready | TransferPhase::Completed
                ) {
                    TransferLedgerOwner::Destination
                } else {
                    TransferLedgerOwner::Source
                }
            );
            assert_eq!(
                record.mutation_allowed(),
                matches!(
                    record.phase,
                    TransferPhase::Ready | TransferPhase::Completed
                )
            );
            assert_eq!(
                record.admitted_work_may_finish(),
                matches!(
                    record.phase,
                    TransferPhase::Requested | TransferPhase::Ready | TransferPhase::Completed
                )
            );
        }
        for pair in records.windows(2) {
            pair[0].validate_transition(pair[1].phase).unwrap();
        }
        assert!(
            records[0]
                .validate_transition(TransferPhase::Aborted)
                .is_err()
        );
        assert!(
            records[1]
                .validate_transition(TransferPhase::Aborted)
                .is_ok()
        );
        assert!(
            records
                .last()
                .unwrap()
                .validate_transition(TransferPhase::Requested)
                .is_err()
        );

        assert_eq!(
            records[0].recovery_action(),
            TransferRecoveryAction::ResumeSourceSeal
        );
        assert_eq!(
            records[3].recovery_action(),
            TransferRecoveryAction::ResumeCompleteExport
        );
        assert_eq!(
            records[4].recovery_action(),
            TransferRecoveryAction::ResumeStagingSameManifest
        );
        assert_eq!(
            records[5].recovery_action(),
            TransferRecoveryAction::ResolveActivationCommit
        );
        assert_eq!(
            records[6].recovery_action(),
            TransferRecoveryAction::RevalidateDestinationBeforeReady
        );
        assert!(!records[0].mutation_allowed());
        assert!(records[0].admitted_work_may_finish());

        let mut partial = manifest.clone();
        partial.record_count += 1;
        assert!(partial.validate().is_err());

        let mut unauthenticated = manifest.clone();
        unauthenticated.authenticated_by = manifest.destination.peer_id.clone();
        assert!(unauthenticated.validate().is_err());

        let mut corrupt_alias = manifest.records[0].clone();
        corrupt_alias.alias.original_target_id = TargetId::new("target-other").unwrap();
        assert!(corrupt_alias.validate().is_err());

        let mut missing_activation = record_at(&manifest, TransferPhase::Active);
        missing_activation.activation_receipt = None;
        assert!(missing_activation.validate().is_err());

        let mut missing_seal = record_at(&manifest, TransferPhase::SourceSealed);
        missing_seal.source_seal = None;
        assert!(missing_seal.validate().is_err());

        let mut missing_readiness = record_at(&manifest, TransferPhase::Ready);
        missing_readiness.readiness_receipt = None;
        assert!(missing_readiness.validate().is_err());

        let mut unclean = record_at(&manifest, TransferPhase::Ready);
        unclean
            .readiness_receipt
            .as_mut()
            .unwrap()
            .held_input_cleanup
            .push(InputCleanupResult {
                kind: HeldInputKind::Key,
                outcome: InputCleanupOutcome::NotConfirmed,
                evidence: None,
            });
        assert!(unclean.validate().is_err());

        let mut wrong_source_target = manifest.clone();
        wrong_source_target.records[0]
            .record
            .original_scope
            .authority
            .target_id = TargetId::new("target-not-source").unwrap();
        wrong_source_target.records[0].alias.original_target_id =
            TargetId::new("target-not-source").unwrap();
        assert!(wrong_source_target.validate().is_err());

        let mut unknown = manifest.clone();
        let mut retained = unknown.records[0].clone();
        retained.record.state = IdempotencyRecordState::Terminal;
        retained.effect_confirmation = EffectConfirmation::Unknown;
        retained.delivery_disposition = DeliveryDisposition::Unknown;
        if retained.record.device_id.is_some() {
            let mut unknown_result = result_for(
                OperationState::OutcomeUnknown,
                OperationOutcome::Unknown,
                WasDispatched::True,
            );
            unknown_result.accepted_at = retained.record.accepted_at;
            retained
                .record
                .backend_receipt
                .as_ref()
                .unwrap()
                .validate_against_result(&unknown_result)
                .unwrap();
            retained.record.terminal_result = Some(unknown_result);
        } else {
            retained.record.target_terminal_result = Some(target_result_for(
                retained.record.original_scope.authority.clone(),
                OperationState::OutcomeUnknown,
                OperationOutcome::Unknown,
                WasDispatched::True,
            ));
        }
        retained.record_hash = compute_transferred_record_hash(&retained).unwrap();
        retained.record.validate().unwrap();
        retained.validate().unwrap();
        unknown.records[0] = retained;
        unknown.manifest_hash = compute_manifest_hash(&unknown).unwrap();
        unknown.validate().unwrap();
        for key_mode in [RetryKeyMode::SameKeySamePayload, RetryKeyMode::NewKey] {
            let decision = retry_decision(
                DeliveryDisposition::Unknown,
                key_mode,
                AuthorityTransferStage::AfterTransfer,
                DestinationAuthorityState::Ready,
            );
            assert_eq!(decision.disposition, RetryDisposition::ObserveAndReconcile);
            assert!(!decision.redispatch_allowed);
        }
    }
}

fn activation_peer_manifest(reverse: bool) -> TransferManifest {
    let mut manifest = manifest(reverse);
    let scope = &mut manifest.destination.authority_scope;
    scope.origin_peer_id = Some(manifest.destination.peer_id.clone());
    scope.pairing_id = Some(manifest.pairing_id.clone());
    scope.remote_principal_id = Some(RemotePrincipalId::new("principal-a").unwrap());
    scope.remote_session_generation = Some(SessionGeneration::new(8));
    manifest.manifest_hash = compute_manifest_hash(&manifest).unwrap();
    manifest
}

fn activation_peer_session(record: &TransferRecord) -> PeerSessionHandle {
    let authorization = record
        .activation_authorization
        .clone()
        .unwrap_or_else(|| activation_authorization(record.frozen_manifest.as_ref().unwrap()));
    let endpoint = &record.destination;
    PeerSessionHandle {
        pairing_id: endpoint.authority_scope.pairing_id.clone().unwrap(),
        peer_id: endpoint.peer_id.clone(),
        session_id: authorization.destination_session_id.clone(),
        remote_principal_id: endpoint
            .authority_scope
            .remote_principal_id
            .clone()
            .unwrap(),
        target_id: endpoint.target_id.clone(),
        authority_scope: endpoint.authority_scope.clone(),
        session_generation: authorization.destination_session_generation,
        daemon_boot_id: authorization.generation_evidence.daemon_boot_id,
        daemon_instance_id: authorization.generation_evidence.daemon_instance_id,
        backend_instance_id: authorization.generation_evidence.backend_instance_id,
        protocol_version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        claim_id: authorization.claim_id.clone(),
        claim_epoch: authorization.claim_epoch,
        fence_epoch: authorization.fence_epoch,
        expires_at: TimestampMs(1_000),
        capabilities: TargetCapabilitySnapshot {
            authority_scope: record.destination.authority_scope.clone(),
            session_id: authorization.destination_session_id.clone(),
            revision: 1,
            allowed_actions: [
                "observe".to_string(),
                "act".to_string(),
                "cancel".to_string(),
            ]
            .into(),
            evidence_hash: Sha256::from_bytes([31; 32]),
        },
        policy: TargetPolicySnapshot {
            authority_scope: record.destination.authority_scope.clone(),
            revision: 1,
            allowed_actions: [
                mgo_core::phase1::TargetAction::Observe,
                mgo_core::phase1::TargetAction::Act,
                mgo_core::phase1::TargetAction::Transfer,
            ]
            .into(),
            human_confirmation_required: false,
        },
        remote_lease: None,
    }
}

#[test]
fn public_transfer_apis_drive_every_phase_and_reject_backward_time() {
    use mgo_core::phase1::transfer::{
        apply_transfer_transition, commit_activation, mark_destination_ready,
        reconcile_transfer_manifest, resolve_activation_commit, seal_transfer_source,
    };

    for reverse in [false, true] {
        let manifest = activation_peer_manifest(reverse);
        let requested = requested_record(&manifest);
        requested.validate().unwrap();
        assert!(requested.admitted_work_may_finish());
        let seal = source_seal(&manifest);
        assert!(seal_transfer_source(&requested, seal.clone(), TimestampMs(20)).is_err());
        let sealed = seal_transfer_source(&requested, seal.clone(), TimestampMs(21)).unwrap();
        assert_eq!(sealed.phase, TransferPhase::SourceSealed);
        assert_eq!(sealed.ledger_owner(), TransferLedgerOwner::Source);
        assert!(!sealed.mutation_allowed());
        assert_eq!(
            seal_transfer_source(&sealed, seal, TimestampMs(22)).unwrap(),
            sealed
        );
        assert!(seal_transfer_source(&sealed, source_seal(&manifest), TimestampMs(20)).is_err());
        assert!(
            apply_transfer_transition(&sealed, TransferPhase::SourceSealed, TimestampMs(20))
                .is_err()
        );
        assert!(
            apply_transfer_transition(&sealed, TransferPhase::Reconciled, TimestampMs(22)).is_err()
        );

        let reconciled =
            reconcile_transfer_manifest(&sealed, manifest.clone(), TimestampMs(22)).unwrap();
        assert_eq!(reconciled.phase, TransferPhase::Reconciled);
        assert!(reconciled.frozen_manifest.is_some());
        assert_eq!(
            reconcile_transfer_manifest(&reconciled, manifest.clone(), TimestampMs(23)).unwrap(),
            reconciled
        );
        assert!(
            reconcile_transfer_manifest(&reconciled, manifest.clone(), TimestampMs(21)).is_err()
        );
        let exported =
            apply_transfer_transition(&reconciled, TransferPhase::Exported, TimestampMs(23))
                .unwrap();
        assert_eq!(exported.phase, TransferPhase::Exported);
        assert_eq!(exported.ledger_owner(), TransferLedgerOwner::Source);
        let staged =
            apply_transfer_transition(&exported, TransferPhase::Staged, TimestampMs(25)).unwrap();
        assert_eq!(staged.phase, TransferPhase::Staged);
        assert!(!staged.mutation_allowed());
        assert!(
            apply_transfer_transition(&staged, TransferPhase::Staged, TimestampMs(24)).is_err()
        );

        let authorization = activation_authorization(&manifest);
        let authorized = mgo_core::phase1::transfer::authorize_activation(
            &staged,
            authorization.clone(),
            TimestampMs(26),
        )
        .unwrap();
        assert_eq!(authorized.phase, TransferPhase::CommitAuthorized);
        assert_eq!(authorized.ledger_owner(), TransferLedgerOwner::Source);
        assert!(!authorized.mutation_allowed());
        assert!(
            mgo_core::phase1::transfer::authorize_activation(
                &authorized,
                authorization,
                TimestampMs(25)
            )
            .is_err()
        );

        let receipt = activation_receipt(&manifest);
        let active = commit_activation(&authorized, receipt.clone(), TimestampMs(36)).unwrap();
        assert_eq!(active.phase, TransferPhase::Active);
        assert_eq!(active.ledger_owner(), TransferLedgerOwner::Destination);
        assert!(!active.mutation_allowed());
        let resolved = resolve_activation_commit(&active).unwrap();
        assert_eq!(
            resolved.status,
            mgo_core::phase1::transfer::ActivationStatus::Committed
        );
        assert_eq!(resolved.receipt, Some(receipt.clone()));
        assert_eq!(
            commit_activation(&active, receipt, TimestampMs(37)).unwrap(),
            active
        );
        assert!(
            commit_activation(&active, activation_receipt(&manifest), TimestampMs(35)).is_err()
        );

        let readiness = readiness_receipt(&manifest);
        let ready = mark_destination_ready(&active, readiness.clone(), TimestampMs(39)).unwrap();
        assert_eq!(ready.phase, TransferPhase::Ready);
        assert!(ready.mutation_allowed());
        assert_eq!(
            mark_destination_ready(&ready, readiness, TimestampMs(40)).unwrap(),
            ready
        );
        assert!(
            mark_destination_ready(&ready, readiness_receipt(&manifest), TimestampMs(38)).is_err()
        );
        let completed =
            apply_transfer_transition(&ready, TransferPhase::Completed, TimestampMs(40)).unwrap();
        assert_eq!(completed.phase, TransferPhase::Completed);
        assert_eq!(completed.ledger_owner(), TransferLedgerOwner::Destination);
        assert!(completed.mutation_allowed());
    }
}

#[test]
fn activation_peer_boundaries_recover_lost_ack_without_second_commit() {
    for reverse in [false, true] {
        let manifest = activation_peer_manifest(reverse);
        let staged = record_at(&manifest, TransferPhase::Staged);
        let session = activation_peer_session(&staged);
        let authorization_request =
            PeerBridgeRequest::AuthorizeActivation(mgo_core::peer_ports::ActivationRequest {
                session: session.clone(),
                transfer: staged.clone(),
                authorization: activation_authorization(&manifest),
                observed_at: TimestampMs(26),
            });
        mgo_core::peer_ports::validate_peer_request(&authorization_request).unwrap();
        let authorization = activation_authorization(&manifest);
        let authorized = mgo_core::phase1::transfer::authorize_activation(
            &staged,
            authorization.clone(),
            TimestampMs(26),
        )
        .unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::authorize_activation(
                &authorized,
                authorized.activation_authorization.clone().unwrap(),
                TimestampMs(26),
            )
            .unwrap(),
            authorized
        );
        let status = mgo_core::phase1::transfer::resolve_activation_commit(&authorized).unwrap();
        assert_eq!(
            status.status,
            mgo_core::phase1::transfer::ActivationStatus::OutcomeUnknown
        );
        assert_eq!(
            status.recovery_action,
            TransferRecoveryAction::ResolveActivationCommit
        );
        assert!(status.receipt.is_none());
        let mut before_authorization = activation_receipt(&manifest);
        before_authorization.activated_at = TimestampMs(25);
        before_authorization.receipt_hash = before_authorization.compute_hash().unwrap();
        assert!(
            mgo_core::phase1::transfer::commit_activation(
                &authorized,
                before_authorization.clone(),
                TimestampMs(36),
            )
            .is_err()
        );
        let backdated_commit = PeerBridgeRequest::CommitActivation(CommitActivationRequest {
            session: session.clone(),
            transfer: authorized.clone(),
            receipt: before_authorization,
            observed_at: TimestampMs(36),
        });
        assert!(mgo_core::peer_ports::validate_peer_request(&backdated_commit).is_err());
        let mut backdated_record = record_at(&manifest, TransferPhase::Active);
        backdated_record.activation_receipt = Some({
            let mut receipt = activation_receipt(&manifest);
            receipt.activated_at = TimestampMs(25);
            receipt.receipt_hash = receipt.compute_hash().unwrap();
            receipt
        });
        assert!(backdated_record.validate().is_err());

        let mut changed = authorized.activation_authorization.clone().unwrap();
        changed.nonce.push(4);
        changed.authorization_hash = changed.compute_hash().unwrap();
        assert!(
            mgo_core::phase1::transfer::authorize_activation(
                &authorized,
                changed,
                TimestampMs(26),
            )
            .is_err()
        );

        let commit = PeerBridgeRequest::CommitActivation(CommitActivationRequest {
            session: session.clone(),
            transfer: authorized.clone(),
            receipt: activation_receipt(&manifest),
            observed_at: TimestampMs(36),
        });
        mgo_core::peer_ports::validate_peer_request(&commit).unwrap();
        let active = mgo_core::phase1::transfer::commit_activation(
            &authorized,
            activation_receipt(&manifest),
            TimestampMs(36),
        )
        .unwrap();
        assert_eq!(active.phase, TransferPhase::Active);
        assert_eq!(active.source, authorized.source);
        assert!(!active.mutation_allowed());
        let committed_status =
            mgo_core::phase1::transfer::resolve_activation_commit(&active).unwrap();
        assert_eq!(
            committed_status.status,
            mgo_core::phase1::transfer::ActivationStatus::Committed
        );
        assert_eq!(committed_status.receipt, active.activation_receipt.clone());
        // Lost acknowledgment: retry the exact durable receipt after the response
        // was lost. The pure commit boundary has no source-dispatch effect, and
        // the complete durable record (including transition time) is unchanged.
        let lost_ack_retry = mgo_core::phase1::transfer::commit_activation(
            &active,
            activation_receipt(&manifest),
            TimestampMs(37),
        )
        .unwrap();
        assert_eq!(lost_ack_retry, active);
        assert_eq!(lost_ack_retry.updated_at, active.updated_at);
        assert_eq!(
            mgo_core::phase1::transfer::resolve_activation_commit(&lost_ack_retry)
                .unwrap()
                .status,
            mgo_core::phase1::transfer::ActivationStatus::Committed
        );
        let mut different_receipt = activation_receipt(&manifest);
        different_receipt.receipt_hash = Sha256::from_bytes([99; 32]);
        assert!(
            mgo_core::phase1::transfer::commit_activation(
                &active,
                different_receipt,
                TimestampMs(37),
            )
            .is_err()
        );
        let ready_request = PeerBridgeRequest::MarkDestinationReady(DestinationReadyRequest {
            session: session.clone(),
            transfer: active.clone(),
            readiness: readiness_receipt(&manifest),
            observed_at: TimestampMs(39),
        });
        mgo_core::peer_ports::validate_peer_request(&ready_request).unwrap();
        let ready = mgo_core::phase1::transfer::mark_destination_ready(
            &active,
            readiness_receipt(&manifest),
            TimestampMs(39),
        )
        .unwrap();
        assert!(ready.mutation_allowed());

        let mut stale_session = session.clone();
        stale_session.session_generation = stale_session.session_generation.next().unwrap();
        let stale_commit = PeerBridgeRequest::CommitActivation(CommitActivationRequest {
            session: stale_session,
            transfer: authorized.clone(),
            receipt: activation_receipt(&manifest),
            observed_at: TimestampMs(36),
        });
        assert!(mgo_core::peer_ports::validate_peer_request(&stale_commit).is_err());

        let sealed = record_at(&manifest, TransferPhase::SourceSealed);
        let mut proof = TransferAbortProof {
            transfer_id: sealed.transfer_id.clone(),
            manifest_hash: sealed.manifest_hash,
            source_seal: sealed.source_seal.clone().unwrap(),
            fresh_source_epoch: sealed.source.epoch + 1,
            fresh_session_generation: SessionGeneration::new(8),
            fresh_claim_epoch: ClaimEpoch::new(4),
            fresh_fence_epoch: FenceEpoch::new(10),
            aborted_at: TimestampMs(25),
        };
        let aborted =
            mgo_core::phase1::transfer::abort_transfer(&sealed, proof.clone(), TimestampMs(25))
                .unwrap();
        assert_eq!(aborted.phase, TransferPhase::Aborted);
        assert_eq!(aborted.source, sealed.source);
        assert_eq!(
            mgo_core::phase1::transfer::abort_transfer(&aborted, proof.clone(), TimestampMs(26))
                .unwrap(),
            aborted
        );
        assert!(
            mgo_core::phase1::transfer::abort_transfer(&aborted, proof.clone(), TimestampMs(24))
                .is_err()
        );
        proof.fresh_source_epoch = sealed.source.epoch;
        assert!(
            mgo_core::phase1::transfer::abort_transfer(&sealed, proof, TimestampMs(25)).is_err()
        );

        let mut no_manifest = record_at(&manifest, TransferPhase::Reconciled);
        no_manifest.frozen_manifest = None;
        assert!(no_manifest.validate().is_err());
        let mut corrupt_hash = activation_receipt(&manifest);
        corrupt_hash.receipt_hash = Sha256::from_bytes([98; 32]);
        assert!(
            mgo_core::phase1::transfer::commit_activation(
                &authorized,
                corrupt_hash,
                TimestampMs(36),
            )
            .is_err()
        );
        let mut missing_cleanup = readiness_receipt(&manifest);
        missing_cleanup.held_input_cleanup.clear();
        assert!(
            mgo_core::phase1::transfer::mark_destination_ready(
                &active,
                missing_cleanup,
                TimestampMs(39),
            )
            .is_err()
        );
    }
}

#[test]
fn destination_aliases_resolve_payload_across_target_ids_in_both_orientations() {
    for reverse in [false, true] {
        let manifest = manifest(reverse);
        let transferred = manifest.records[0].clone();
        let alias = &transferred.alias;
        let record = &transferred.record;
        let destination_scope = manifest.destination.authority_scope.clone();
        let authorization = DestinationAliasAuthorization {
            pairing_id: manifest.pairing_id.clone(),
            operation_lineage_id: alias.operation_lineage_id.clone(),
            original_target_id: alias.original_target_id.clone(),
            destination_target_id: manifest.destination.target_id.clone(),
            transfer_grant: manifest.transfer_grant.clone(),
            authorized_at: TimestampMs(25),
        };
        assert_ne!(alias.original_target_id, manifest.destination.target_id);
        validate_transfer_alias(
            alias,
            &record.original_scope,
            &manifest.destination.target_id,
            &destination_scope,
            &alias.actor_id,
            &alias.idempotency_key,
            alias.original_payload_hash,
            authorization.clone(),
        )
        .unwrap();
        let retry = DestinationRetryIdentity {
            destination_target_id: manifest.destination.target_id.clone(),
            destination_scope,
            actor_id: alias.actor_id.clone(),
            idempotency_key: alias.idempotency_key.clone(),
            // A target-scoped retry hash is expected to differ after projection.
            canonical_hash: CanonicalRequestHash::from_bytes([44; 32]),
            payload_hash: alias.original_payload_hash,
        };
        assert!(matches!(
            resolve_destination_alias_with_record(alias, record, &retry, &authorization).unwrap(),
            DestinationAliasResolution::OutcomeUnknown { .. }
        ));

        let mut terminal = record.clone();
        terminal.state = IdempotencyRecordState::Terminal;
        if record.device_id.is_some() {
            let mut completed = result_for(
                OperationState::Completed,
                OperationOutcome::Completed,
                WasDispatched::True,
            );
            completed.accepted_at = terminal.accepted_at;
            terminal.terminal_result = Some(completed);
        } else {
            terminal.target_terminal_result = Some(target_result_for(
                record.original_scope.authority.clone(),
                OperationState::Completed,
                OperationOutcome::Completed,
                WasDispatched::True,
            ));
        }
        assert!(matches!(
            resolve_destination_alias_with_record(alias, &terminal, &retry, &authorization)
                .unwrap(),
            DestinationAliasResolution::RetainedResult { .. }
        ));
        let mut conflict = retry.clone();
        conflict.payload_hash = CanonicalRequestHash::from_bytes([45; 32]);
        assert!(matches!(
            resolve_destination_alias_with_record(alias, record, &conflict, &authorization)
                .unwrap(),
            DestinationAliasResolution::Conflict { .. }
        ));
        let wrong_lineage = DestinationRetryIdentity {
            destination_scope: {
                let mut wrong = retry.destination_scope.clone();
                wrong.target_lineage_id = TargetLineageId::new("other-lineage").unwrap();
                wrong
            },
            ..retry.clone()
        };
        assert!(
            resolve_destination_alias_with_record(alias, record, &wrong_lineage, &authorization)
                .is_err()
        );
        let wrong_orientation = DestinationRetryIdentity {
            destination_scope: scope(ControlDirection::LocalDesktop),
            ..retry.clone()
        };
        assert!(
            resolve_destination_alias_with_record(
                alias,
                record,
                &wrong_orientation,
                &authorization
            )
            .is_err()
        );
        let wrong_kind = DestinationRetryIdentity {
            destination_scope: {
                let mut wrong = retry.destination_scope.clone();
                wrong.target_kind = if reverse {
                    TargetKind::DesktopApp
                } else {
                    TargetKind::ConnectedPhone
                };
                wrong
            },
            ..retry.clone()
        };
        assert!(
            resolve_destination_alias_with_record(alias, record, &wrong_kind, &authorization)
                .is_err()
        );
        let wrong_authorization = DestinationAliasAuthorization {
            transfer_grant: DirectionalTransferGrant {
                orientation: match retry.destination_scope.control_direction {
                    ControlDirection::LocalPhone => TransferOrientation::PhoneToHost,
                    _ => TransferOrientation::HostToPhone,
                },
                ..authorization.transfer_grant.clone()
            },
            ..authorization.clone()
        };
        assert!(
            resolve_destination_alias_with_record(alias, record, &retry, &wrong_authorization)
                .is_err()
        );
    }
}

#[test]
fn interface_and_peer_vectors_are_closed_and_secret_debug_is_redacted() {
    for interface in InterfaceKind::ALL {
        for operation in HarnessOperation::ALL {
            let targetless = matches!(
                operation,
                HarnessOperation::DiscoverTargets
                    | HarnessOperation::SubscribeEvents
                    | HarnessOperation::GetAuditSummary
                    | HarnessOperation::Pair
                    | HarnessOperation::Authenticate
                    | HarnessOperation::Negotiate
                    | HarnessOperation::RevokePairing
            );
            let request = HarnessRequest {
                interface,
                operation,
                actor: ActorIdentity {
                    actor_id: ActorId::new("actor-a").unwrap(),
                    actor_class: ActorClass::HumanBrokerVerified,
                    os_user_id: Some(OsUserId::new("user-a").unwrap()),
                    os_session_id: Some(OsSessionId::new("session-a").unwrap()),
                    harness: None,
                },
                target_id: if targetless {
                    None
                } else {
                    Some(TargetId::new("target-a").unwrap())
                },
                authority_scope: (!targetless).then(|| scope(ControlDirection::LocalDesktop)),
                peer_request: None,
                audit: InterfaceAuditContext {
                    request_id: mgo_core::phase1::identity::RequestId::new("request-a").unwrap(),
                    correlation_id: mgo_core::phase1::identity::CorrelationId::new("correlation-a")
                        .unwrap(),
                    operation_id: (operation == HarnessOperation::Act
                        || operation == HarnessOperation::Cancel)
                        .then(|| OperationId::new("123e4567-e89b-42d3-a456-426614174101").unwrap()),
                    idempotency_key: (operation == HarnessOperation::Act)
                        .then(|| IdempotencyKey::new("retry-a").unwrap()),
                    cancellation_token: None,
                },
            };
            serde_json::to_string(&request).unwrap();
            // Peer operations have operation-specific authenticated payloads and
            // are exercised through their public validators in target/peer tests.
            if operation.peer_operation().is_none() {
                request.validate().unwrap();
            }
        }
    }
    assert_eq!(PeerBridgeOperation::ALL.len(), 21);
    assert_eq!(PeerBridgeError::ALL.len(), 12);
    assert_eq!(
        ErrorCode::from(PeerBridgeError::OutcomeUnknown),
        ErrorCode::OutcomeUnknown
    );
    let secret = SecretProof::new(b"private-proof".to_vec());
    assert_eq!(format!("{secret:?}"), "[redacted]");
    assert_eq!(secret.expose_to_authenticated_peer(), b"private-proof");
    let action = ActionPayload::InputText {
        text: mgo_core::phase1::action::SensitiveText::new("private-input"),
    };
    assert!(!format!("{action:?}").contains("private-input"));
}

fn target_session(direction: ControlDirection) -> TargetSession {
    let mut authority = scope(direction);
    if direction == ControlDirection::ConnectedComputer {
        authority.origin_peer_id = Some(PeerId::new("peer-remote").unwrap());
        authority.pairing_id = Some(PairingId::new("pairing-a").unwrap());
        authority.remote_principal_id = Some(RemotePrincipalId::new("principal-a").unwrap());
        authority.remote_session_generation = Some(SessionGeneration::new(2));
    }
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: authority.clone(),
        session_id: SessionId::new("session-target").unwrap(),
        revision: 1,
        allowed_actions: [
            "observe".to_string(),
            "act".to_string(),
            "cancel".to_string(),
            "emergency_fence".to_string(),
        ]
        .into(),
        evidence_hash: Sha256::from_bytes([30; 32]),
    };
    let policy = TargetPolicySnapshot {
        authority_scope: authority.clone(),
        revision: 1,
        allowed_actions: [
            TargetAction::Observe,
            TargetAction::Act,
            TargetAction::Cancel,
            TargetAction::Transfer,
            TargetAction::HumanTakeover,
            TargetAction::EmergencyFence,
        ]
        .into(),
        human_confirmation_required: false,
    };
    let remote_lease = (direction == ControlDirection::ConnectedComputer).then(|| RemoteLease {
        lease_id: LeaseId::new("lease-remote").unwrap(),
        pairing_id: authority.pairing_id.clone().unwrap(),
        origin_peer_id: authority.origin_peer_id.clone().unwrap(),
        remote_principal_id: authority.remote_principal_id.clone().unwrap(),
        authority_scope: authority.clone(),
        target_session_id: capabilities.session_id.clone(),
        target_session_generation: authority.remote_session_generation.unwrap(),
        claim_id: ClaimId::new("claim-target").unwrap(),
        claim_epoch: ClaimEpoch::new(4),
        fence_epoch: FenceEpoch::new(9),
        allowed_actions: [
            TargetAction::Observe,
            TargetAction::Act,
            TargetAction::Cancel,
        ]
        .into(),
        issued_at: TimestampMs(10),
        expires_at: TimestampMs(100),
        capabilities: capabilities.clone(),
        policy: policy.clone(),
    });
    let local_lease = (direction != ControlDirection::ConnectedComputer).then(|| {
        mgo_core::phase1::target::TargetLease {
            key: mgo_core::phase1::target::TargetLeaseKey {
                authority_scope: authority.clone(),
                session_id: capabilities.session_id.clone(),
                lease_id: LeaseId::new("lease-local").unwrap(),
                actor_id: ActorId::new("actor-target").unwrap(),
                fence_epoch: FenceEpoch::new(9),
            },
            granted_at: TimestampMs(10),
            expires_at: TimestampMs(100),
            allowed_actions: [
                TargetAction::Observe,
                TargetAction::Act,
                TargetAction::Cancel,
            ]
            .into(),
        }
    });
    TargetSession {
        authority_scope: authority.clone(),
        session_id: capabilities.session_id.clone(),
        session_generation: SessionGeneration::new(2),
        daemon_boot_id: BootId::new("boot-target").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-target").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-target").unwrap(),
        protocol_version: mgo_core::phase1::version::ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        state: TargetSessionState::Ready,
        claim: TargetClaimScope {
            authority_scope: authority.clone(),
            claim_id: ClaimId::new("claim-target").unwrap(),
            claim_epoch: ClaimEpoch::new(4),
            fence_epoch: FenceEpoch::new(9),
            device_id: authority.device_id.clone(),
        },
        actor_id: ActorId::new("actor-target").unwrap(),
        capabilities,
        policy,
        local_lease,
        remote_lease,
    }
}

fn target_action(session: &TargetSession) -> mgo_core::phase1::target::TargetActionEnvelope {
    mgo_core::phase1::target::TargetActionEnvelope {
        authority_scope: session.authority_scope.clone(),
        session_id: session.session_id.clone(),
        session_generation: session.session_generation,
        claim_id: session.claim.claim_id.clone(),
        claim_epoch: session.claim.claim_epoch,
        fence_epoch: session.claim.fence_epoch,
        daemon_boot_id: session.daemon_boot_id.clone(),
        daemon_instance_id: session.daemon_instance_id.clone(),
        backend_instance_id: session.backend_instance_id.clone(),
        protocol_version: session.protocol_version,
        schema_version: session.schema_version,
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174101").unwrap(),
        actor: ActorIdentity {
            actor_id: session.actor_id.clone(),
            actor_class: ActorClass::AiOrUntrustedSameUser,
            os_user_id: None,
            os_session_id: None,
            harness: None,
        },
        action: ActionPayload::InputText {
            text: mgo_core::phase1::action::SensitiveText::new("bounded action"),
        },
        original_scope: OriginalOperationScope {
            authority: session.authority_scope.clone(),
            actor_id: session.actor_id.clone(),
            claim_scope: session
                .authority_scope
                .device_id
                .clone()
                .map(|device_id| ClaimScope {
                    device_id,
                    claim_id: session.claim.claim_id.clone(),
                    claim_epoch: session.claim.claim_epoch,
                    daemon_instance_id: session.daemon_instance_id.clone(),
                    os_user_id: OsUserId::new("user-target").unwrap(),
                    os_session_id: OsSessionId::new("login-target").unwrap(),
                    transport_generation: TransportGeneration::new(1),
                }),
            claim_id: session.claim.claim_id.clone(),
            session_id: session.session_id.clone(),
            session_generation: session.session_generation,
            claim_epoch: session.claim.claim_epoch,
            fence_epoch: session.claim.fence_epoch,
        },
        idempotency_key: IdempotencyKey::new("retry-target").unwrap(),
        canonical_hash: CanonicalRequestHash::from_bytes([70; 32]),
        payload_hash: CanonicalRequestHash::from_bytes([71; 32]),
        remote_lease_id: session
            .remote_lease
            .as_ref()
            .map(|lease| lease.lease_id.clone()),
    }
}

fn peer_session_from_target(target: &TargetSession) -> PeerSessionHandle {
    PeerSessionHandle {
        pairing_id: target.authority_scope.pairing_id.clone().unwrap(),
        peer_id: target.authority_scope.origin_peer_id.clone().unwrap(),
        session_id: target.session_id.clone(),
        remote_principal_id: target.authority_scope.remote_principal_id.clone().unwrap(),
        target_id: target.authority_scope.target_id.clone(),
        authority_scope: target.authority_scope.clone(),
        session_generation: target.session_generation,
        daemon_boot_id: target.daemon_boot_id.clone(),
        daemon_instance_id: target.daemon_instance_id.clone(),
        backend_instance_id: target.backend_instance_id.clone(),
        protocol_version: target.protocol_version,
        schema_version: target.schema_version,
        claim_id: target.claim.claim_id.clone(),
        claim_epoch: target.claim.claim_epoch,
        fence_epoch: target.claim.fence_epoch,
        expires_at: TimestampMs(200),
        capabilities: target.capabilities.clone(),
        policy: target.policy.clone(),
        remote_lease: target.remote_lease.clone(),
    }
}

#[test]
fn target_contracts_validate_without_phone_identity_and_bind_every_live_operation() {
    for direction in ControlDirection::ALL {
        let session = target_session(direction);
        session.validate().unwrap();
        assert!(session.is_usable_at(TimestampMs(25)));
        assert_eq!(
            session.authority_scope.device_id.is_some(),
            direction == ControlDirection::ConnectedPhone
        );
        assert_eq!(
            session.authority_scope.app_id.is_some(),
            direction != ControlDirection::ConnectedPhone
        );
        assert_eq!(
            session.authority_scope.surface_id.is_some(),
            direction == ControlDirection::LocalPhone
        );
        if direction == ControlDirection::ConnectedComputer {
            assert!(!session.is_usable_at(TimestampMs(100)));
        }

        let action = target_action(&session);
        action
            .validate_against_session(&session, TimestampMs(25))
            .unwrap();
        let mut wrong = action.clone();
        wrong.session_id = SessionId::new("session-other").unwrap();
        assert!(
            wrong
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );
        let mut expired = action.clone();
        expired.fence_epoch = expired.fence_epoch.next().unwrap();
        assert!(
            expired
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );

        let result = TargetOperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            authority_scope: session.authority_scope.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim.claim_id.clone(),
            claim_epoch: session.claim.claim_epoch,
            fence_epoch: session.claim.fence_epoch,
            actor_id: session.actor_id.clone(),
            operation_id: action.operation_id.clone(),
            state: OperationState::Accepted,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::False,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: DeliveryDisposition::NotDelivered,
            lease_invalidated: false,
            error: None,
            evidence: None,
            accepted_at: TimestampMs(20),
            dispatched_at: None,
            finished_at: None,
            reconciled_at: None,
        };
        result.validate_against_session(&session).unwrap();
        let mut wrong_result = result.clone();
        wrong_result.authority_scope.target_id = TargetId::new("target-other").unwrap();
        assert!(wrong_result.validate_against_session(&session).is_err());

        let observation = TargetObservation {
            authority_scope: session.authority_scope.clone(),
            session_id: session.session_id.clone(),
            daemon_boot_id: session.daemon_boot_id.clone(),
            daemon_instance_id: session.daemon_instance_id.clone(),
            backend_instance_id: session.backend_instance_id.clone(),
            protocol_version: session.protocol_version,
            schema_version: session.schema_version,
            ui_generation: UiGeneration::new(1),
            revision: 1,
            nodes: vec![
                mgo_core::phase1::target::TargetUiNode {
                    node_id: "root".to_string(),
                    parent_id: None,
                    visible: true,
                    enabled: true,
                },
                mgo_core::phase1::target::TargetUiNode {
                    node_id: "child".to_string(),
                    parent_id: Some("root".to_string()),
                    visible: true,
                    enabled: false,
                },
            ],
        };
        observation
            .validate_against_session(&session, TimestampMs(25))
            .unwrap();
        let mut wrong_observation = observation.clone();
        wrong_observation.session_id = SessionId::new("session-other").unwrap();
        assert!(
            wrong_observation
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );

        let grant = TargetHumanGrant {
            authority_scope: session.authority_scope.clone(),
            grant_id: GrantId::new("grant-human").unwrap(),
            actor_id: session.actor_id.clone(),
            session_id: session.session_id.clone(),
            daemon_boot_id: session.daemon_boot_id.clone(),
            daemon_instance_id: session.daemon_instance_id.clone(),
            backend_instance_id: session.backend_instance_id.clone(),
            protocol_version: session.protocol_version,
            schema_version: session.schema_version,
            claim_id: session.claim.claim_id.clone(),
            claim_epoch: session.claim.claim_epoch,
            fence_epoch: session.claim.fence_epoch,
            issued_at: TimestampMs(10),
            expires_at: TimestampMs(100),
            allowed_actions: [TargetAction::Act].into(),
        };
        grant
            .validate_against_session(&session, TimestampMs(25))
            .unwrap();
        let mut wrong_grant = grant.clone();
        wrong_grant.claim_epoch = ClaimEpoch::new(5);
        assert!(
            wrong_grant
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );

        let mut wrong_boot = observation.clone();
        wrong_boot.daemon_boot_id = BootId::new("boot-other").unwrap();
        assert!(
            wrong_boot
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );
        let mut wrong_backend = grant.clone();
        wrong_backend.backend_instance_id = BackendInstanceId::new("backend-other").unwrap();
        assert!(
            wrong_backend
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );

        let fence = TargetFenceRequest {
            authority_scope: session.authority_scope.clone(),
            session_id: session.session_id.clone(),
            daemon_boot_id: session.daemon_boot_id.clone(),
            daemon_instance_id: session.daemon_instance_id.clone(),
            backend_instance_id: session.backend_instance_id.clone(),
            protocol_version: session.protocol_version,
            schema_version: session.schema_version,
            fence_epoch: FenceEpoch::new(10),
            emergency_only: true,
            requested_at: TimestampMs(25),
        };
        fence.validate_against_session(&session).unwrap();
        let mut stale_fence = fence.clone();
        stale_fence.fence_epoch = session.claim.fence_epoch;
        assert!(stale_fence.validate_against_session(&session).is_err());
        let mut no_emergency_capability = session.clone();
        no_emergency_capability
            .capabilities
            .allowed_actions
            .remove(TargetAction::EmergencyFence.capability_name());
        assert!(
            fence
                .validate_against_session(&no_emergency_capability)
                .is_err()
        );
        let mut no_emergency_policy = session.clone();
        no_emergency_policy
            .policy
            .allowed_actions
            .remove(&TargetAction::EmergencyFence);
        if let Some(lease) = &mut no_emergency_policy.remote_lease {
            lease.policy = no_emergency_policy.policy.clone();
        }
        assert!(
            fence
                .validate_against_session(&no_emergency_policy)
                .is_err()
        );
        let non_emergency_fence = TargetFenceRequest {
            emergency_only: false,
            ..fence
        };
        non_emergency_fence
            .validate_against_session(&no_emergency_policy)
            .unwrap();

        let cancel = TargetCancelRequest {
            authority_scope: session.authority_scope.clone(),
            operation_id: action.operation_id.clone(),
            session_id: session.session_id.clone(),
            daemon_boot_id: session.daemon_boot_id.clone(),
            daemon_instance_id: session.daemon_instance_id.clone(),
            backend_instance_id: session.backend_instance_id.clone(),
            protocol_version: session.protocol_version,
            schema_version: session.schema_version,
            claim_id: session.claim.claim_id.clone(),
            claim_epoch: session.claim.claim_epoch,
            fence_epoch: session.claim.fence_epoch,
            requested_at: TimestampMs(25),
        };
        cancel
            .validate_against_session(&session, TimestampMs(25))
            .unwrap();
        TargetCancellation {
            request: cancel.clone(),
            outcome: mgo_core::phase1::action::CancelOutcome::Pending,
            grant_id: Some(grant.grant_id.clone()),
        }
        .validate()
        .unwrap();
        let mut wrong_cancel = cancel.clone();
        wrong_cancel.fence_epoch = FenceEpoch::new(10);
        assert!(
            wrong_cancel
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );
        let mut wrong_version = cancel;
        wrong_version.protocol_version =
            mgo_core::phase1::version::ProtocolVersion { major: 2, minor: 0 };
        assert!(
            wrong_version
                .validate_against_session(&session, TimestampMs(25))
                .is_err()
        );
        TargetDiscoveryEvent {
            authority_scope: session.authority_scope.clone(),
            observed_at: TimestampMs(25),
            display_name: Some("test target".to_string()),
            available: true,
        }
        .validate()
        .unwrap();

        if direction == ControlDirection::ConnectedComputer {
            let mut no_lease = action;
            no_lease.remote_lease_id = None;
            assert!(no_lease.validate().is_err());
        }
    }
}

#[test]
fn direction_d_requires_a_current_lease_for_every_authorization_boundary() {
    let session = target_session(ControlDirection::ConnectedComputer);
    let action = target_action(&session);
    let observation = TargetObservation {
        authority_scope: session.authority_scope.clone(),
        session_id: session.session_id.clone(),
        daemon_boot_id: session.daemon_boot_id.clone(),
        daemon_instance_id: session.daemon_instance_id.clone(),
        backend_instance_id: session.backend_instance_id.clone(),
        protocol_version: session.protocol_version,
        schema_version: session.schema_version,
        ui_generation: UiGeneration::new(1),
        revision: 1,
        nodes: Vec::new(),
    };
    let grant = TargetHumanGrant {
        authority_scope: session.authority_scope.clone(),
        grant_id: GrantId::new("grant-direction-d").unwrap(),
        actor_id: session.actor_id.clone(),
        session_id: session.session_id.clone(),
        daemon_boot_id: session.daemon_boot_id.clone(),
        daemon_instance_id: session.daemon_instance_id.clone(),
        backend_instance_id: session.backend_instance_id.clone(),
        protocol_version: session.protocol_version,
        schema_version: session.schema_version,
        claim_id: session.claim.claim_id.clone(),
        claim_epoch: session.claim.claim_epoch,
        fence_epoch: session.claim.fence_epoch,
        issued_at: TimestampMs(10),
        expires_at: TimestampMs(100),
        allowed_actions: [TargetAction::Act].into(),
    };
    let cancel = TargetCancelRequest {
        authority_scope: session.authority_scope.clone(),
        operation_id: action.operation_id.clone(),
        session_id: session.session_id.clone(),
        daemon_boot_id: session.daemon_boot_id.clone(),
        daemon_instance_id: session.daemon_instance_id.clone(),
        backend_instance_id: session.backend_instance_id.clone(),
        protocol_version: session.protocol_version,
        schema_version: session.schema_version,
        claim_id: session.claim.claim_id.clone(),
        claim_epoch: session.claim.claim_epoch,
        fence_epoch: session.claim.fence_epoch,
        requested_at: TimestampMs(25),
    };
    let assert_all_rejected = |candidate: &TargetSession, now: TimestampMs| {
        assert!(action.validate_against_session(candidate, now).is_err());
        assert!(
            observation
                .validate_against_session(candidate, now)
                .is_err()
        );
        assert!(grant.validate_against_session(candidate, now).is_err());
        assert!(cancel.validate_against_session(candidate, now).is_err());
    };

    let mut missing = session.clone();
    missing.remote_lease = None;
    assert_all_rejected(&missing, TimestampMs(25));

    let mut expired = session.clone();
    expired.remote_lease.as_mut().unwrap().expires_at = TimestampMs(25);
    assert_all_rejected(&expired, TimestampMs(25));

    let mut fenced = session.clone();
    fenced.remote_lease.as_mut().unwrap().fence_epoch = FenceEpoch::new(10);
    assert_all_rejected(&fenced, TimestampMs(25));

    let mut wrong_principal = session.clone();
    let lease = wrong_principal.remote_lease.as_mut().unwrap();
    lease.remote_principal_id = RemotePrincipalId::new("principal-other").unwrap();
    lease.authority_scope.remote_principal_id = Some(lease.remote_principal_id.clone());
    assert_all_rejected(&wrong_principal, TimestampMs(25));

    let mut wrong_target = session.clone();
    let lease = wrong_target.remote_lease.as_mut().unwrap();
    lease.authority_scope.target_id = TargetId::new("target-other").unwrap();
    assert_all_rejected(&wrong_target, TimestampMs(25));

    let mut wrong_pairing = session.clone();
    let lease = wrong_pairing.remote_lease.as_mut().unwrap();
    lease.pairing_id = PairingId::new("pairing-other").unwrap();
    lease.authority_scope.pairing_id = Some(lease.pairing_id.clone());
    assert_all_rejected(&wrong_pairing, TimestampMs(25));

    let mut no_policy = session.clone();
    no_policy.policy.allowed_actions.clear();
    no_policy.remote_lease.as_mut().unwrap().policy = no_policy.policy.clone();
    assert_all_rejected(&no_policy, TimestampMs(25));

    let mut no_capability = session.clone();
    no_capability.capabilities.allowed_actions.clear();
    no_capability.remote_lease.as_mut().unwrap().capabilities = no_capability.capabilities.clone();
    assert_all_rejected(&no_capability, TimestampMs(25));

    let mut unusable = session.clone();
    unusable.state = TargetSessionState::Closed;
    assert_all_rejected(&unusable, TimestampMs(25));

    let mut no_act = session.clone();
    no_act
        .remote_lease
        .as_mut()
        .unwrap()
        .allowed_actions
        .remove(&TargetAction::Act);
    assert!(
        action
            .validate_against_session(&no_act, TimestampMs(25))
            .is_err()
    );
    assert!(
        grant
            .validate_against_session(&no_act, TimestampMs(25))
            .is_err()
    );

    let mut no_observe = session.clone();
    no_observe
        .remote_lease
        .as_mut()
        .unwrap()
        .allowed_actions
        .remove(&TargetAction::Observe);
    assert!(
        observation
            .validate_against_session(&no_observe, TimestampMs(25))
            .is_err()
    );

    let mut no_cancel = session.clone();
    no_cancel
        .remote_lease
        .as_mut()
        .unwrap()
        .allowed_actions
        .remove(&TargetAction::Cancel);
    assert!(
        cancel
            .validate_against_session(&no_cancel, TimestampMs(25))
            .is_err()
    );
}

#[test]
fn direction_d_remote_lease_lifecycle_is_subordinate_and_audit_keeps_four_identities() {
    let target = target_session(ControlDirection::ConnectedComputer);
    let mut peer = peer_session_from_target(&target);
    mgo_core::peer_ports::validate_peer_session_at(
        &peer,
        &peer.pairing_id,
        &peer.peer_id,
        TimestampMs(25),
    )
    .unwrap();
    let lease = peer.remote_lease.clone().unwrap();

    let mut issue_session = peer.clone();
    issue_session.remote_lease = None;
    let issue = IssueRemoteLeaseRequest {
        session: issue_session,
        lease_id: lease.lease_id.clone(),
        allowed_actions: lease.allowed_actions.clone(),
        requested_ttl_ms: 90,
        observed_at: TimestampMs(10),
    };
    mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::IssueRemoteLease(issue))
        .unwrap();
    let mut empty_issue = IssueRemoteLeaseRequest {
        session: {
            let mut session = peer.clone();
            session.remote_lease = None;
            session
        },
        lease_id: lease.lease_id.clone(),
        allowed_actions: Default::default(),
        requested_ttl_ms: 90,
        observed_at: TimestampMs(10),
    };
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::IssueRemoteLease(
            empty_issue.clone()
        ))
        .is_err()
    );
    empty_issue.session.remote_lease = Some(lease.clone());
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::IssueRemoteLease(
            empty_issue
        ))
        .is_err()
    );

    let renew = RenewRemoteLeaseRequest {
        lease: lease.clone(),
        requested_ttl_ms: 90,
        observed_at: TimestampMs(25),
    };
    mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::RenewRemoteLease(renew))
        .unwrap();
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::RenewRemoteLease(
            RenewRemoteLeaseRequest {
                lease: lease.clone(),
                requested_ttl_ms: 90,
                observed_at: TimestampMs(9),
            }
        ))
        .is_err()
    );
    let mut expired_renew = RenewRemoteLeaseRequest {
        lease: lease.clone(),
        requested_ttl_ms: 20,
        observed_at: TimestampMs(100),
    };
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::RenewRemoteLease(
            expired_renew.clone()
        ))
        .is_err()
    );
    expired_renew.observed_at = TimestampMs(25);
    expired_renew.requested_ttl_ms = 1;
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::RenewRemoteLease(
            expired_renew
        ))
        .is_err()
    );
    let fence = mgo_core::peer_ports::FenceRemoteLeaseRequest {
        lease: lease.clone(),
        next_fence_epoch: FenceEpoch::new(10),
        observed_at: TimestampMs(25),
        reason: "human fence".to_string(),
    };
    mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::FenceRemoteLease(
        fence.clone(),
    ))
    .unwrap();
    let mut stale_fence = fence.clone();
    stale_fence.next_fence_epoch = lease.fence_epoch;
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::FenceRemoteLease(
            stale_fence
        ))
        .is_err()
    );
    let revoke = RevokeRemoteLeaseRequest {
        lease: lease.clone(),
        observed_at: TimestampMs(25),
        reason: "pairing revoked".to_string(),
    };
    mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::RevokeRemoteLease(revoke))
        .unwrap();
    assert!(!lease.is_valid_at(TimestampMs(100), lease.fence_epoch));
    assert!(!lease.is_valid_at(TimestampMs(25), FenceEpoch::new(10)));
    assert!(
        !mgo_core::peer_ports::validate_peer_session_at(
            &peer,
            &peer.pairing_id,
            &peer.peer_id,
            TimestampMs(100)
        )
        .is_ok()
    );

    let authorize = AuthorizeRemoteRequest {
        session: peer.clone(),
        target_id: peer.target_id.clone(),
        authority_scope: peer.authority_scope.clone(),
        remote_lease_id: Some(lease.lease_id.clone()),
        actor_id: target.actor_id.clone(),
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174101").unwrap(),
        idempotency_key: Some(IdempotencyKey::new("retry-remote").unwrap()),
        claim_id: peer.claim_id.clone(),
        claim_epoch: peer.claim_epoch,
        fence_epoch: peer.fence_epoch,
        requested_at: TimestampMs(25),
    };
    authorize.validate().unwrap();
    let mut no_lease = authorize.clone();
    no_lease.remote_lease_id = None;
    assert!(no_lease.validate().is_err());

    let mapping_request = RemotePrincipalRequest {
        session: peer.clone(),
        asserted_actor_id: target.actor_id.clone(),
    };
    let mapping = mgo_core::peer_ports::RemotePrincipalMapping {
        remote_principal_id: peer.remote_principal_id.clone(),
        pairing_id: peer.pairing_id.clone(),
        peer_id: peer.peer_id.clone(),
        session_id: peer.session_id.clone(),
        session_generation: peer.session_generation,
        target_id: peer.target_id.clone(),
        actor: ActorIdentity {
            actor_id: target.actor_id.clone(),
            actor_class: ActorClass::AiOrUntrustedSameUser,
            os_user_id: None,
            os_session_id: None,
            harness: None,
        },
        mapped_at: TimestampMs(25),
        evidence: None,
    };
    mapping.validate(&mapping_request).unwrap();
    let mut wrong_mapping = mapping.clone();
    wrong_mapping.pairing_id = PairingId::new("pairing-other").unwrap();
    assert!(wrong_mapping.validate(&mapping_request).is_err());
    let mut wrong_mapping = mapping.clone();
    wrong_mapping.peer_id = PeerId::new("peer-other").unwrap();
    assert!(wrong_mapping.validate(&mapping_request).is_err());
    let mut wrong_mapping = mapping;
    wrong_mapping.session_generation = SessionGeneration::new(3);
    assert!(wrong_mapping.validate(&mapping_request).is_err());

    let audit = PeerAuditContext {
        target_id: Some(peer.target_id.clone()),
        target_lineage_id: Some(peer.authority_scope.target_lineage_id.clone()),
        authority_scope: Some(peer.authority_scope.clone()),
        pairing_id: Some(peer.pairing_id.clone()),
        origin_peer_id: Some(peer.peer_id.clone()),
        remote_principal_id: Some(peer.remote_principal_id.clone()),
        phone_app_id: Some(AppId::new("phone-app-distinct").unwrap()),
        paired_computer_peer_id: Some(PeerId::new("computer-distinct").unwrap()),
        human_confirmation: Some(mgo_core::phase1::audit::HumanConfirmationAttribution {
            actor_id: ActorId::new("human-distinct").unwrap(),
            grant_id: GrantId::new("grant-human-distinct").unwrap(),
            confirmed_at: TimestampMs(24),
        }),
        request_id: Some(RequestId::new("request-remote").unwrap()),
        correlation_id: Some(CorrelationId::new("correlation-remote").unwrap()),
    };
    audit
        .validate_for_operation(PeerBridgeOperation::FenceRemoteLease)
        .unwrap();
    let mut missing_computer = audit.clone();
    missing_computer.paired_computer_peer_id = None;
    assert!(
        missing_computer
            .validate_for_operation(PeerBridgeOperation::FenceRemoteLease)
            .is_err()
    );
    let mut missing_human = audit.clone();
    missing_human.human_confirmation = None;
    assert!(
        missing_human
            .validate_for_operation(PeerBridgeOperation::RevokeRemoteLease)
            .is_err()
    );
    assert!(
        PeerAuditContext::default()
            .validate_for_operation(PeerBridgeOperation::RevokePairing)
            .is_err()
    );
    let mut revoked_audit = audit;
    revoked_audit.human_confirmation =
        Some(mgo_core::phase1::audit::HumanConfirmationAttribution {
            actor_id: ActorId::new("human-distinct").unwrap(),
            grant_id: GrantId::new("grant-human-distinct").unwrap(),
            confirmed_at: TimestampMs(24),
        });
    revoked_audit
        .validate_for_operation(PeerBridgeOperation::RevokePairing)
        .unwrap();

    let mut wrong_target = target.clone();
    wrong_target.capabilities.revision += 1;
    assert!(wrong_target.validate().is_err());
    peer.capabilities.revision += 1;
    assert!(peer.validate().is_err());
    let mut renewed_peer = peer_session_from_target(&target);
    renewed_peer.session_generation = renewed_peer.session_generation.next().unwrap();
    assert!(renewed_peer.validate().is_err());

    assert!(
        AuthenticateReply {
            peer_id: PeerId::new("peer-remote").unwrap(),
            authenticated_at: TimestampMs(20),
            expires_at: TimestampMs(20),
        }
        .validate()
        .is_err()
    );
    PeerBridgeReply::Authenticated {
        reply: AuthenticateReply {
            peer_id: PeerId::new("peer-remote").unwrap(),
            authenticated_at: TimestampMs(20),
            expires_at: TimestampMs(30),
        },
    }
    .validate_structural()
    .unwrap();
    assert!(
        NegotiateReply {
            pairing_id: peer.pairing_id,
            peer_id: peer.peer_id,
            negotiated_version: mgo_core::phase1::version::ProtocolVersion { major: 2, minor: 0 },
        }
        .validate()
        .is_err()
    );
}

fn refresh_manifest_hash(mut manifest: TransferManifest) -> TransferManifest {
    for record in &mut manifest.records {
        record.record_hash = compute_transferred_record_hash(record).unwrap();
    }
    manifest.source_epoch = manifest.source.epoch;
    manifest.destination_epoch = manifest.destination.epoch;
    manifest.manifest_hash = compute_manifest_hash(&manifest).unwrap();
    manifest
}

fn assert_import_and_peer_reject(manifest: &TransferManifest) {
    let context = authentication_context(manifest);
    assert!(manifest.validate().is_err());
    assert_eq!(
        mgo_core::phase1::transfer::validate_authenticated_manifest(
            manifest,
            &TestAuthenticator(true),
            &context,
        ),
        Err(ErrorCode::TransferIncomplete)
    );
    assert_eq!(
        mgo_core::phase1::transfer::stage_authenticated_manifest(
            manifest,
            &TestAuthenticator(true),
            &context,
        ),
        Err(ErrorCode::TransferIncomplete)
    );
    let staged = mgo_core::phase1::transfer::StagedTransfer {
        manifest: manifest.clone(),
        pairing_id: manifest.pairing_id.clone(),
        authenticated_at: TimestampMs(25),
    };
    assert!(staged.validate().is_err());
    if manifest.destination.authority_scope.pairing_id.is_none()
        || manifest
            .destination
            .authority_scope
            .origin_peer_id
            .is_none()
        || manifest
            .destination
            .authority_scope
            .remote_principal_id
            .is_none()
    {
        return;
    }
    let transfer = mgo_core::phase1::transfer::TransferRecord {
        transfer_id: manifest.transfer_id.clone(),
        target_lineage_id: manifest.target_lineage_id.clone(),
        source: manifest.source.clone(),
        destination: manifest.destination.clone(),
        phase: TransferPhase::Staged,
        manifest_hash: Some(manifest.manifest_hash),
        record_count: Some(manifest.record_count),
        retention_until: manifest.retention_until,
        source_seal: Some(SourceSealReceipt {
            transfer_id: manifest.transfer_id.clone(),
            target_lineage_id: manifest.target_lineage_id.clone(),
            source_epoch: manifest.source_epoch,
            session_id: SessionId::new("session-source").unwrap(),
            session_generation: SessionGeneration::new(7),
            claim_epoch: ClaimEpoch::new(3),
            fence_epoch: FenceEpoch::new(9),
            queued_work_rejected: true,
            cancellation_requested_at: TimestampMs(20),
            held_input_cleanup_requested_at: TimestampMs(20),
            expected_input_cleanup: vec![HeldInputKind::Key],
            sealed_at: TimestampMs(21),
        }),
        frozen_manifest: Some(manifest.clone()),
        activation_authorization: None,
        activation_receipt: None,
        readiness_receipt: None,
        abort_proof: None,
        updated_at: TimestampMs(25),
    };
    let peer = activation_peer_session(&transfer);
    assert!(
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::TransferManifest(
            mgo_core::peer_ports::TransferRequest {
                session: peer,
                manifest: manifest.clone(),
                authentication: context,
            }
        ))
        .is_err()
    );
}

#[test]
fn authenticated_transfer_rejects_tamper_duplicates_orientation_pairing_and_grant_faults() {
    for reverse in [false, true] {
        let valid = activation_peer_manifest(reverse);
        let context = authentication_context(&valid);
        mgo_core::phase1::transfer::validate_authenticated_manifest(
            &valid,
            &TestAuthenticator(true),
            &context,
        )
        .unwrap();
        mgo_core::phase1::transfer::stage_authenticated_manifest(
            &valid,
            &TestAuthenticator(true),
            &context,
        )
        .unwrap();
        let staged = record_at(&valid, TransferPhase::Staged);
        let peer = activation_peer_session(&staged);
        mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::TransferManifest(
            mgo_core::peer_ports::TransferRequest {
                session: peer,
                manifest: valid.clone(),
                authentication: context.clone(),
            },
        ))
        .unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::validate_authenticated_manifest(
                &valid,
                &TestAuthenticator(false),
                &context,
            ),
            Err(ErrorCode::TransferRejected)
        );

        let mut tampered_record = valid.clone();
        tampered_record.records[0].record_hash = Sha256::from_bytes([91; 32]);
        assert_import_and_peer_reject(&tampered_record);
        let mut tampered_manifest = valid.clone();
        tampered_manifest.manifest_hash = Sha256::from_bytes([92; 32]);
        assert_import_and_peer_reject(&tampered_manifest);
        let mut missing = valid.clone();
        missing.record_count = 2;
        assert_import_and_peer_reject(&missing);
        let mut empty = valid.clone();
        empty.record_count = 0;
        empty.records.clear();
        assert_import_and_peer_reject(&refresh_manifest_hash(empty));

        let mut duplicate = valid.clone();
        duplicate.records.push(duplicate.records[0].clone());
        duplicate.record_count = 2;
        assert_import_and_peer_reject(&refresh_manifest_hash(duplicate));
        let mut conflicting_durable = valid.clone();
        let mut second = conflicting_durable.records[0].clone();
        second.operation_lineage_id = OperationLineageId::new("operation-lineage-b").unwrap();
        second.alias.operation_lineage_id = second.operation_lineage_id.clone();
        second.alias.alias_id = IdempotencyAliasId::new("alias-b").unwrap();
        conflicting_durable.records.push(second);
        conflicting_durable.record_count = 2;
        assert_import_and_peer_reject(&refresh_manifest_hash(conflicting_durable));
        let mut conflicting_alias = valid.clone();
        let mut second = conflicting_alias.records[0].clone();
        second.operation_lineage_id = OperationLineageId::new("operation-lineage-b").unwrap();
        second.alias.operation_lineage_id = second.operation_lineage_id.clone();
        second.alias.alias_id = conflicting_alias.records[0].alias.alias_id.clone();
        conflicting_alias.records.push(second);
        conflicting_alias.record_count = 2;
        assert_import_and_peer_reject(&refresh_manifest_hash(conflicting_alias));

        let mut wrong_orientation = valid.clone();
        wrong_orientation.transfer_grant.orientation = match reverse {
            false => TransferOrientation::PhoneToHost,
            true => TransferOrientation::HostToPhone,
        };
        assert_import_and_peer_reject(&refresh_manifest_hash(wrong_orientation));
        let mut wrong_endpoint = valid.clone();
        wrong_endpoint.destination.authority_scope = scope(ControlDirection::LocalDesktop);
        wrong_endpoint.destination.target_id = TargetId::new("target-destination").unwrap();
        assert_import_and_peer_reject(&refresh_manifest_hash(wrong_endpoint));

        // These two manifests remain internally valid: their authenticated
        // context is what rejects them at import/staging/peer admission.
        let mut wrong_pairing = valid.clone();
        wrong_pairing.pairing_id = PairingId::new("pairing-other").unwrap();
        wrong_pairing.transfer_grant.pairing_id = wrong_pairing.pairing_id.clone();
        if reverse {
            wrong_pairing.destination.authority_scope.pairing_id =
                Some(wrong_pairing.pairing_id.clone());
        } else {
            wrong_pairing.source.authority_scope.pairing_id =
                Some(wrong_pairing.pairing_id.clone());
            let source_scope = wrong_pairing.source.authority_scope.clone();
            for record in &mut wrong_pairing.records {
                record.source_authority_scope = source_scope.clone();
                record.record.original_scope.authority = source_scope.clone();
                record.alias.original_authority_scope = source_scope.clone();
                record.record_hash = compute_transferred_record_hash(record).unwrap();
            }
        }
        let wrong_pairing = refresh_manifest_hash(wrong_pairing);
        wrong_pairing.validate().unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::validate_authenticated_manifest(
                &wrong_pairing,
                &TestAuthenticator(true),
                &context,
            ),
            Err(ErrorCode::TransferRejected)
        );
        assert_eq!(
            mgo_core::phase1::transfer::stage_authenticated_manifest(
                &wrong_pairing,
                &TestAuthenticator(true),
                &context,
            ),
            Err(ErrorCode::TransferRejected)
        );
        let wrong_pairing_record = record_at(&wrong_pairing, TransferPhase::Staged);
        let wrong_pairing_peer = activation_peer_session(&wrong_pairing_record);
        assert!(
            mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::TransferManifest(
                mgo_core::peer_ports::TransferRequest {
                    session: wrong_pairing_peer,
                    manifest: wrong_pairing,
                    authentication: context.clone(),
                }
            ))
            .is_err()
        );

        let mut wrong_grant = valid.clone();
        wrong_grant.transfer_grant.grant_id = GrantId::new("grant-other").unwrap();
        let wrong_grant = refresh_manifest_hash(wrong_grant);
        wrong_grant.validate().unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::validate_authenticated_manifest(
                &wrong_grant,
                &TestAuthenticator(true),
                &context,
            ),
            Err(ErrorCode::TransferRejected)
        );
        assert_eq!(
            mgo_core::phase1::transfer::stage_authenticated_manifest(
                &wrong_grant,
                &TestAuthenticator(true),
                &context,
            ),
            Err(ErrorCode::TransferRejected)
        );
        let wrong_grant_record = record_at(&wrong_grant, TransferPhase::Staged);
        assert!(
            mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::TransferManifest(
                mgo_core::peer_ports::TransferRequest {
                    session: activation_peer_session(&wrong_grant_record),
                    manifest: wrong_grant,
                    authentication: context.clone(),
                }
            ))
            .is_err()
        );

        let mut wrong_authentication = context.clone();
        wrong_authentication.pairing_id = PairingId::new("pairing-other").unwrap();
        assert_eq!(
            mgo_core::phase1::transfer::validate_authenticated_manifest(
                &valid,
                &TestAuthenticator(true),
                &wrong_authentication,
            ),
            Err(ErrorCode::TransferRejected)
        );
        let mut stale_authentication = context.clone();
        stale_authentication.authenticated_at = TimestampMs(1000);
        assert_eq!(
            mgo_core::phase1::transfer::stage_authenticated_manifest(
                &valid,
                &TestAuthenticator(true),
                &stale_authentication,
            ),
            Err(ErrorCode::TransferRejected)
        );
        let mut wrong_staged_pairing = mgo_core::phase1::transfer::StagedTransfer {
            manifest: valid.clone(),
            pairing_id: PairingId::new("pairing-other").unwrap(),
            authenticated_at: TimestampMs(25),
        };
        assert!(wrong_staged_pairing.validate().is_err());
        wrong_staged_pairing.pairing_id = valid.pairing_id.clone();
        wrong_staged_pairing.authenticated_at = TimestampMs(1000);
        assert!(wrong_staged_pairing.validate().is_err());
    }
}

#[test]
fn transfer_duplicates_use_normalized_remote_session_generation() {
    let manifest = activation_peer_manifest(false);
    let first = &manifest.records[0];
    let mut second = first.clone();
    let mut original = second.record.original_scope.clone();
    original.authority.remote_session_generation = Some(SessionGeneration::new(3));
    original.session_generation = SessionGeneration::new(3);
    second.record.original_scope = original;
    second.operation_lineage_id =
        OperationLineageId::new("operation-lineage-other-generation").unwrap();
    second.alias.operation_lineage_id = second.operation_lineage_id.clone();
    second.alias.alias_id = IdempotencyAliasId::new("alias-other-generation").unwrap();
    second.source_authority_scope.remote_session_generation = Some(SessionGeneration::new(3));
    second
        .alias
        .original_authority_scope
        .remote_session_generation = Some(SessionGeneration::new(3));
    second.record_hash = compute_transferred_record_hash(&second).unwrap();
    second.validate().unwrap();
    assert_eq!(
        first.record.key_scope().unwrap(),
        second.record.key_scope().unwrap()
    );
    assert_ne!(
        first.record.original_scope.authority,
        second.record.original_scope.authority
    );

    // The exported durable tuple is exactly the normalized lookup scope used
    // by idempotency reservation. A reconnect may advance generation without
    // inventing a second durable operation or a second destination alias.
    let first_tuple = serde_json::to_string(&first.record.key_scope().unwrap()).unwrap();
    let second_tuple = serde_json::to_string(&second.record.key_scope().unwrap()).unwrap();
    assert_eq!(first_tuple, second_tuple);
}

#[test]
fn destination_alias_projection_requires_explicit_authority_for_every_bound_identity() {
    for reverse in [false, true] {
        let manifest = manifest(reverse);
        let transferred = &manifest.records[0];
        let alias = &transferred.alias;
        let original = &transferred.record.original_scope;
        let destination = manifest.destination.authority_scope.clone();
        let authorization = DestinationAliasAuthorization {
            pairing_id: manifest.pairing_id.clone(),
            operation_lineage_id: alias.operation_lineage_id.clone(),
            original_target_id: alias.original_target_id.clone(),
            destination_target_id: manifest.destination.target_id.clone(),
            transfer_grant: manifest.transfer_grant.clone(),
            authorized_at: TimestampMs(25),
        };
        let validate = |authorization: DestinationAliasAuthorization,
                        destination_scope: &AuthorityScope| {
            validate_transfer_alias(
                alias,
                original,
                &manifest.destination.target_id,
                destination_scope,
                &alias.actor_id,
                &alias.idempotency_key,
                alias.original_payload_hash,
                authorization,
            )
        };
        validate(authorization.clone(), &destination).unwrap();
        for invalid in [
            DestinationAliasAuthorization {
                pairing_id: PairingId::new("pairing-other").unwrap(),
                ..authorization.clone()
            },
            DestinationAliasAuthorization {
                operation_lineage_id: OperationLineageId::new("lineage-other").unwrap(),
                ..authorization.clone()
            },
            DestinationAliasAuthorization {
                original_target_id: TargetId::new("target-other").unwrap(),
                ..authorization.clone()
            },
            DestinationAliasAuthorization {
                destination_target_id: TargetId::new("target-other").unwrap(),
                ..authorization.clone()
            },
        ] {
            assert!(validate(invalid, &destination).is_err());
        }
        let mut wrong_destination = destination.clone();
        wrong_destination.target_lineage_id = TargetLineageId::new("lineage-other").unwrap();
        assert!(validate(authorization.clone(), &wrong_destination).is_err());
        let mut wrong_destination = destination;
        wrong_destination.target_id = TargetId::new("target-other").unwrap();
        assert!(validate(authorization, &wrong_destination).is_err());
    }
}

#[test]
fn destination_generations_must_be_nonzero_and_proven_at_every_boundary() {
    for reverse in [false, true] {
        let manifest = activation_peer_manifest(reverse);
        let staged = record_at(&manifest, TransferPhase::Staged);
        let authorized = record_at(&manifest, TransferPhase::CommitAuthorized);
        let active = record_at(&manifest, TransferPhase::Active);
        for zero_kind in 0..4 {
            let mut authorization = activation_authorization(&manifest);
            match zero_kind {
                0 => authorization.generation_evidence.destination_epoch = 0,
                1 => {
                    authorization.generation_evidence.session_generation = SessionGeneration::new(0)
                }
                2 => authorization.generation_evidence.claim_epoch = ClaimEpoch::new(0),
                _ => authorization.generation_evidence.fence_epoch = FenceEpoch::new(0),
            }
            authorization.authorization_hash = authorization.compute_hash().unwrap();
            assert!(
                mgo_core::phase1::transfer::authorize_activation(
                    &staged,
                    authorization,
                    TimestampMs(26)
                )
                .is_err()
            );

            let mut receipt = activation_receipt(&manifest);
            match zero_kind {
                0 => receipt.generation_evidence.destination_epoch = 0,
                1 => receipt.generation_evidence.session_generation = SessionGeneration::new(0),
                2 => receipt.generation_evidence.claim_epoch = ClaimEpoch::new(0),
                _ => receipt.generation_evidence.fence_epoch = FenceEpoch::new(0),
            }
            receipt.receipt_hash = receipt.compute_hash().unwrap();
            assert!(
                mgo_core::phase1::transfer::commit_activation(
                    &authorized,
                    receipt,
                    TimestampMs(36)
                )
                .is_err()
            );

            let mut readiness = readiness_receipt(&manifest);
            match zero_kind {
                0 => readiness.generation_evidence.destination_epoch = 0,
                1 => readiness.generation_evidence.session_generation = SessionGeneration::new(0),
                2 => readiness.generation_evidence.claim_epoch = ClaimEpoch::new(0),
                _ => readiness.generation_evidence.fence_epoch = FenceEpoch::new(0),
            }
            assert!(
                mgo_core::phase1::transfer::mark_destination_ready(
                    &active,
                    readiness,
                    TimestampMs(39)
                )
                .is_err()
            );
        }

        for boundary in 0..3 {
            let mut evidence = generation_evidence(&manifest);
            evidence.observed_at = match boundary {
                0 => TimestampMs(27),
                1 => TimestampMs(36),
                _ => TimestampMs(40),
            };
            match boundary {
                0 => {
                    let mut authorization = activation_authorization(&manifest);
                    authorization.generation_evidence = evidence;
                    authorization.authorization_hash = authorization.compute_hash().unwrap();
                    assert!(
                        mgo_core::phase1::transfer::authorize_activation(
                            &staged,
                            authorization,
                            TimestampMs(26)
                        )
                        .is_err()
                    );
                }
                1 => {
                    let mut receipt = activation_receipt(&manifest);
                    receipt.generation_evidence = evidence;
                    receipt.receipt_hash = receipt.compute_hash().unwrap();
                    assert!(
                        mgo_core::phase1::transfer::commit_activation(
                            &authorized,
                            receipt,
                            TimestampMs(36)
                        )
                        .is_err()
                    );
                }
                _ => {
                    let mut readiness = readiness_receipt(&manifest);
                    readiness.generation_evidence = evidence;
                    assert!(
                        mgo_core::phase1::transfer::mark_destination_ready(
                            &active,
                            readiness,
                            TimestampMs(39)
                        )
                        .is_err()
                    );
                }
            }
        }

        let mut mismatched_authorization = activation_authorization(&manifest);
        mismatched_authorization.generation_evidence.session_id =
            SessionId::new("session-unproven").unwrap();
        mismatched_authorization.authorization_hash =
            mismatched_authorization.compute_hash().unwrap();
        assert!(
            mgo_core::phase1::transfer::authorize_activation(
                &staged,
                mismatched_authorization,
                TimestampMs(26)
            )
            .is_err()
        );
        let mut mismatched_receipt = activation_receipt(&manifest);
        mismatched_receipt.generation_evidence.session_id =
            SessionId::new("session-unproven").unwrap();
        mismatched_receipt.session_id = mismatched_receipt.generation_evidence.session_id.clone();
        mismatched_receipt.receipt_hash = mismatched_receipt.compute_hash().unwrap();
        assert!(
            mgo_core::phase1::transfer::commit_activation(
                &authorized,
                mismatched_receipt,
                TimestampMs(36)
            )
            .is_err()
        );
        let mut mismatched_readiness = readiness_receipt(&manifest);
        mismatched_readiness.generation_evidence.session_id =
            SessionId::new("session-unproven").unwrap();
        assert!(
            mgo_core::phase1::transfer::mark_destination_ready(
                &active,
                mismatched_readiness,
                TimestampMs(39)
            )
            .is_err()
        );

        let peer = activation_peer_session(&authorized);
        let mut replaced_backend = peer.clone();
        replaced_backend.backend_instance_id = BackendInstanceId::new("backend-replaced").unwrap();
        assert!(
            mgo_core::peer_ports::validate_peer_request(&PeerBridgeRequest::AuthorizeActivation(
                mgo_core::peer_ports::ActivationRequest {
                    session: replaced_backend,
                    transfer: staged,
                    authorization: activation_authorization(&manifest),
                    observed_at: TimestampMs(26),
                }
            ))
            .is_err()
        );
    }
}

#[test]
fn activation_recovery_validates_complete_cleanup_and_rejects_malformed_records() {
    for reverse in [false, true] {
        let manifest = activation_peer_manifest(reverse);
        let mut incomplete_cleanup = manifest.clone();
        incomplete_cleanup.records[0].required_input_cleanup =
            [HeldInputKind::Key, HeldInputKind::TemporaryModal].into();
        let incomplete_cleanup = refresh_manifest_hash(incomplete_cleanup);
        incomplete_cleanup.validate().unwrap();
        let sealed = record_at(&incomplete_cleanup, TransferPhase::Reconciled);
        assert!(sealed.validate().is_err());
        let mut complete_seal = sealed.clone();
        complete_seal
            .source_seal
            .as_mut()
            .unwrap()
            .expected_input_cleanup = vec![HeldInputKind::Key, HeldInputKind::TemporaryModal];
        complete_seal.validate().unwrap();

        let mut active = record_at(&incomplete_cleanup, TransferPhase::Active);
        active.source_seal.as_mut().unwrap().expected_input_cleanup =
            vec![HeldInputKind::Key, HeldInputKind::TemporaryModal];
        active.validate().unwrap();
        let ready = record_at(&incomplete_cleanup, TransferPhase::Ready);
        let mut readiness = ready.readiness_receipt.clone().unwrap();
        readiness.expected_input_cleanup = vec![HeldInputKind::Key, HeldInputKind::TemporaryModal];
        readiness.held_input_cleanup.push(InputCleanupResult {
            kind: HeldInputKind::TemporaryModal,
            outcome: InputCleanupOutcome::Confirmed,
            evidence: Some(evidence()),
        });
        let complete_ready = mgo_core::phase1::transfer::mark_destination_ready(
            &active,
            readiness.clone(),
            TimestampMs(39),
        )
        .unwrap();
        assert_eq!(complete_ready.phase, TransferPhase::Ready);
        assert_eq!(
            mgo_core::phase1::transfer::mark_destination_ready(
                &complete_ready,
                readiness.clone(),
                TimestampMs(40),
            )
            .unwrap(),
            complete_ready
        );
        readiness.held_input_cleanup.pop();
        assert!(
            mgo_core::phase1::transfer::mark_destination_ready(
                &active,
                readiness,
                TimestampMs(39),
            )
            .is_err()
        );

        let mut malformed = record_at(&manifest, TransferPhase::CommitAuthorized);
        malformed.frozen_manifest.as_mut().unwrap().records[0].record_hash =
            Sha256::from_bytes([93; 32]);
        assert!(mgo_core::phase1::transfer::resolve_activation_commit(&malformed).is_err());
        let authorized = record_at(&manifest, TransferPhase::CommitAuthorized);
        assert_eq!(
            mgo_core::phase1::transfer::resolve_activation_commit(&authorized)
                .unwrap()
                .status,
            mgo_core::phase1::transfer::ActivationStatus::OutcomeUnknown
        );
        let active = record_at(&manifest, TransferPhase::Active);
        assert_eq!(
            mgo_core::phase1::transfer::resolve_activation_commit(&active)
                .unwrap()
                .status,
            mgo_core::phase1::transfer::ActivationStatus::Committed
        );

        let peer = activation_peer_session(&authorized);
        let receipt = activation_receipt(&manifest);
        for stale in [
            PeerBridgeRequest::CommitActivation(CommitActivationRequest {
                session: {
                    let mut session = peer.clone();
                    session.claim_epoch = ClaimEpoch::new(5);
                    session
                },
                transfer: authorized.clone(),
                receipt: receipt.clone(),
                observed_at: TimestampMs(36),
            }),
            PeerBridgeRequest::CommitActivation(CommitActivationRequest {
                session: {
                    let mut session = peer.clone();
                    session.fence_epoch = FenceEpoch::new(11);
                    session
                },
                transfer: authorized.clone(),
                receipt: receipt.clone(),
                observed_at: TimestampMs(36),
            }),
            PeerBridgeRequest::CommitActivation(CommitActivationRequest {
                session: peer,
                transfer: authorized,
                receipt: {
                    let mut receipt = receipt;
                    receipt.session_generation = SessionGeneration::new(9);
                    receipt.receipt_hash = receipt.compute_hash().unwrap();
                    receipt
                },
                observed_at: TimestampMs(36),
            }),
        ] {
            assert!(mgo_core::peer_ports::validate_peer_request(&stale).is_err());
        }
    }
}

#[test]
fn harness_peer_requests_cross_bind_scope_and_enforce_operation_actor_rules() {
    let manifest = activation_peer_manifest(false);
    let staged = record_at(&manifest, TransferPhase::Staged);
    let session = activation_peer_session(&staged);
    let peer_request =
        PeerBridgeRequest::GetActivationStatus(mgo_core::peer_ports::ActivationStatusRequest {
            transfer_id: staged.transfer_id.clone(),
            target_id: session.target_id.clone(),
            target_lineage_id: session.authority_scope.target_lineage_id.clone(),
            session: session.clone(),
            observed_at: TimestampMs(25),
        });
    let base = HarnessRequest {
        interface: InterfaceKind::Cli,
        operation: HarnessOperation::GetActivationStatus,
        actor: ActorIdentity::ai_or_untrusted_same_user(ActorId::new("actor-harness").unwrap()),
        target_id: Some(session.target_id.clone()),
        authority_scope: Some(session.authority_scope.clone()),
        peer_request: Some(Box::new(peer_request.clone())),
        audit: InterfaceAuditContext {
            request_id: RequestId::new("request-harness").unwrap(),
            correlation_id: CorrelationId::new("correlation-harness").unwrap(),
            operation_id: None,
            idempotency_key: None,
            cancellation_token: None,
        },
    };
    base.validate().unwrap();

    let mut wrong_target = base.clone();
    wrong_target.target_id = Some(TargetId::new("target-other").unwrap());
    assert_eq!(wrong_target.validate(), Err(ContractError::InvalidScope));

    let mut wrong_authority = base.clone();
    let mut authority = session.authority_scope.clone();
    authority.target_id = TargetId::new("target-other").unwrap();
    wrong_authority.target_id = Some(authority.target_id.clone());
    wrong_authority.authority_scope = Some(authority);
    assert_eq!(wrong_authority.validate(), Err(ContractError::InvalidScope));

    let ai_fence = HarnessRequest {
        operation: HarnessOperation::FenceSession,
        peer_request: Some(Box::new(PeerBridgeRequest::FenceSession(
            mgo_core::peer_ports::FenceRequest {
                session: session.clone(),
                reason: "operator-requested".to_string(),
                observed_at: TimestampMs(25),
            },
        ))),
        ..base.clone()
    };
    assert_eq!(ai_fence.validate(), Err(ContractError::InvalidScope));

    let human = ActorIdentity {
        actor_id: ActorId::new("actor-human").unwrap(),
        actor_class: ActorClass::HumanBrokerVerified,
        os_user_id: Some(OsUserId::new("user-human").unwrap()),
        os_session_id: Some(OsSessionId::new("login-human").unwrap()),
        harness: None,
    };
    let human_fence = HarnessRequest {
        actor: human.clone(),
        ..ai_fence
    };
    human_fence.validate().unwrap();

    let targetless_pair = HarnessRequest {
        interface: InterfaceKind::Cli,
        operation: HarnessOperation::Pair,
        actor: human,
        target_id: None,
        authority_scope: None,
        peer_request: Some(Box::new(PeerBridgeRequest::Pair(
            mgo_core::peer_ports::PairRequest {
                pairing_id: PairingId::new("pairing-harness").unwrap(),
                local_peer_id: PeerId::new("peer-local").unwrap(),
                remote_peer_id: PeerId::new("peer-remote").unwrap(),
                requested_at: TimestampMs(1),
                proof: SecretProof::new(vec![1, 2, 3]),
            },
        ))),
        audit: base.audit,
    };
    targetless_pair.validate().unwrap();
}
