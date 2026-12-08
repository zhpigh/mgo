//! Daemon-local iPhone transport adapter.
//!
//! The platform `IosRuntime` is intentionally excluded: this adapter consumes
//! only the low-level `IosAdapter` port. The caller supplies the numeric
//! platform-session mapping and pairing handle; neither is authority.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use mgo_backend_ios::{
    DeviceInputRequest, InputAuthority, IosAdapter, IosError, IosVersionWindow, LeaseBinding,
    Permission, PermissionDecision,
};
use mgo_core::{
    Action,
    phase1::{
        ActionPayload, DeviceSession, ErrorCode,
        action::{ActionEnvelope, DispatchAcceptance, DispatchReceipt},
        delivery::{DeliveryDisposition, EffectConfirmation},
        identity::{
            ActorId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, GrantId, OperationId, SessionId,
            TimestampMs,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        version::SchemaVersion,
    },
};

use super::runtime::{AdapterDispatch, HumanActionSubmission, InputAdapter, RecoveryBinding};

pub const IOS_IO_TIMEOUT: Duration = Duration::from_secs(5);

struct Binding {
    device_id: DeviceId,
    session_id: SessionId,
    claim_id: ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    recovery_only: bool,
}

/// The authority context of one dispatched operation.
///
/// The fields are grouped so the adapter carries a single named context
/// instead of a positional argument list. Grouping is shape-only: the same
/// device, session, claim, fence, actor, human grant, and action reach the
/// platform port.
struct DispatchContext<'a> {
    device_id: &'a DeviceId,
    session_id: &'a SessionId,
    claim_id: &'a ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    operation_id: OperationId,
    actor_id: ActorId,
    action: &'a ActionPayload,
    human_grant: Option<&'a str>,
    at: TimestampMs,
}

pub struct IosInputAdapter {
    adapter: Arc<dyn IosAdapter>,
    pairing_id: String,
    platform_session_id: u64,
    version: IosVersionWindow,
    timeout: Duration,
    operation: Mutex<()>,
    binding: Mutex<Option<Binding>>,
}

impl IosInputAdapter {
    pub fn new(
        adapter: Arc<dyn IosAdapter>,
        pairing_id: String,
        platform_session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<Self, ErrorCode> {
        if pairing_id.is_empty() || platform_session_id == 0 || timeout.is_zero() {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(Self {
            adapter,
            pairing_id,
            platform_session_id,
            version,
            timeout,
            operation: Mutex::new(()),
            binding: Mutex::new(None),
        })
    }

    fn connect_for(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        claim_id: &ClaimId,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
        recovery_only: bool,
    ) -> Result<(), ErrorCode> {
        let _operation = self.operation.lock().unwrap();
        let mut binding = self.binding.lock().unwrap();
        if binding.is_some() {
            return Err(ErrorCode::InvalidLease);
        }
        let platform = self
            .adapter
            .connect(
                device_id.as_str(),
                &self.pairing_id,
                self.platform_session_id,
                self.version,
                self.timeout,
            )
            .map_err(map_ios_error)?;
        if platform.device_id != device_id.as_str() || !platform.connected {
            return Err(ErrorCode::UnknownDevice);
        }
        self.adapter
            .set_permission(
                device_id.as_str(),
                self.platform_session_id,
                Permission::DeviceInput,
                PermissionDecision::Grant,
                self.timeout,
            )
            .map_err(map_ios_error)?;
        if recovery_only {
            self.adapter
                .clear_human_takeover(device_id.as_str(), self.platform_session_id, self.timeout)
                .map_err(map_ios_error)?;
        }
        *binding = Some(Binding {
            device_id: device_id.clone(),
            session_id: session_id.clone(),
            claim_id: claim_id.clone(),
            claim_epoch,
            fence_epoch,
            recovery_only,
        });
        Ok(())
    }

    fn dispatch_for(&self, dispatch: DispatchContext<'_>) -> Result<AdapterDispatch, ErrorCode> {
        let DispatchContext {
            device_id,
            session_id,
            claim_id,
            claim_epoch,
            fence_epoch,
            operation_id,
            actor_id,
            action,
            human_grant,
            at,
        } = dispatch;
        let action = to_device_action(action)?;
        let _operation = self.operation.lock().unwrap();
        let binding = self.binding.lock().unwrap();
        let binding = binding.as_ref().ok_or(ErrorCode::InvalidLease)?;
        if binding.recovery_only {
            return Err(ErrorCode::InvalidLease);
        }
        if binding.device_id != *device_id {
            return Err(ErrorCode::UnknownDevice);
        }
        if binding.session_id != *session_id
            || binding.claim_id != *claim_id
            || binding.claim_epoch != claim_epoch
        {
            return Err(ErrorCode::StaleSession);
        }
        if binding.fence_epoch != fence_epoch {
            return Err(ErrorCode::StaleFence);
        }
        let authority = match human_grant {
            Some(grant_id) => {
                self.adapter
                    .begin_human_takeover(
                        device_id.as_str(),
                        self.platform_session_id,
                        grant_id,
                        fence_epoch.get(),
                        self.timeout,
                    )
                    .map_err(map_ios_error)?;
                InputAuthority::HumanGrant {
                    device_id: device_id.as_str().to_owned(),
                    session_id: self.platform_session_id,
                    grant_id: grant_id.to_owned(),
                    fence: fence_epoch.get(),
                }
            }
            None => InputAuthority::AiLease(LeaseBinding {
                device_id: device_id.as_str().to_owned(),
                session_id: self.platform_session_id,
                // Backend correlation value only; lease authority remains in
                // SessionRuntime and this number is never consulted by it.
                lease_id: operation_id.as_str().len() as u64,
                fence: fence_epoch.get(),
            }),
        };
        let request = DeviceInputRequest {
            authority,
            action,
            timeout_ms: self.timeout.as_millis() as u64,
            request_id: operation_id.as_str().to_owned(),
            correlation_id: operation_id.as_str().to_owned(),
        };
        if let Err(error) = self.adapter.execute_device_input(&request, self.timeout) {
            if human_grant.is_some() {
                let _ = self.adapter.clear_human_takeover(
                    device_id.as_str(),
                    self.platform_session_id,
                    self.timeout,
                );
            }
            return Err(map_ios_error(error));
        }
        let result = OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id,
            device_id: device_id.clone(),
            session_id: session_id.clone(),
            claim_id: claim_id.clone(),
            claim_epoch,
            fence_epoch,
            actor_id,
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: DeliveryDisposition::DeliveredUnverified,
            lease_invalidated: false,
            error: None,
            evidence: None,
            accepted_at: at,
            dispatched_at: Some(at),
            finished_at: Some(at),
            reconciled_at: None,
        };
        Ok(AdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: at,
                accepted_at: Some(at),
                evidence: None,
            },
            result,
        })
    }
}

impl InputAdapter for IosInputAdapter {
    fn bind_session(&self, session: &DeviceSession) -> Result<(), ErrorCode> {
        self.connect_for(
            &session.device_id,
            &session.session_id,
            &session.claim_id,
            session.claim_epoch,
            session.fence_epoch,
            false,
        )
    }

    fn bind_recovery(&self, recovery: &RecoveryBinding) -> Result<(), ErrorCode> {
        self.connect_for(
            &recovery.device_id,
            &recovery.session_id,
            &recovery.claim_id,
            recovery.claim_epoch,
            recovery.fence_epoch,
            true,
        )
    }

    fn release_human_grant(
        &self,
        session: &DeviceSession,
        _grant_id: &GrantId,
    ) -> Result<(), ErrorCode> {
        let _operation = self.operation.lock().unwrap();
        let binding = self.binding.lock().unwrap();
        let current = binding.as_ref().ok_or(ErrorCode::InvalidLease)?;
        if current.recovery_only {
            return Err(ErrorCode::InvalidLease);
        }
        if current.device_id != session.device_id
            || current.session_id != session.session_id
            || current.claim_id != session.claim_id
            || current.claim_epoch != session.claim_epoch
            || current.fence_epoch != session.fence_epoch
        {
            return Err(ErrorCode::StaleSession);
        }
        self.adapter
            .clear_human_takeover(
                session.device_id.as_str(),
                self.platform_session_id,
                self.timeout,
            )
            .map_err(map_ios_error)
    }

    fn dispatch(
        &self,
        envelope: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.dispatch_for(DispatchContext {
            device_id: &envelope.device_id,
            session_id: &envelope.session_id,
            claim_id: &envelope.claim_id,
            claim_epoch: envelope.claim_epoch,
            fence_epoch: envelope.fence_epoch,
            operation_id: envelope.operation_id.clone(),
            actor_id: envelope.actor.actor_id.clone(),
            action: &envelope.action,
            human_grant: None,
            at,
        })
    }

    fn dispatch_human(
        &self,
        session: &DeviceSession,
        submission: &HumanActionSubmission,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        if submission.request.expected_fence_epoch != session.fence_epoch {
            return Err(ErrorCode::StaleFence);
        }
        let grant_id = submission.request.grant_id.as_str();
        self.dispatch_for(DispatchContext {
            device_id: &session.device_id,
            session_id: &session.session_id,
            claim_id: &session.claim_id,
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
            operation_id: submission.operation_id.clone(),
            actor_id: submission.request.actor.actor_id.clone(),
            action: &submission.request.action,
            human_grant: Some(grant_id),
            at,
        })
    }

    fn cancel_and_confirm(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        let _operation = self.operation.lock().unwrap();
        let mut binding = self.binding.lock().unwrap();
        let current = binding.as_ref().ok_or(ErrorCode::InvalidLease)?;
        if current.device_id != *device_id || current.session_id != *session_id {
            return Err(ErrorCode::StaleSession);
        }
        if fence_epoch.get() != current.fence_epoch.get()
            && fence_epoch.get() != current.fence_epoch.get().saturating_add(1)
        {
            return Err(ErrorCode::StaleFence);
        }
        self.adapter
            .clear_human_takeover(device_id.as_str(), self.platform_session_id, self.timeout)
            .map_err(map_ios_error)?;
        let recovery_only = current.recovery_only;
        if recovery_only {
            *binding = None;
        } else {
            // Adopt the fence already committed by SessionRuntime; the adapter
            // does not perform or authorize a fence transition.
            binding.as_mut().unwrap().fence_epoch = fence_epoch;
        }
        Ok(())
    }
}

fn to_device_action(action: &ActionPayload) -> Result<Action, ErrorCode> {
    action
        .validate_bounds()
        .map_err(|_| ErrorCode::InvalidRequest)?;
    match action {
        ActionPayload::Tap { x, y } => Ok(Action::Tap { x: *x, y: *y }),
        ActionPayload::Swipe { x1, y1, x2, y2 } => Ok(Action::Swipe {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        }),
        ActionPayload::InputText { text } => Ok(Action::InputText {
            text: text.expose_to_authenticated_adapter().to_owned(),
        }),
        ActionPayload::PressKey { key } => Ok(Action::PressKey {
            key: key.expose_to_authenticated_adapter().to_owned(),
        }),
        ActionPayload::UiReference { .. } | ActionPayload::LaunchApp { .. } => {
            Err(ErrorCode::UnsupportedCapability)
        }
    }
}

fn map_ios_error(error: IosError) -> ErrorCode {
    error.code()
}
