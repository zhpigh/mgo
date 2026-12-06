use std::collections::BTreeMap;
use std::sync::Mutex;

use mgo_core::phase1::{
    action::{ActionPayload, DispatchReceipt},
    capability::Sha256,
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
    human::{ActorClass, ActorIdentity},
    idempotency::{
        AuthorityScopedIdempotencyAuthority, CanonicalRequestHash, CurrentValidity, DispatchIntent,
        IdempotencyAuthorityError, IdempotencyKeyScope, IdempotencyRecord, IdempotencyRecordState,
        IdempotencyReservationRequest, OriginalOperationScope, TargetIdempotencyLookupOutcome,
        TargetIdempotencyReconcileOutcome, TargetIdempotencyReserveOutcome,
    },
    identity::{
        ActorId, AppId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, DaemonInstanceId, DeviceId,
        FenceEpoch, GrantId, IdempotencyAliasId, IdempotencyKey, OperationId, OperationLineageId,
        PairingId, PeerId, RemotePrincipalId, SessionGeneration, SessionId, SurfaceId, TargetId,
        TargetLineageId, TimestampMs,
    },
    result::{OperationOutcome, OperationState, WasDispatched},
    target::{
        TargetAction, TargetActionEnvelope, TargetCapabilitySnapshot, TargetClaimScope,
        TargetOperationResult, TargetPolicySnapshot, TargetSession, TargetSessionState,
    },
    transfer::{
        DestinationAliasAuthorization, DestinationAliasResolution, DestinationRetryIdentity,
        DirectionalTransferGrant, IdempotencyAlias, TransferOrientation,
        resolve_destination_alias_with_record,
    },
    version::{ProtocolVersion, SchemaVersion},
};

#[derive(Default)]
struct MemoryTargetAuthority(Mutex<BTreeMap<Vec<u8>, IdempotencyRecord>>);

fn key_bytes(key_scope: &IdempotencyKeyScope) -> Vec<u8> {
    serde_json::to_vec(key_scope).expect("idempotency key scope is serializable")
}

fn validity() -> CurrentValidity {
    CurrentValidity {
        claim_current: true,
        session_current: true,
        lease_valid: true,
        reconciled_at: TimestampMs(40),
    }
}

impl MemoryTargetAuthority {
    fn record_mut(
        &self,
        key_scope: &IdempotencyKeyScope,
    ) -> Result<
        std::sync::MutexGuard<'_, BTreeMap<Vec<u8>, IdempotencyRecord>>,
        IdempotencyAuthorityError,
    > {
        let records = self
            .0
            .lock()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        if records.contains_key(&key_bytes(key_scope)) {
            Ok(records)
        } else {
            Err(IdempotencyAuthorityError::Corrupt)
        }
    }
}

impl AuthorityScopedIdempotencyAuthority for MemoryTargetAuthority {
    fn reserve(
        &self,
        request: &IdempotencyReservationRequest,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyReserveOutcome, IdempotencyAuthorityError> {
        request
            .validate()
            .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?;
        let key = key_bytes(
            &request
                .key_scope()
                .map_err(|_| IdempotencyAuthorityError::WrongClaimScope)?,
        );
        let mut records = self
            .0
            .lock()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        if let Some(existing) = records.get(&key) {
            existing
                .validate()
                .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
            if existing.canonical_hash != request.canonical_hash {
                return Ok(TargetIdempotencyReserveOutcome::Conflict {
                    stored_hash: existing.canonical_hash,
                    supplied_hash: request.canonical_hash,
                });
            }
            return Ok(match existing.state {
                IdempotencyRecordState::InProgress => {
                    TargetIdempotencyReserveOutcome::DuplicateInProgress {
                        record: existing.clone(),
                    }
                }
                IdempotencyRecordState::Terminal => {
                    TargetIdempotencyReserveOutcome::DuplicateTerminal {
                        record: existing.clone(),
                        validity: CurrentValidity {
                            reconciled_at: authority_observed_at,
                            ..validity()
                        },
                    }
                }
            });
        }
        let record = IdempotencyRecord {
            device_id: request.device_id.clone(),
            actor_id: request.actor_id.clone(),
            original_scope: request.original_scope.clone(),
            idempotency_key: request.idempotency_key.clone(),
            canonical_hash: request.canonical_hash,
            operation_id: request.operation_id.clone(),
            state: IdempotencyRecordState::InProgress,
            accepted_at: request.requested_at,
            dispatch_intent: DispatchIntent::NotRecorded,
            backend_receipt: None,
            terminal_result: None,
            target_terminal_result: None,
        };
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        records.insert(key, record.clone());
        Ok(TargetIdempotencyReserveOutcome::Reserved { record })
    }

    fn record_dispatch_intent(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut records = self.record_mut(key_scope)?;
        let record = records
            .get_mut(&key_bytes(key_scope))
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        if record.operation_id != *operation_id {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        record.dispatch_intent = DispatchIntent::Recorded;
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        Ok(record.clone())
    }

    fn record_backend_receipt(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        receipt: DispatchReceipt,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut records = self.record_mut(key_scope)?;
        let record = records
            .get_mut(&key_bytes(key_scope))
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        if record.operation_id != *operation_id
            || record.dispatch_intent != DispatchIntent::Recorded
        {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        record.backend_receipt = Some(receipt);
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        Ok(record.clone())
    }

    fn complete(
        &self,
        key_scope: &IdempotencyKeyScope,
        operation_id: &OperationId,
        result: TargetOperationResult,
    ) -> Result<IdempotencyRecord, IdempotencyAuthorityError> {
        let mut records = self.record_mut(key_scope)?;
        let record = records
            .get_mut(&key_bytes(key_scope))
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        if record.operation_id != *operation_id {
            return Err(IdempotencyAuthorityError::Corrupt);
        }
        record.state = IdempotencyRecordState::Terminal;
        record.terminal_result = None;
        record.target_terminal_result = Some(result);
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        Ok(record.clone())
    }

    fn lookup(
        &self,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyLookupOutcome, IdempotencyAuthorityError> {
        let records = self
            .0
            .lock()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        let Some(record) = records.get(&key_bytes(key_scope)) else {
            return Ok(TargetIdempotencyLookupOutcome::NotFound);
        };
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        Ok(match record.state {
            IdempotencyRecordState::InProgress => TargetIdempotencyLookupOutcome::InProgress {
                record: record.clone(),
            },
            IdempotencyRecordState::Terminal => TargetIdempotencyLookupOutcome::Terminal {
                record: record.clone(),
                validity: CurrentValidity {
                    reconciled_at: authority_observed_at,
                    ..validity()
                },
            },
        })
    }

    fn reconcile(
        &self,
        key_scope: &IdempotencyKeyScope,
        authority_observed_at: TimestampMs,
    ) -> Result<TargetIdempotencyReconcileOutcome, IdempotencyAuthorityError> {
        let records = self
            .0
            .lock()
            .map_err(|_| IdempotencyAuthorityError::Internal)?;
        let record = records
            .get(&key_bytes(key_scope))
            .ok_or(IdempotencyAuthorityError::Corrupt)?;
        record
            .validate()
            .map_err(|_| IdempotencyAuthorityError::Corrupt)?;
        let _ = authority_observed_at;
        Ok(TargetIdempotencyReconcileOutcome::Unchanged)
    }
}

fn authority(direction: ControlDirection) -> AuthorityScope {
    let lineage = TargetLineageId::new("lineage-target-idempotency").unwrap();
    let target_id = TargetId::new(match direction {
        ControlDirection::LocalDesktop => "target-desktop",
        ControlDirection::LocalPhone => "target-phone-surface",
        _ => "target-unexpected",
    })
    .unwrap();
    let mut authority = AuthorityScope::local_desktop(
        lineage,
        target_id,
        AppId::new("app-target-idempotency").unwrap(),
    );
    if direction == ControlDirection::LocalPhone {
        authority.target_kind = TargetKind::PhoneAppSurface;
        authority.deployment_mode = DeploymentMode::MobileEmbedded;
        authority.control_direction = ControlDirection::LocalPhone;
        authority.surface_id = Some(SurfaceId::new("surface-target-idempotency").unwrap());
    }
    authority
}

fn target_session(direction: ControlDirection) -> TargetSession {
    let authority = authority(direction);
    let session_id = SessionId::new("session-target-idempotency").unwrap();
    let capabilities = TargetCapabilitySnapshot {
        authority_scope: authority.clone(),
        session_id: session_id.clone(),
        revision: 1,
        allowed_actions: ["act".to_string()].into(),
        evidence_hash: Sha256::from_bytes([44; 32]),
    };
    let policy = TargetPolicySnapshot {
        authority_scope: authority.clone(),
        revision: 1,
        allowed_actions: [TargetAction::Act].into(),
        human_confirmation_required: false,
    };
    TargetSession {
        authority_scope: authority.clone(),
        session_id,
        session_generation: SessionGeneration::new(2),
        daemon_boot_id: BootId::new("boot-target-idempotency").unwrap(),
        daemon_instance_id: DaemonInstanceId::new("daemon-target-idempotency").unwrap(),
        backend_instance_id: BackendInstanceId::new("backend-target-idempotency").unwrap(),
        protocol_version: ProtocolVersion::CURRENT,
        schema_version: SchemaVersion::PROTOCOL_V1,
        state: TargetSessionState::Ready,
        claim: TargetClaimScope {
            authority_scope: authority,
            claim_id: ClaimId::new("claim-target-idempotency").unwrap(),
            claim_epoch: ClaimEpoch::new(4),
            fence_epoch: FenceEpoch::new(9),
            device_id: None,
        },
        actor_id: ActorId::new("actor-target-idempotency").unwrap(),
        capabilities,
        policy,
        local_lease: None,
        remote_lease: None,
    }
}

fn action(session: &TargetSession) -> TargetActionEnvelope {
    TargetActionEnvelope {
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
        operation_id: OperationId::new("123e4567-e89b-42d3-a456-426614174201").unwrap(),
        actor: ActorIdentity {
            actor_id: session.actor_id.clone(),
            actor_class: ActorClass::AiOrUntrustedSameUser,
            os_user_id: None,
            os_session_id: None,
            harness: None,
        },
        action: ActionPayload::InputText {
            text: mgo_core::phase1::action::SensitiveText::new("target-general action"),
        },
        original_scope: OriginalOperationScope {
            authority: session.authority_scope.clone(),
            actor_id: session.actor_id.clone(),
            claim_scope: None,
            claim_id: session.claim.claim_id.clone(),
            session_id: session.session_id.clone(),
            session_generation: session.session_generation,
            claim_epoch: session.claim.claim_epoch,
            fence_epoch: session.claim.fence_epoch,
        },
        idempotency_key: IdempotencyKey::new("retry-target-general").unwrap(),
        canonical_hash: CanonicalRequestHash::from_bytes([80; 32]),
        payload_hash: CanonicalRequestHash::from_bytes([81; 32]),
        remote_lease_id: None,
    }
}

fn reservation(
    action: &TargetActionEnvelope,
    requested_at: TimestampMs,
) -> IdempotencyReservationRequest {
    IdempotencyReservationRequest {
        device_id: action.authority_scope.device_id.clone(),
        actor_id: action.actor.actor_id.clone(),
        original_scope: action.original_scope.clone(),
        idempotency_key: action.idempotency_key.clone(),
        canonical_hash: action.canonical_hash,
        operation_id: action.operation_id.clone(),
        requested_at,
    }
}

fn terminal_result(action: &TargetActionEnvelope) -> TargetOperationResult {
    TargetOperationResult {
        schema_version: SchemaVersion::RESULT_V1,
        authority_scope: action.original_scope.authority.clone(),
        session_id: action.original_scope.session_id.clone(),
        claim_id: action.original_scope.claim_id.clone(),
        claim_epoch: action.original_scope.claim_epoch,
        fence_epoch: action.original_scope.fence_epoch,
        actor_id: action.original_scope.actor_id.clone(),
        operation_id: action.operation_id.clone(),
        state: OperationState::Completed,
        outcome: OperationOutcome::Completed,
        was_dispatched: WasDispatched::True,
        effect_confirmation: EffectConfirmation::NotRequested,
        delivery_disposition: DeliveryDisposition::DeliveredUnverified,
        lease_invalidated: false,
        error: None,
        evidence: None,
        accepted_at: TimestampMs(20),
        dispatched_at: Some(TimestampMs(21)),
        finished_at: Some(TimestampMs(22)),
        reconciled_at: None,
    }
}

#[test]
fn desktop_and_phone_surface_keep_same_key_across_restart_without_device_identity() {
    for direction in [ControlDirection::LocalDesktop, ControlDirection::LocalPhone] {
        let session = target_session(direction);
        let first = action(&session);
        first
            .validate_against_session(&session, TimestampMs(20))
            .unwrap();
        let request = reservation(&first, TimestampMs(20));
        let ledger = MemoryTargetAuthority::default();

        let TargetIdempotencyReserveOutcome::Reserved { record } =
            ledger.reserve(&request, TimestampMs(20)).unwrap()
        else {
            panic!("first reservation must be reserved");
        };
        assert!(record.device_id.is_none());
        assert!(record.original_scope.claim_scope.is_none());
        assert!(record.target_terminal_result.is_none());

        let mut restarted = session.clone();
        restarted.session_generation = SessionGeneration::new(3);
        restarted.daemon_boot_id = BootId::new("boot-restarted").unwrap();
        restarted.daemon_instance_id = DaemonInstanceId::new("daemon-restarted").unwrap();
        restarted.backend_instance_id = BackendInstanceId::new("backend-restarted").unwrap();
        let mut retry = action(&restarted);
        retry.original_scope = first.original_scope.clone();
        retry.operation_id = first.operation_id.clone();
        retry.idempotency_key = first.idempotency_key.clone();
        retry.canonical_hash = first.canonical_hash;
        retry.payload_hash = first.payload_hash;
        retry
            .validate_against_session(&restarted, TimestampMs(30))
            .unwrap();
        let retry_request = reservation(&retry, TimestampMs(30));
        let TargetIdempotencyReserveOutcome::DuplicateInProgress { record: duplicate } =
            ledger.reserve(&retry_request, TimestampMs(30)).unwrap()
        else {
            panic!("restart retry must resolve the retained operation");
        };
        assert_eq!(duplicate.operation_id, first.operation_id);
        assert_eq!(duplicate.original_scope, first.original_scope);
        assert!(duplicate.device_id.is_none());

        let key_scope = request.key_scope().unwrap();
        ledger
            .record_dispatch_intent(&key_scope, &first.operation_id)
            .unwrap();
        let result = terminal_result(&first);
        let completed = ledger
            .complete(&key_scope, &first.operation_id, result.clone())
            .unwrap();
        assert!(completed.device_id.is_none());
        assert_eq!(completed.target_terminal_result, Some(result));
        let TargetIdempotencyLookupOutcome::Terminal {
            record: retained,
            validity: current,
        } = ledger.lookup(&key_scope, TimestampMs(40)).unwrap()
        else {
            panic!("terminal lookup must return the durable record");
        };
        assert_eq!(retained, completed);
        assert!(current.claim_current && current.session_current && current.lease_valid);
        assert!(retained.device_id.is_none());
        assert!(retained.target_terminal_result.is_some());
        assert!(retained.terminal_result.is_none());

        let mut conflict = retry_request;
        conflict.canonical_hash = CanonicalRequestHash::from_bytes([82; 32]);
        assert!(matches!(
            ledger.reserve(&conflict, TimestampMs(40)),
            Ok(TargetIdempotencyReserveOutcome::Conflict { .. })
        ));

        let mut wrong_runtime = retry;
        wrong_runtime.backend_instance_id = BackendInstanceId::new("backend-wrong").unwrap();
        assert!(
            wrong_runtime
                .validate_against_session(&restarted, TimestampMs(30))
                .is_err()
        );
    }
}

#[test]
fn phone_surface_transfer_retains_the_original_scope_and_key_without_a_source_device() {
    let source_session = target_session(ControlDirection::LocalPhone);
    let source_action = action(&source_session);
    let request = reservation(&source_action, TimestampMs(20));
    let ledger = MemoryTargetAuthority::default();
    let TargetIdempotencyReserveOutcome::Reserved { record: _ } =
        ledger.reserve(&request, TimestampMs(20)).unwrap()
    else {
        panic!("first reservation must be reserved");
    };
    let key_scope = request.key_scope().unwrap();
    ledger
        .complete(
            &key_scope,
            &source_action.operation_id,
            terminal_result(&source_action),
        )
        .unwrap();
    let TargetIdempotencyLookupOutcome::Terminal { record, .. } =
        ledger.lookup(&key_scope, TimestampMs(40)).unwrap()
    else {
        panic!("terminal lookup must return the durable record");
    };

    let mut destination = authority(ControlDirection::LocalPhone);
    destination.target_id = TargetId::new("target-host").unwrap();
    destination.target_kind = TargetKind::ConnectedPhone;
    destination.deployment_mode = DeploymentMode::DesktopInstallation;
    destination.control_direction = ControlDirection::ConnectedPhone;
    destination.app_id = None;
    destination.surface_id = None;
    destination.device_id = Some(DeviceId::new("device-host").unwrap());
    destination.origin_peer_id = Some(PeerId::new("peer-host").unwrap());
    destination.pairing_id = Some(PairingId::new("pairing-transfer").unwrap());
    destination.remote_principal_id = Some(RemotePrincipalId::new("principal-transfer").unwrap());
    destination.remote_session_generation = Some(SessionGeneration::new(3));

    let grant = DirectionalTransferGrant {
        grant_id: GrantId::new("grant-transfer").unwrap(),
        pairing_id: destination.pairing_id.clone().unwrap(),
        source_peer_id: PeerId::new("peer-phone").unwrap(),
        destination_peer_id: destination.origin_peer_id.clone().unwrap(),
        target_lineage_id: destination.target_lineage_id.clone(),
        source_target_id: source_action.authority_scope.target_id.clone(),
        destination_target_id: destination.target_id.clone(),
        orientation: TransferOrientation::PhoneToHost,
        remote_principal_id: destination.remote_principal_id.clone().unwrap(),
        issued_at: TimestampMs(10),
        expires_at: TimestampMs(100),
    };
    let alias = IdempotencyAlias {
        alias_id: IdempotencyAliasId::new("alias-target-general").unwrap(),
        original_authority_scope: source_action.authority_scope.clone(),
        original_target_id: source_action.authority_scope.target_id.clone(),
        actor_id: source_action.actor.actor_id.clone(),
        idempotency_key: source_action.idempotency_key.clone(),
        canonical_hash: source_action.canonical_hash,
        original_payload_hash: source_action.payload_hash,
        operation_lineage_id: OperationLineageId::new("lineage-target-general-operation").unwrap(),
    };
    let retry = DestinationRetryIdentity {
        destination_target_id: destination.target_id.clone(),
        destination_scope: destination.clone(),
        actor_id: source_action.actor.actor_id.clone(),
        idempotency_key: source_action.idempotency_key.clone(),
        canonical_hash: CanonicalRequestHash::from_bytes([83; 32]),
        payload_hash: source_action.payload_hash,
    };
    let authorization = DestinationAliasAuthorization {
        pairing_id: grant.pairing_id.clone(),
        operation_lineage_id: alias.operation_lineage_id.clone(),
        original_target_id: alias.original_target_id.clone(),
        destination_target_id: destination.target_id.clone(),
        transfer_grant: grant,
        authorized_at: TimestampMs(40),
    };
    let DestinationAliasResolution::RetainedResult {
        original_alias_id,
        record: transferred,
    } = resolve_destination_alias_with_record(&alias, &record, &retry, &authorization).unwrap()
    else {
        panic!("transferred terminal operation must resolve to the retained record");
    };
    assert_eq!(original_alias_id, alias.alias_id);
    assert_eq!(transferred, record);
    assert_eq!(
        transferred.original_scope.authority,
        source_action.authority_scope
    );
    assert!(transferred.device_id.is_none());
    assert!(transferred.target_terminal_result.is_some());

    let mut wrong_orientation = authorization.clone();
    wrong_orientation.transfer_grant.orientation = TransferOrientation::HostToPhone;
    assert!(
        resolve_destination_alias_with_record(&alias, &record, &retry, &wrong_orientation).is_err()
    );
    let mut wrong_destination = retry;
    wrong_destination.destination_scope = authority(ControlDirection::LocalDesktop);
    wrong_destination.destination_target_id = wrong_destination.destination_scope.target_id.clone();
    assert!(
        resolve_destination_alias_with_record(&alias, &record, &wrong_destination, &authorization)
            .is_err()
    );
}

#[test]
fn remote_generation_is_normalized_only_in_lookup_identity() {
    let mut first = authority(ControlDirection::LocalDesktop);
    first.target_kind = TargetKind::ConnectedPhone;
    first.control_direction = ControlDirection::ConnectedPhone;
    first.app_id = None;
    first.device_id = Some(DeviceId::new("device-reconnect").unwrap());
    first.origin_peer_id = Some(PeerId::new("peer-reconnect").unwrap());
    first.pairing_id = Some(PairingId::new("pairing-reconnect").unwrap());
    first.remote_principal_id = Some(RemotePrincipalId::new("principal-reconnect").unwrap());
    first.remote_session_generation = Some(SessionGeneration::new(2));
    let mut second = first.clone();
    second.remote_session_generation = Some(SessionGeneration::new(3));
    let actor = ActorId::new("actor-reconnect").unwrap();
    let key = IdempotencyKey::new("retry-reconnect").unwrap();
    let first_scope = IdempotencyKeyScope::new(
        first.clone(),
        first.target_id.clone(),
        actor.clone(),
        key.clone(),
    )
    .unwrap();
    let second_scope =
        IdempotencyKeyScope::new(second.clone(), second.target_id.clone(), actor, key).unwrap();
    assert_eq!(first_scope, second_scope);
    assert_eq!(
        first_scope.authority_scope().remote_session_generation,
        None
    );
    assert_ne!(first, second);
}
