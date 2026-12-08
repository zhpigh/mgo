//! Daemon-local Android transport adapter.
//!
//! Only bounded `AndroidTransport` I/O is consumed. The platform crate's
//! high-level adapter, human registry, request journal, and orphan runtime are
//! deliberately not used as daemon authority.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use mgo_backend_android::{AndroidConnectRequest, AndroidError, AndroidTransport};
use mgo_core::{
    Action,
    phase1::{
        ActionPayload, DeviceSession, ErrorCode,
        action::{ActionEnvelope, DispatchAcceptance, DispatchReceipt},
        delivery::{DeliveryDisposition, EffectConfirmation},
        identity::{
            ActorId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, OperationId, SessionId, TimestampMs,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        version::SchemaVersion,
    },
};

use super::runtime::{AdapterDispatch, HumanActionSubmission, InputAdapter, RecoveryBinding};

pub const ANDROID_IO_TIMEOUT: Duration = Duration::from_secs(5);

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
/// device, session, claim, fence, actor, and action reach the transport.
struct DispatchContext<'a> {
    device_id: &'a DeviceId,
    session_id: &'a SessionId,
    claim_id: &'a ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    operation_id: OperationId,
    actor_id: ActorId,
    action: &'a ActionPayload,
    at: TimestampMs,
}

/// `operation` serializes this adapter's synchronous input and cancellation.
/// Cancellation can therefore confirm that no wrapper operation remains in
/// flight; it does not claim to cancel an independent process or ADB server.
pub struct AndroidInputAdapter<T: AndroidTransport> {
    transport: Arc<T>,
    connect: AndroidConnectRequest,
    timeout: Duration,
    operation: Mutex<()>,
    binding: Mutex<Option<Binding>>,
}

impl<T: AndroidTransport> AndroidInputAdapter<T> {
    pub fn new(
        transport: Arc<T>,
        connect: AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<Self, ErrorCode> {
        if timeout.is_zero() {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(Self {
            transport,
            connect,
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
        let descriptor = self
            .transport
            .connect(&self.connect, self.timeout)
            .map_err(map_android_error)?;
        if !descriptor.online || descriptor.device_id != device_id.as_str() {
            return Err(ErrorCode::UnknownDevice);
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
        self.transport
            .execute_device_input(&action, self.timeout)
            .map_err(map_android_error)?;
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

impl<T: AndroidTransport> InputAdapter for AndroidInputAdapter<T> {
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
        self.dispatch_for(DispatchContext {
            device_id: &session.device_id,
            session_id: &session.session_id,
            claim_id: &session.claim_id,
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
            operation_id: submission.operation_id.clone(),
            actor_id: submission.request.actor.actor_id.clone(),
            action: &submission.request.action,
            at,
        })
    }

    fn cancel_and_confirm(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        // The mutex is acquired only after every bounded synchronous input has
        // returned. No transport shutdown/disconnect is performed, so a later
        // runtime-issued human dispatch can still use the same connection.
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
        let recovery_only = current.recovery_only;
        if recovery_only {
            *binding = None;
        } else {
            // Adopt the fence already committed by SessionRuntime. This is not
            // a new authority transition and never advances either epoch.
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

fn map_android_error(error: AndroidError) -> ErrorCode {
    match error {
        AndroidError::InvalidData | AndroidError::InvalidRequest => ErrorCode::InvalidRequest,
        AndroidError::Unsupported => ErrorCode::UnsupportedCapability,
        AndroidError::TransportDisconnected => ErrorCode::BackendDisconnected,
        AndroidError::PairingRequired => ErrorCode::InvalidLease,
        AndroidError::TrustRevoked => ErrorCode::PermissionDenied,
        AndroidError::VersionMismatch => ErrorCode::ProtocolVersionMismatch,
        AndroidError::Timeout => ErrorCode::BackendTimeout,
        AndroidError::AdbUnavailable => ErrorCode::BackendDisconnected,
        AndroidError::BackendFailed => ErrorCode::BackendError,
        AndroidError::FrameTooLarge | AndroidError::UiTreeTooLarge => ErrorCode::InvalidRequest,
        AndroidError::HumanCredentialInvalid => ErrorCode::HumanCredentialInvalid,
        AndroidError::HumanCredentialExpired => ErrorCode::HumanCredentialInvalid,
        AndroidError::HumanCredentialReplayed => ErrorCode::HumanCredentialReplayed,
        AndroidError::HumanCredentialWrongScope => ErrorCode::HumanCredentialInvalid,
        AndroidError::HumanActionNotAuthorized => ErrorCode::HumanActionNotAuthorized,
        AndroidError::BrokerUnavailable => ErrorCode::BrokerUnavailable,
        AndroidError::IdempotencyConflict => ErrorCode::IdempotencyConflict,
        AndroidError::RequestInProgress => ErrorCode::BackendError,
        AndroidError::JournalFailed | AndroidError::AuditUnavailable => ErrorCode::AuditUnavailable,
    }
}
