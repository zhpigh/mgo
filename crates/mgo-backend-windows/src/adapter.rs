//! Windows adapter for the shared item 109 desktop authority/runtime seam.
//!
//! The adapter is backend I/O only. It owns no `DeviceId`, no authority
//! epoch, no idempotency key, no audit record and no peer ownership: the
//! shared `DesktopAuthorityRuntime` keeps every one of those.

use std::sync::Arc;

use mgo_core::phase1::{
    action::{ActionPayload, DispatchAcceptance, DispatchReceipt},
    delivery::{DeliveryDisposition, EffectConfirmation},
    error::ErrorCode,
    identity::{FenceEpoch, TimestampMs},
    result::{OperationOutcome, OperationState, WasDispatched},
    target::{TargetActionEnvelope, TargetOperationResult},
    version::SchemaVersion,
};
use mgo_desktop_runtime::desktop_runtime::model::{
    DesktopAdapterDispatch, DesktopBackendBinding, DesktopInputAdapter,
};

use crate::port::{WindowsAction, WindowsDesktopPort};

/// Windows implementation of the shared desktop input adapter contract.
pub struct WindowsDesktopInputAdapter {
    port: Arc<dyn WindowsDesktopPort>,
}

impl WindowsDesktopInputAdapter {
    /// Bind the adapter to a Windows I/O port.
    pub fn new(port: Arc<dyn WindowsDesktopPort>) -> Self {
        Self { port }
    }

    /// The bound Windows I/O port.
    pub fn port(&self) -> &Arc<dyn WindowsDesktopPort> {
        &self.port
    }

    /// Translate one frozen target action into one atomic Windows event.
    ///
    /// Native reference resolution is a separate scoped adapter seam and is
    /// not reachable from this backend, so it fails closed.
    fn action_for(envelope: &TargetActionEnvelope) -> Result<WindowsAction, ErrorCode> {
        match &envelope.action {
            ActionPayload::Tap { x, y } => Ok(WindowsAction::Click { x: *x, y: *y }),
            ActionPayload::Swipe { x1, y1, x2, y2 } => Ok(WindowsAction::Drag {
                x1: *x1,
                y1: *y1,
                x2: *x2,
                y2: *y2,
            }),
            ActionPayload::InputText { text } => Ok(WindowsAction::Text(
                text.expose_to_authenticated_adapter().to_owned(),
            )),
            ActionPayload::PressKey { key } => Ok(WindowsAction::Key(
                key.expose_to_authenticated_adapter().to_owned(),
            )),
            ActionPayload::UiReference { .. } | ActionPayload::LaunchApp { .. } => {
                Err(ErrorCode::UnsupportedCapability)
            }
        }
    }

    fn observed_at(accepted_at: TimestampMs, dispatched_at: TimestampMs) -> TimestampMs {
        if dispatched_at.0 >= accepted_at.0 {
            dispatched_at
        } else {
            accepted_at
        }
    }

    /// The host accepted and dispatched the event.
    fn dispatched(
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> DesktopAdapterDispatch {
        let observed_at = Self::observed_at(accepted_at, dispatched_at);
        DesktopAdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at,
                accepted_at: Some(accepted_at),
                evidence: None,
            },
            result: TargetOperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                authority_scope: envelope.authority_scope.clone(),
                session_id: envelope.session_id.clone(),
                claim_id: envelope.claim_id.clone(),
                claim_epoch: envelope.claim_epoch,
                fence_epoch: envelope.fence_epoch,
                actor_id: envelope.actor.actor_id.clone(),
                operation_id: envelope.operation_id.clone(),
                state: OperationState::Completed,
                outcome: OperationOutcome::Completed,
                was_dispatched: WasDispatched::True,
                effect_confirmation: EffectConfirmation::Unsupported,
                delivery_disposition: DeliveryDisposition::DeliveredUnverified,
                lease_invalidated: false,
                error: None,
                evidence: None,
                accepted_at,
                dispatched_at: Some(observed_at),
                finished_at: Some(observed_at),
                reconciled_at: None,
            },
        }
    }

    /// The host provably did not accept the event.
    fn not_dispatched(
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
        error: ErrorCode,
    ) -> DesktopAdapterDispatch {
        let observed_at = Self::observed_at(accepted_at, dispatched_at);
        DesktopAdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::NotAccepted,
                observed_at,
                accepted_at: None,
                evidence: None,
            },
            result: TargetOperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                authority_scope: envelope.authority_scope.clone(),
                session_id: envelope.session_id.clone(),
                claim_id: envelope.claim_id.clone(),
                claim_epoch: envelope.claim_epoch,
                fence_epoch: envelope.fence_epoch,
                actor_id: envelope.actor.actor_id.clone(),
                operation_id: envelope.operation_id.clone(),
                state: OperationState::Failed,
                outcome: OperationOutcome::FailedNoEffect,
                was_dispatched: WasDispatched::False,
                effect_confirmation: EffectConfirmation::NotRequested,
                delivery_disposition: DeliveryDisposition::NotDelivered,
                lease_invalidated: false,
                error: Some(error),
                evidence: None,
                accepted_at,
                dispatched_at: None,
                finished_at: Some(observed_at),
                reconciled_at: None,
            },
        }
    }
}

impl DesktopInputAdapter for WindowsDesktopInputAdapter {
    fn dispatch(
        &self,
        envelope: &TargetActionEnvelope,
        accepted_at: TimestampMs,
        dispatched_at: TimestampMs,
    ) -> Result<DesktopAdapterDispatch, ErrorCode> {
        let action = match Self::action_for(envelope) {
            Ok(action) => action,
            Err(error) => {
                return Ok(Self::not_dispatched(
                    envelope,
                    accepted_at,
                    dispatched_at,
                    error,
                ));
            }
        };
        match self.port.execute(&action) {
            Ok(()) => Ok(Self::dispatched(envelope, accepted_at, dispatched_at)),
            // A known pre-dispatch rejection is committed as a no-effect
            // result. It is never reported as an ambiguous outcome.
            Err(error) if error.is_known_no_effect() => Ok(Self::not_dispatched(
                envelope,
                accepted_at,
                dispatched_at,
                error.error_code(),
            )),
            // The event may have crossed the boundary. The runtime must not
            // learn a no-effect outcome from an ambiguous backend failure.
            Err(error) => Err(error.error_code()),
        }
    }

    fn cancel_and_confirm(
        &self,
        _binding: &DesktopBackendBinding,
        _fence_epoch: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        // The native backend releases a button or key that a failed gesture
        // left held and confirms nothing held honestly. This is not a claim
        // that an interrupted event can be undone.
        self.port
            .cancel_and_confirm()
            .map_err(|error| error.error_code())
    }
}
