use mgo_core::phase1::{
    action::{ActionEnvelope, ActionPayload},
    audit::AuditRecord,
    error::ContractError,
    human::{ActorClass, HumanTakeoverRequest, validate_takeover_transition},
    identity::TimestampMs,
    observation::{
        FrameStreamEvent, UiTreeSnapshot, validate_credit_grant, validate_frame_stream_event,
        validate_frame_subscription, validate_tree_invalidation, validate_ui_reference,
        validate_ui_reference_with_expected,
        validate_ui_tree as validate_ui_tree_snapshot_contract, validate_ui_tree_cache_policy,
    },
    result::OperationResult,
    session::MAX_LEASE_TTL_MS,
    version::{ProtocolVersion, SchemaVersion},
};

use super::envelope::{
    ClientRequest, EventEnvelope, ProtocolEnvelope, ResponseBody, ResponseData, ServerEvent,
    ServerResponse,
};

/// Decode and validate a bounded request before constructing any typed contract.
/// The byte limit is enforced before JSON parsing so oversized input cannot
/// allocate an unbounded request object at a public wire boundary.
pub fn decode_request_envelope(
    bytes: &[u8],
    negotiated_version: ProtocolVersion,
) -> Result<ProtocolEnvelope<ClientRequest>, ContractError> {
    mgo_core::phase1::bounds::request_bytes(bytes)?;
    let envelope: ProtocolEnvelope<ClientRequest> =
        serde_json::from_slice(bytes).map_err(|_| ContractError::InvalidRequest)?;
    validate_request_envelope(&envelope, negotiated_version)?;
    Ok(envelope)
}

/// Validate exact negotiated version and the payload family's schema version.
pub fn validate_request_envelope(
    envelope: &ProtocolEnvelope<ClientRequest>,
    negotiated_version: ProtocolVersion,
) -> Result<(), ContractError> {
    if envelope.version != negotiated_version {
        return Err(ContractError::VersionMismatch);
    }
    if envelope.schema_version != envelope.payload.schema_version() {
        return Err(ContractError::InvalidRequest);
    }
    validate_client_request(&envelope.payload)
}

/// Validate client request semantics that do not require live daemon state. Live
/// claim/session/lease/fence checks remain mandatory at daemon admission.
pub fn validate_client_request(request: &ClientRequest) -> Result<(), ContractError> {
    let bytes = serde_json::to_vec(request).map_err(|_| ContractError::InvalidRequest)?;
    mgo_core::phase1::bounds::request_bytes(&bytes)?;
    match request {
        ClientRequest::Negotiate { request } => {
            if !request.client_window.contains(request.client_version) {
                return Err(ContractError::IncompatibleVersion);
            }
        }
        ClientRequest::DiscoverTargets { request } => {
            request.actor.validate()?;
            if request.limit == 0 || request.limit > 100 {
                return Err(ContractError::InvalidRequest);
            }
        }
        ClientRequest::GetAuditSummary { request } => {
            request.actor.validate()?;
            if request.limit == 0 || request.limit > 100 {
                return Err(ContractError::InvalidRequest);
            }
        }
        ClientRequest::GetSession { .. } => {}
        ClientRequest::AcquireLease { request } => {
            validate_ttl(request.requested_ttl_ms)?;
            if request.actor.actor_class != ActorClass::AiOrUntrustedSameUser {
                return Err(ContractError::InvalidRequest);
            }
        }
        ClientRequest::RenewLease { request } => validate_ttl(request.requested_ttl_ms)?,
        ClientRequest::ReleaseLease { .. } => {}
        ClientRequest::SubmitAction { action } => {
            if action.actor.actor_class != ActorClass::AiOrUntrustedSameUser {
                return Err(ContractError::InvalidRequest);
            }
            validate_action_shape(action)?;
        }
        ClientRequest::SubmitHumanAction {
            grant_id: _,
            action,
        } => {
            if action.actor.actor_class != ActorClass::HumanBrokerVerified
                || action.actor.os_user_id.is_none()
                || action.actor.os_session_id.is_none()
            {
                return Err(ContractError::InvalidRequest);
            }
            validate_action_shape(action)?;
        }
        ClientRequest::Cancel { .. } => {}
        ClientRequest::HumanTakeover { request } => validate_takeover_request(request)?,
        ClientRequest::EmergencyFence { .. } => {}
        ClientRequest::ReleaseHumanGrant { .. } => {}
        ClientRequest::SubscribeFrames { request } => validate_frame_subscription(request)?,
        ClientRequest::GrantFrameCredits { grant } => validate_credit_grant(grant)?,
        ClientRequest::CloseFrameSubscription { .. } => {}
        ClientRequest::SnapshotUiTree { request } => {
            validate_ui_tree_cache_policy(&request.cache_policy)?;
        }
        ClientRequest::GetTargetSession { session } => session.validate()?,
        ClientRequest::SubmitTargetAction { action } => action.validate()?,
        ClientRequest::ObserveTarget { observation } => observation.validate()?,
        ClientRequest::CancelTarget { request } => request.validate()?,
        ClientRequest::FenceTarget { request } => request.validate()?,
        ClientRequest::PeerBridge { request } => {
            mgo_core::peer_ports::validate_peer_request(request)?;
        }
    }
    Ok(())
}

fn validate_ttl(ttl_ms: u64) -> Result<(), ContractError> {
    if ttl_ms == 0 || ttl_ms > MAX_LEASE_TTL_MS {
        Err(ContractError::InvalidRequest)
    } else {
        Ok(())
    }
}

pub fn validate_action_shape(action: &ActionEnvelope) -> Result<(), ContractError> {
    action
        .validate_typed_constraints()
        .map_err(|_| ContractError::InvalidRequest)
}

fn validate_takeover_request(request: &HumanTakeoverRequest) -> Result<(), ContractError> {
    request.actor.validate()?;
    request.credential.validate()?;
    if request.actor.actor_class != ActorClass::AiOrUntrustedSameUser
        || request.credential.scope.allowed_actions.is_empty()
        || request.credential.expires_at <= request.credential.issued_at
        || request.requested_at < request.credential.issued_at
        || request.requested_at >= request.credential.expires_at
    {
        return Err(ContractError::InvalidRequest);
    }
    Ok(())
}

pub fn decode_server_response(
    bytes: &[u8],
    negotiated_version: ProtocolVersion,
) -> Result<ServerResponse, ContractError> {
    mgo_core::phase1::bounds::request_bytes(bytes)?;
    let response: ServerResponse =
        serde_json::from_slice(bytes).map_err(|_| ContractError::InvalidRequest)?;
    validate_server_response(&response, negotiated_version)?;
    Ok(response)
}

pub fn validate_server_response(
    response: &ServerResponse,
    negotiated_version: ProtocolVersion,
) -> Result<(), ContractError> {
    let bytes = serde_json::to_vec(response).map_err(|_| ContractError::InvalidRequest)?;
    mgo_core::phase1::bounds::request_bytes(&bytes)?;
    if response.version != negotiated_version {
        return Err(ContractError::VersionMismatch);
    }
    match &response.body {
        ResponseBody::Ok { data } => match data {
            ResponseData::Negotiated {
                version,
                server_window,
            } => {
                if *version != negotiated_version || !server_window.contains(*version) {
                    return Err(ContractError::IncompatibleVersion);
                }
            }
            ResponseData::Session { session } => session.validate()?,
            ResponseData::Targets { discovery } => {
                if discovery.targets.len() > 100 {
                    return Err(ContractError::InvalidRequest);
                }
                let mut seen = std::collections::BTreeSet::new();
                for target in &discovery.targets {
                    target.authority_scope.validate()?;
                    if !seen.insert(target.authority_scope.target_id.as_str()) {
                        return Err(ContractError::InvalidRequest);
                    }
                }
            }
            ResponseData::AuditSummary { summary } => {
                if summary.records.len() > 100 {
                    return Err(ContractError::InvalidRequest);
                }
                summary.health.validate()?;
                for item in &summary.records {
                    item.record.validate()?;
                }
            }
            ResponseData::Operation { result } => result.validate()?,
            ResponseData::TargetSession { session } => session.validate()?,
            ResponseData::TargetOperation { result } => result.validate()?,
            ResponseData::TargetObservation { observation } => observation.validate()?,
            ResponseData::TargetCancellation { cancellation } => cancellation.validate()?,
            ResponseData::PeerBridge { reply } => reply.validate_structural()?,
            ResponseData::Cancel { result } => result.validate()?,
            ResponseData::HumanTakeover { decision } => match decision {
                mgo_core::phase1::human::HumanTakeoverDecision::Accepted { transition } => {
                    validate_takeover_transition(transition)?;
                }
                mgo_core::phase1::human::HumanTakeoverDecision::Rejected { .. } => {}
            },
            ResponseData::EmergencyFence { decision } => match decision {
                mgo_core::phase1::human::EmergencyFenceDecision::Fenced {
                    previous_fence_epoch,
                    fence_epoch,
                    journaled,
                    ..
                } => {
                    if *previous_fence_epoch >= *fence_epoch || !*journaled {
                        return Err(ContractError::InvalidRequest);
                    }
                }
                mgo_core::phase1::human::EmergencyFenceDecision::Degraded { .. }
                | mgo_core::phase1::human::EmergencyFenceDecision::Rejected { .. } => {}
            },
            ResponseData::FrameSubscribed {
                initial_credits, ..
            } => {
                if *initial_credits == 0 {
                    return Err(ContractError::InvalidFrameCredit);
                }
            }
            ResponseData::CreditsGranted { grant } => validate_credit_grant(grant)?,
            ResponseData::UiTree { snapshot } => validate_ui_tree(snapshot)?,
            ResponseData::Lease { lease } => lease.validate()?,
            ResponseData::Unit => {}
            ResponseData::ActionAccepted {
                operation_id,
                idempotency_key,
            } => {
                // Opaque typed IDs/key are already constructor-validated. The
                // response variant carries no additional domain invariants.
                let _ = (operation_id, idempotency_key);
            }
            ResponseData::HumanGrantReleased { grant } => grant.validate()?,
            ResponseData::SubscriptionClosed { key } => key.validate()?,
        },
        ResponseBody::Err { error } => error.validate()?,
    }
    Ok(())
}

/// Decode and validate a bounded event before constructing any typed contract.
pub fn decode_event_envelope(
    bytes: &[u8],
    negotiated_version: ProtocolVersion,
) -> Result<EventEnvelope, ContractError> {
    mgo_core::phase1::bounds::event_bytes(bytes)?;
    let event: EventEnvelope =
        serde_json::from_slice(bytes).map_err(|_| ContractError::InvalidRequest)?;
    validate_event_envelope(&event, negotiated_version)?;
    Ok(event)
}

pub fn validate_event_envelope(
    event: &EventEnvelope,
    negotiated_version: ProtocolVersion,
) -> Result<(), ContractError> {
    let bytes = serde_json::to_vec(event).map_err(|_| ContractError::InvalidRequest)?;
    mgo_core::phase1::bounds::event_bytes(&bytes)?;
    if event.version != negotiated_version {
        return Err(ContractError::VersionMismatch);
    }
    match &event.event {
        ServerEvent::Discovery { event: discovery } => {
            discovery.validate()?;
            if discovery.event_id != event.event_id || discovery.observed_at != event.occurred_at {
                return Err(ContractError::InvalidRequest);
            }
        }
        ServerEvent::SessionChanged { session } => session.validate()?,
        ServerEvent::FenceChanged {
            previous_fence_epoch,
            fence_epoch,
            ..
        } => {
            if previous_fence_epoch >= fence_epoch {
                return Err(ContractError::StaleFence);
            }
        }
        ServerEvent::OperationResult { result } => result.validate()?,
        ServerEvent::TargetSessionChanged { session } => session.validate()?,
        ServerEvent::TargetOperationResult { result } => result.validate()?,
        ServerEvent::TargetObservation { observation } => observation.validate()?,
        ServerEvent::TargetCancellation { cancellation } => cancellation.validate()?,
        ServerEvent::TargetFenced { request } => request.validate()?,
        ServerEvent::Audit { record } => {
            validate_audit_record(record)?;
            if record.event_id != event.event_id
                || record.sequence != event.sequence
                || record.occurred_at != event.occurred_at
            {
                return Err(ContractError::InvalidRequest);
            }
        }
        ServerEvent::Frame { event } => validate_frame_event(event)?,
        ServerEvent::TreeInvalidated { event } => validate_tree_invalidation(event)?,
        ServerEvent::CapabilityChanged { change } => change.validate()?,
        ServerEvent::LeaseChanged { lease } => lease.validate()?,
        ServerEvent::Health { health } => health.validate()?,
    }
    Ok(())
}

pub fn validate_frame_event(event: &FrameStreamEvent) -> Result<(), ContractError> {
    validate_frame_stream_event(event)
}

pub fn validate_audit_record(record: &AuditRecord) -> Result<(), ContractError> {
    record.validate()
}

pub fn validate_operation_result(result: &OperationResult) -> Result<(), ContractError> {
    result.validate()
}

pub fn validate_ui_tree(snapshot: &UiTreeSnapshot) -> Result<(), ContractError> {
    validate_ui_tree_snapshot(snapshot)
}

fn validate_ui_tree_snapshot(snapshot: &UiTreeSnapshot) -> Result<(), ContractError> {
    validate_ui_tree_snapshot_contract(snapshot)
}

pub fn validate_reference(
    reference: &mgo_core::phase1::observation::UiNodeReference,
    snapshot: &UiTreeSnapshot,
    now: mgo_core::phase1::identity::TimestampMs,
) -> Result<(), ContractError> {
    validate_ui_reference(reference, snapshot, now)
}

pub fn validate_action_reference(
    action: &ActionPayload,
    snapshot: &UiTreeSnapshot,
    now: TimestampMs,
) -> Result<(), ContractError> {
    match action {
        ActionPayload::UiReference {
            reference,
            expected_revision,
        } => validate_ui_reference_with_expected(reference, *expected_revision, snapshot, now),
        _ => Err(ContractError::InvalidRequest),
    }
}

pub fn require_schema(actual: SchemaVersion, expected: SchemaVersion) -> Result<(), ContractError> {
    if actual == expected {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}
