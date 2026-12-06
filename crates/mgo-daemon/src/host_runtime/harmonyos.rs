//! HarmonyOS mock input adapter for the existing WP3 SessionRuntime.
//!
//! The adapter owns only bounded backend I/O and a device-domain fence guard.
//! Claims, sessions, leases, durable idempotency, audit, human grants, and peer
//! transitions remain exclusively owned by `SessionRuntime`.

use std::{sync::Mutex, time::Duration};

use mgo_backend_harmonyos::{
    HarmonyControlSession, HarmonyTransport, MockHarmonyTransport, TransportFailure,
};
use mgo_core::{
    Action,
    phase1::{
        ActionPayload, DeviceSession, ErrorCode,
        action::{ActionEnvelope, DispatchAcceptance, DispatchReceipt},
        identity::{
            ActorId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, OperationId, SessionId, TimestampMs,
        },
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
    },
};

use super::runtime::{AdapterDispatch, HumanActionSubmission, InputAdapter, RecoveryBinding};

/// Maximum per-operation mock I/O bound. This does not implement a real HarmonyOS
/// transport and never opens a device, network, or host-input channel.
pub const HARMONYOS_MOCK_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// InputAdapter implementation over a connected, permission-granted mock port.
///
/// Construct with [`Self::connected_mock`], or supply an existing transport that
/// has completed discovery, local pairing, connect, and permission grant. The
/// runtime must call [`Self::initialize_fence`] immediately after opening its
/// session and before admitting work.
pub struct HarmonyOsInputAdapter<T: HarmonyTransport> {
    control: Mutex<HarmonyControlSession<T>>,
    binding: Mutex<Option<SessionBinding>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionBinding {
    device_id: DeviceId,
    session_id: SessionId,
    claim_id: ClaimId,
    claim_epoch: ClaimEpoch,
    recovery_only: bool,
}

impl<T: HarmonyTransport> HarmonyOsInputAdapter<T> {
    pub fn new(control: HarmonyControlSession<T>) -> Self {
        Self {
            control: Mutex::new(control),
            binding: Mutex::new(None),
        }
    }

    /// Bind this connected device to the WP3 session and adopt its authoritative
    /// fence without advancing either one.
    pub fn initialize_fence(&self, session: &DeviceSession) -> Result<(), ErrorCode> {
        let mut binding = self.binding.lock().expect("harmonyos adapter binding lock");
        if binding.is_some() {
            return Err(ErrorCode::InvalidLease);
        }
        let mut control = self.control.lock().expect("harmonyos adapter lock");
        if control.device_local_id() != Some(session.device_id.as_str()) {
            return Err(ErrorCode::UnknownDevice);
        }
        control
            .initialize_authoritative_fence(session.fence_epoch.get())
            .map_err(map_control_error)?;
        *binding = Some(SessionBinding {
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            recovery_only: false,
        });
        Ok(())
    }

    pub fn generation(&self) -> u64 {
        self.control
            .lock()
            .expect("harmonyos adapter lock")
            .generation()
    }

    pub fn fence(&self) -> u64 {
        self.control.lock().expect("harmonyos adapter lock").fence()
    }

    fn dispatch_for(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        claim_id: &ClaimId,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
        operation_id: OperationId,
        actor_id: ActorId,
        action: &ActionPayload,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        let action = to_device_action(action)?;
        let binding = self.binding.lock().expect("harmonyos adapter binding lock");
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
        let mut control = self.control.lock().expect("harmonyos adapter lock");
        if control.generation() == 0 {
            return Err(ErrorCode::StaleSession);
        }
        if fence_epoch.get() != control.fence() {
            return Err(ErrorCode::StaleFence);
        }
        control
            .input_for_authority(fence_epoch.get(), &action, HARMONYOS_MOCK_IO_TIMEOUT)
            .map_err(map_control_error)?;

        // The transport accepts synchronously in this deterministic mock. A real
        // asynchronous backend must return Dispatched here and reconcile through
        // the same runtime rather than pretending synchronous completion.
        let result = OperationResult {
            schema_version: mgo_core::phase1::version::SchemaVersion::RESULT_V1,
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
            effect_confirmation: mgo_core::phase1::delivery::EffectConfirmation::NotRequested,
            delivery_disposition:
                mgo_core::phase1::delivery::DeliveryDisposition::DeliveredUnverified,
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

impl HarmonyOsInputAdapter<MockHarmonyTransport> {
    /// Deterministic fixture constructor for the mock transport. The returned
    /// adapter is connected and permission-granted, but still has no authority
    /// until WP3 supplies a fence.
    ///
    /// The constructor lives in this specialized impl because it builds a
    /// `HarmonyControlSession<MockHarmonyTransport>`; the generic transport
    /// path uses `Self::new`.
    pub fn connected_mock() -> Result<Self, ControlError> {
        let mut control =
            HarmonyControlSession::new(MockHarmonyTransport::new(TransportFailure::None));
        let timeout = HARMONYOS_MOCK_IO_TIMEOUT;
        let device = control
            .discover(timeout)?
            .into_iter()
            .next()
            .ok_or(ControlError::BackendUnavailable)?;
        control.pair_after_local_confirmation(true)?;
        control.connect(device, timeout)?;
        control.grant_permission(timeout)?;
        Ok(Self::new(control))
    }
}

impl<T: HarmonyTransport> InputAdapter for HarmonyOsInputAdapter<T> {
    fn bind_session(&self, session: &DeviceSession) -> Result<(), ErrorCode> {
        self.initialize_fence(session)
    }

    fn bind_recovery(&self, recovery: &RecoveryBinding) -> Result<(), ErrorCode> {
        let mut binding = self.binding.lock().expect("harmonyos adapter binding lock");
        if binding.is_some() {
            return Err(ErrorCode::InvalidLease);
        }
        let mut control = self.control.lock().expect("harmonyos adapter lock");
        if control.device_local_id() != Some(recovery.device_id.as_str()) {
            return Err(ErrorCode::UnknownDevice);
        }
        control
            .initialize_authoritative_fence(recovery.fence_epoch.get())
            .map_err(map_control_error)?;
        *binding = Some(SessionBinding {
            device_id: recovery.device_id.clone(),
            session_id: recovery.session_id.clone(),
            claim_id: recovery.claim_id.clone(),
            claim_epoch: recovery.claim_epoch,
            recovery_only: true,
        });
        Ok(())
    }

    fn dispatch(
        &self,
        envelope: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        // SessionRuntime has already performed admission. Recheck the backend
        // binding here so a caller cannot attach another authority's operation
        // to this connected mock device.
        self.dispatch_for(
            &envelope.device_id,
            &envelope.session_id,
            &envelope.claim_id,
            envelope.claim_epoch,
            envelope.fence_epoch,
            envelope.operation_id.clone(),
            envelope.actor.actor_id.clone(),
            &envelope.action,
            at,
        )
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
        self.dispatch_for(
            &session.device_id,
            &session.session_id,
            &session.claim_id,
            session.claim_epoch,
            session.fence_epoch,
            submission.operation_id.clone(),
            submission.request.actor.actor_id.clone(),
            &submission.request.action,
            at,
        )
    }

    fn cancel_and_confirm(
        &self,
        device_id: &DeviceId,
        session_id: &SessionId,
        fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        let mut binding = self.binding.lock().expect("harmonyos adapter binding lock");
        let current = binding.as_ref().ok_or(ErrorCode::InvalidLease)?;
        if current.device_id != *device_id {
            return Err(ErrorCode::UnknownDevice);
        }
        if current.session_id != *session_id {
            return Err(ErrorCode::StaleSession);
        }
        let mut control = self.control.lock().expect("harmonyos adapter lock");
        control
            .cancel_and_confirm_fence(fence_epoch.get(), HARMONYOS_MOCK_IO_TIMEOUT)
            .map_err(map_control_error)?;
        if current.recovery_only {
            *binding = None;
        }
        Ok(())
    }
}

pub use mgo_core::ControlError;

fn map_control_error(error: ControlError) -> ErrorCode {
    match error {
        ControlError::InvalidLease => ErrorCode::InvalidLease,
        ControlError::HumanOwnsControl => ErrorCode::HumanActionNotAuthorized,
        ControlError::BackendUnavailable => ErrorCode::BackendError,
        ControlError::Timeout => ErrorCode::BackendTimeout,
        ControlError::BackendFailed => ErrorCode::BackendError,
        ControlError::Disconnected => ErrorCode::BackendDisconnected,
        ControlError::Paused => ErrorCode::InvalidRequest,
        ControlError::InvalidAction => ErrorCode::InvalidRequest,
        ControlError::ActorMismatch => ErrorCode::ActorMismatch,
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
        ActionPayload::UiReference { .. } => Err(ErrorCode::UnsupportedCapability),
    }
}
