use super::frame::{FrameDelivery, FrameInputOutcome, FrameInputRequest, FrameNextRequest};
use super::*;
use serde_json::Value;

pub(super) fn route(
    line: &[u8],
    adapter: &Arc<Adapter>,
    runtime: &Arc<SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>>,
    clock: &PhoneApiClock,
) -> Result<Option<Value>, ErrorCode> {
    route_inner(line, adapter, runtime, clock, true)
}

pub(super) fn route_browser(
    line: &[u8],
    adapter: &Arc<Adapter>,
    runtime: &Arc<SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>>,
    clock: &PhoneApiClock,
) -> Result<Option<Value>, ErrorCode> {
    route_inner(line, adapter, runtime, clock, false)
}

fn route_inner(
    line: &[u8],
    adapter: &Arc<Adapter>,
    runtime: &Arc<SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>>,
    clock: &PhoneApiClock,
    require_os_peer: bool,
) -> Result<Option<Value>, ErrorCode> {
    let value: Value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(_) => return Ok(None),
    };
    let Some(op) = value.get("op").and_then(Value::as_str) else {
        return Ok(None);
    };
    if op != "frame_next" && op != "frame_input" {
        return Ok(None);
    }
    let session = runtime.session().ok_or(ErrorCode::StaleSession)?;
    if require_os_peer {
        caller_for_adapter(adapter).verify()?;
    }
    match op {
        "frame_next" => {
            let request: FrameNextRequest = serde_json::from_value(value["request"].clone())
                .map_err(|_| ErrorCode::InvalidRequest)?;
            let key = key_from_next(&request)?;
            let mut provider_guard = adapter.frame_provider.lock().map_err(|_| DENY)?;
            if provider_guard.is_none() {
                let adb = adapter
                    .adb_path
                    .lock()
                    .map_err(|_| DENY)?
                    .clone()
                    .ok_or(ErrorCode::BackendDisconnected)?;
                let source = UsbLaunch::prepare_input(
                    adb,
                    adapter.serial.clone(),
                    adapter.transport_id,
                    super::frame::capture_deadline(),
                )
                .map_err(|_| ErrorCode::UnknownDevice)?;
                *provider_guard = Some(FrameProvider::new(source, &session)?);
            }
            let provider = provider_guard.as_ref().ok_or(ErrorCode::StaleSession)?;
            if key != *provider.key()
                || request.device_id != session.device_id.as_str()
                || request.session_id != session.session_id.as_str()
            {
                return Err(ErrorCode::StaleSession);
            }
            let frame = provider.next(&key, super::frame::capture_deadline())?;
            Ok(Some(
                serde_json::to_value(FrameDelivery::from(&frame))
                    .map_err(|_| ErrorCode::InternalError)?,
            ))
        }
        "frame_input" => {
            let request: FrameInputRequest = serde_json::from_value(value["request"].clone())
                .map_err(|_| ErrorCode::InvalidRequest)?;
            let provider_guard = adapter.frame_provider.lock().map_err(|_| DENY)?;
            let provider = provider_guard.as_ref().ok_or(ErrorCode::StaleSession)?;
            let key = FrameSubscriptionKey {
                device_id: request
                    .device_id
                    .parse()
                    .map_err(|_| ErrorCode::InvalidRequest)?,
                session_id: request
                    .session_id
                    .parse()
                    .map_err(|_| ErrorCode::InvalidRequest)?,
                stream_id: request
                    .stream_id
                    .parse()
                    .map_err(|_| ErrorCode::InvalidRequest)?,
                subscription_id: request
                    .subscription_id
                    .parse()
                    .map_err(|_| ErrorCode::InvalidRequest)?,
            };
            let generation = provider
                .gate()
                .check(
                    &key,
                    request.frame_sequence,
                    request.credit_generation,
                    request.transform_generation,
                )
                .map_err(|reason| match reason {
                    "frame_binding_mismatch" | "stale_frame_sequence" => ErrorCode::StaleSession,
                    "stale_credit_generation" | "stale_transform_generation" => {
                        ErrorCode::StaleFence
                    }
                    _ => ErrorCode::InvalidRequest,
                })?;
            drop(provider_guard);
            let grant_id = adapter
                .active_grant
                .lock()
                .map_err(|_| DENY)?
                .clone()
                .ok_or(ErrorCode::HumanActionNotAuthorized)?;
            let grant = runtime
                .human_grant(&grant_id)
                .ok_or(ErrorCode::HumanActionNotAuthorized)?;
            if grant.device_id != session.device_id
                || grant.session_id != session.session_id
                || grant.fence_epoch != session.fence_epoch
            {
                return Err(ErrorCode::StaleFence);
            }
            let operation_id = request
                .operation_id
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(|_| ErrorCode::InvalidRequest)?
                .unwrap_or(operation()?);
            let idempotency_key = request
                .idempotency_key
                .as_deref()
                .map(IdempotencyKey::new)
                .transpose()?
                .unwrap_or(IdempotencyKey::new(format!(
                    "frame-input-{}",
                    operation_id.as_str()
                ))?);
            *adapter.frame_authorization.lock().map_err(|_| DENY)? =
                Some((operation_id.clone(), generation));
            let submission = HumanActionSubmission {
                operation_id,
                idempotency_key,
                request: HumanActionRequest {
                    grant_id,
                    actor: ActorIdentity {
                        actor_id: grant.actor_id.clone(),
                        actor_class: ActorClass::HumanBrokerVerified,
                        os_user_id: Some(grant.os_user_id.clone()),
                        os_session_id: Some(grant.os_session_id.clone()),
                        harness: None,
                    },
                    action: request.action.into_domain(),
                    expected_fence_epoch: grant.fence_epoch,
                },
            };
            let result = runtime
                .submit_human(submission, clock.context().at, clock.context().now)
                .map_err(|error| error.code)?;
            Ok(Some(
                serde_json::to_value(FrameInputOutcome::Accepted {
                    result: Box::new(result),
                })
                .map_err(|_| ErrorCode::InternalError)?,
            ))
        }
        _ => Ok(None),
    }
}

fn key_from_next(request: &FrameNextRequest) -> Result<FrameSubscriptionKey, ErrorCode> {
    Ok(FrameSubscriptionKey {
        device_id: request
            .device_id
            .parse()
            .map_err(|_| ErrorCode::InvalidRequest)?,
        session_id: request
            .session_id
            .parse()
            .map_err(|_| ErrorCode::InvalidRequest)?,
        stream_id: request
            .stream_id
            .parse()
            .map_err(|_| ErrorCode::InvalidRequest)?,
        subscription_id: request
            .subscription_id
            .parse()
            .map_err(|_| ErrorCode::InvalidRequest)?,
    })
}

fn caller_for_adapter(adapter: &Adapter) -> &Caller {
    &adapter.caller
}
