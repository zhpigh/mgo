use mgo_core::phase1::{
    error::ContractError,
    identity::{OperationId, TimestampMs},
    result::{OperationOutcome, OperationResult, OperationState},
};
use serde::{Deserialize, Serialize};

use crate::{
    error::{ObservationError, ObservationResult},
    scope::ObservationScope,
    state::{StateObservation, StateObservationBuffer},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PredicateEvaluation {
    Satisfied,
    NotSatisfied,
    Contradicted,
    Unsupported,
    Unknown,
}

/// A condition evaluated against fresh, typed state. Implementations must not
/// sleep, capture, perform I/O or infer success from action dispatch.
pub trait WaitPredicate<T> {
    fn id(&self) -> &str;
    fn evaluate(&self, state: &T) -> PredicateEvaluation;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum WaitEvaluation<T> {
    Pending,
    Satisfied { observation: StateObservation<T> },
    Contradicted { observation: StateObservation<T> },
    NotObserved,
    Unsupported,
    Unknown,
    DeadlineExceeded,
}

/// Poll a condition once. Callers re-poll on a fresh observation notification;
/// this API intentionally has no fixed sleep and no autonomous capture loop.
pub fn poll_wait<T: Clone>(
    buffer: &StateObservationBuffer<T>,
    scope: &ObservationScope,
    stream_id: &str,
    predicate: &dyn WaitPredicate<T>,
    deadline: TimestampMs,
    now: TimestampMs,
) -> WaitEvaluation<T> {
    if now >= deadline {
        return WaitEvaluation::DeadlineExceeded;
    }
    let observation = match buffer.get(scope, stream_id, now) {
        Ok(observation) => observation,
        Err(ObservationError::Stale) => return WaitEvaluation::NotObserved,
        Err(_) => return WaitEvaluation::Unknown,
    };
    match predicate.evaluate(&observation.state) {
        PredicateEvaluation::Satisfied => WaitEvaluation::Satisfied {
            observation: observation.clone(),
        },
        PredicateEvaluation::Contradicted => WaitEvaluation::Contradicted {
            observation: observation.clone(),
        },
        PredicateEvaluation::NotSatisfied => WaitEvaluation::Pending,
        PredicateEvaluation::Unsupported => WaitEvaluation::Unsupported,
        PredicateEvaluation::Unknown => WaitEvaluation::Unknown,
    }
}

/// Shared WP1 effect-confirmation dimension. Postcondition observations are kept
/// separately from dispatch/backend outcome semantics; `OperationResult` is not
/// rewritten by this module.
pub use mgo_core::phase1::delivery::EffectConfirmation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectConfirmationEvidence<T> {
    pub operation_id: OperationId,
    pub scope: ObservationScope,
    pub confirmation: EffectConfirmation,
    pub observation: Option<StateObservation<T>>,
    pub reason: Option<&'static str>,
}

fn evidence<T: Clone>(
    result: &OperationResult,
    scope: ObservationScope,
    confirmation: EffectConfirmation,
    observation: Option<StateObservation<T>>,
    reason: Option<&'static str>,
) -> EffectConfirmationEvidence<T> {
    EffectConfirmationEvidence {
        operation_id: result.operation_id.clone(),
        scope,
        confirmation,
        observation,
        reason,
    }
}

pub struct EffectConfirmationOptions<'a> {
    pub stream_id: &'a str,
    pub requested: bool,
    pub deadline: TimestampMs,
}

/// Evaluate an operation postcondition without rewriting dispatch/backend
/// outcome semantics. `confirmed` always carries the exact fresh observation;
/// stale, missing, unsupported or interrupted evidence can never confirm.
pub fn confirm_effect<T: Clone>(
    result: &OperationResult,
    scope: ObservationScope,
    buffer: &StateObservationBuffer<T>,
    predicate: &dyn WaitPredicate<T>,
    options: EffectConfirmationOptions<'_>,
    now: TimestampMs,
) -> ObservationResult<EffectConfirmationEvidence<T>> {
    let EffectConfirmationOptions {
        stream_id,
        requested,
        deadline,
    } = options;
    result.validate().map_err(|error| match error {
        ContractError::InvalidResultTransition => ObservationError::InvalidRequest,
        _ => ObservationError::InvalidRequest,
    })?;
    scope.validate()?;
    if result.device_id != scope.device_id
        || result.session_id != scope.session_id
        || result.fence_epoch != scope.fence_epoch
    {
        return Err(ObservationError::ScopeMismatch);
    }
    if !requested {
        return Ok(evidence(
            result,
            scope,
            EffectConfirmation::NotRequested,
            None,
            Some("postcondition observation was not requested"),
        ));
    }
    if !result.state.is_terminal()
        || result.outcome == OperationOutcome::NotDispatched
        || result.state == OperationState::Fenced
    {
        return Ok(evidence(
            result,
            scope,
            EffectConfirmation::NotObserved,
            None,
            Some("operation has no requested/evidenced dispatched effect to confirm"),
        ));
    }
    match poll_wait(buffer, &scope, stream_id, predicate, deadline, now) {
        WaitEvaluation::Satisfied { observation } => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Confirmed,
            Some(observation),
            Some("fresh scoped postcondition observation satisfied"),
        )),
        WaitEvaluation::Contradicted { observation } => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Contradicted,
            Some(observation),
            Some("fresh scoped observation contradicted the postcondition"),
        )),
        WaitEvaluation::Pending => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Pending,
            None,
            Some("postcondition not yet observed"),
        )),
        WaitEvaluation::NotObserved => Ok(evidence(
            result,
            scope,
            EffectConfirmation::NotObserved,
            None,
            Some("no fresh scoped observation is available"),
        )),
        WaitEvaluation::DeadlineExceeded => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Unknown,
            None,
            Some("observation deadline passed"),
        )),
        WaitEvaluation::Unsupported => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Unsupported,
            None,
            Some("postcondition evaluation is unsupported"),
        )),
        WaitEvaluation::Unknown => Ok(evidence(
            result,
            scope,
            EffectConfirmation::Unknown,
            None,
            Some("postcondition evaluation is inconclusive"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::ObservationStamp;
    use mgo_core::phase1::{
        capability::{EvidenceKind, EvidenceReference, Sha256},
        delivery::DeliveryDisposition,
        identity::{
            ActorId, BootId, ClaimEpoch, ClaimId, DeviceId, EvidenceId, FenceEpoch,
            MonotonicMillis, SessionId,
        },
        result::WasDispatched,
        version::SchemaVersion,
    };

    struct Fixed(PredicateEvaluation);

    impl WaitPredicate<()> for Fixed {
        fn id(&self) -> &str {
            "fixed"
        }

        fn evaluate(&self, _state: &()) -> PredicateEvaluation {
            self.0
        }
    }

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-wait".into(),
            target_id: "target-wait".into(),
            device_id: DeviceId::new("device-wait").unwrap(),
            session_id: SessionId::new("session-wait").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn evidence(observed_at: TimestampMs) -> EvidenceReference {
        EvidenceReference {
            evidence_id: EvidenceId::new("evidence-wait").unwrap(),
            kind: EvidenceKind::MockContract,
            source: "mgo-observation-wait-tests".into(),
            source_version: "1".into(),
            observed_at,
            hash: Sha256::from_bytes([6; 32]),
            interpretation: "deterministic mock wait observation".into(),
        }
    }

    fn completed_result() -> OperationResult {
        OperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            operation_id: OperationId::new("00000000-0000-0000-0000-000000000001").unwrap(),
            device_id: scope().device_id.clone(),
            session_id: scope().session_id.clone(),
            claim_id: ClaimId::new("claim-wait").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: scope().fence_epoch,
            actor_id: ActorId::new("actor-wait").unwrap(),
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            effect_confirmation: EffectConfirmation::Confirmed,
            delivery_disposition: DeliveryDisposition::DeliveredVerified,
            lease_invalidated: false,
            error: None,
            evidence: Some(evidence(TimestampMs(90))),
            accepted_at: TimestampMs(90),
            dispatched_at: Some(TimestampMs(95)),
            finished_at: Some(TimestampMs(100)),
            reconciled_at: None,
        }
    }

    fn observation(fresh_until: u64, discontinuity: bool) -> StateObservation<()> {
        StateObservation {
            scope: scope(),
            stream_id: "wait-state".into(),
            generation: 1,
            stamp: ObservationStamp {
                capture_clock_id: BootId::new("boot-wait").unwrap(),
                captured_at: MonotonicMillis(100),
                observed_at: TimestampMs(100),
                generation: 1,
                transform_generation: None,
                discontinuity,
            },
            fresh_until: TimestampMs(fresh_until),
            state: (),
            evidence: evidence(TimestampMs(100)),
        }
    }

    fn buffer_with(
        observation: StateObservation<()>,
        now: TimestampMs,
    ) -> StateObservationBuffer<()> {
        let mut buffer = StateObservationBuffer::default();
        buffer.record(observation, now).unwrap();
        buffer
    }

    fn options(requested: bool) -> EffectConfirmationOptions<'static> {
        EffectConfirmationOptions {
            stream_id: "wait-state",
            requested,
            deadline: TimestampMs(400),
        }
    }

    #[test]
    fn poll_wait_is_frozen_clock_and_deadline_bounded() {
        let fresh_observation = observation(500, false);
        let buffer = buffer_with(fresh_observation.clone(), TimestampMs(150));
        let deadline = TimestampMs(400);

        assert_eq!(
            poll_wait(
                &buffer,
                &scope(),
                "wait-state",
                &Fixed(PredicateEvaluation::Satisfied),
                deadline,
                TimestampMs(400),
            ),
            WaitEvaluation::DeadlineExceeded
        );
        assert_eq!(
            poll_wait(
                &buffer,
                &scope(),
                "wait-state",
                &Fixed(PredicateEvaluation::Satisfied),
                deadline,
                TimestampMs(399),
            ),
            WaitEvaluation::Satisfied {
                observation: fresh_observation.clone(),
            }
        );
        assert_eq!(
            poll_wait(
                &buffer,
                &scope(),
                "missing-stream",
                &Fixed(PredicateEvaluation::Satisfied),
                deadline,
                TimestampMs(150),
            ),
            WaitEvaluation::NotObserved
        );

        let stale = buffer_with(observation(200, false), TimestampMs(150));
        assert_eq!(
            poll_wait(
                &stale,
                &scope(),
                "wait-state",
                &Fixed(PredicateEvaluation::Satisfied),
                deadline,
                TimestampMs(250),
            ),
            WaitEvaluation::NotObserved
        );
    }

    #[test]
    fn poll_wait_maps_every_predicate_evaluation() {
        let observation = observation(500, false);
        let buffer = buffer_with(observation.clone(), TimestampMs(150));
        let cases = [
            (
                PredicateEvaluation::Satisfied,
                WaitEvaluation::Satisfied {
                    observation: observation.clone(),
                },
            ),
            (
                PredicateEvaluation::Contradicted,
                WaitEvaluation::Contradicted {
                    observation: observation.clone(),
                },
            ),
            (PredicateEvaluation::NotSatisfied, WaitEvaluation::Pending),
            (
                PredicateEvaluation::Unsupported,
                WaitEvaluation::Unsupported,
            ),
            (PredicateEvaluation::Unknown, WaitEvaluation::Unknown),
        ];

        for (predicate, expected) in cases {
            assert_eq!(
                poll_wait(
                    &buffer,
                    &scope(),
                    "wait-state",
                    &Fixed(predicate),
                    TimestampMs(400),
                    TimestampMs(150),
                ),
                expected
            );
        }
    }

    #[test]
    fn confirm_effect_requires_fresh_scoped_evidence_for_every_confirmation() {
        let result = completed_result();
        assert!(result.validate().is_ok());
        let observation = observation(500, false);
        let buffer = buffer_with(observation.clone(), TimestampMs(150));

        let confirmed = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Satisfied),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(confirmed.operation_id, result.operation_id);
        assert_eq!(confirmed.scope, scope());
        assert_eq!(confirmed.confirmation, EffectConfirmation::Confirmed);
        assert_eq!(confirmed.observation, Some(observation.clone()));
        assert!(confirmed.reason.is_some());

        let not_requested = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Contradicted),
            options(false),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(not_requested.confirmation, EffectConfirmation::NotRequested);
        assert!(not_requested.observation.is_none());

        let contradicted = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Contradicted),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(contradicted.confirmation, EffectConfirmation::Contradicted);
        assert_eq!(contradicted.observation, Some(observation));

        let pending = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::NotSatisfied),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(pending.confirmation, EffectConfirmation::Pending);
        assert!(pending.observation.is_none());

        let unsupported = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Unsupported),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(unsupported.confirmation, EffectConfirmation::Unsupported);
        assert!(unsupported.observation.is_none());

        let unknown = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Unknown),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(unknown.confirmation, EffectConfirmation::Unknown);
        assert!(unknown.observation.is_none());

        let empty = StateObservationBuffer::<()>::default();
        let not_observed = confirm_effect(
            &result,
            scope(),
            &empty,
            &Fixed(PredicateEvaluation::Satisfied),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(not_observed.confirmation, EffectConfirmation::NotObserved);
        assert!(not_observed.observation.is_none());

        let deadline_options = EffectConfirmationOptions {
            stream_id: "wait-state",
            requested: true,
            deadline: TimestampMs(150),
        };
        let past_deadline = confirm_effect(
            &result,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Satisfied),
            deadline_options,
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(past_deadline.confirmation, EffectConfirmation::Unknown);
        assert!(past_deadline.observation.is_none());
    }

    #[test]
    fn confirm_effect_refuses_scope_mismatch_and_invalid_results() {
        let result = completed_result();
        let observation = observation(500, false);
        let buffer = buffer_with(observation, TimestampMs(150));

        let mut other_scope = scope();
        other_scope.device_id = DeviceId::new("device-other").unwrap();
        assert_eq!(
            confirm_effect(
                &result,
                other_scope,
                &buffer,
                &Fixed(PredicateEvaluation::Satisfied),
                options(true),
                TimestampMs(150),
            )
            .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut other_fence = scope();
        other_fence.fence_epoch = FenceEpoch::new(9);
        assert_eq!(
            confirm_effect(
                &result,
                other_fence,
                &buffer,
                &Fixed(PredicateEvaluation::Satisfied),
                options(true),
                TimestampMs(150),
            )
            .unwrap_err(),
            ObservationError::ScopeMismatch
        );

        let mut invalid_result = completed_result();
        invalid_result.evidence = None;
        assert_eq!(
            confirm_effect(
                &invalid_result,
                scope(),
                &buffer,
                &Fixed(PredicateEvaluation::Satisfied),
                options(true),
                TimestampMs(150),
            )
            .unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn confirm_effect_never_confirms_undispatched_or_pending_work() {
        let observation = observation(500, false);
        let buffer = buffer_with(observation, TimestampMs(150));

        let accepted = completed_result().accepted().unwrap();
        let accepted_evidence = confirm_effect(
            &accepted,
            scope(),
            &buffer,
            &Fixed(PredicateEvaluation::Satisfied),
            options(true),
            TimestampMs(150),
        )
        .unwrap();
        assert_eq!(
            accepted_evidence.confirmation,
            EffectConfirmation::NotObserved
        );
        assert!(accepted_evidence.observation.is_none());

        let mut cancelled = completed_result();
        cancelled.state = OperationState::CancelledBeforeDispatch;
        cancelled.outcome = OperationOutcome::NotDispatched;
        cancelled.was_dispatched = WasDispatched::False;
        cancelled.effect_confirmation = EffectConfirmation::NotRequested;
        cancelled.delivery_disposition = DeliveryDisposition::NotDelivered;
        cancelled.dispatched_at = None;
        assert!(cancelled.validate().is_ok());
        assert_eq!(
            confirm_effect(
                &cancelled,
                scope(),
                &buffer,
                &Fixed(PredicateEvaluation::Satisfied),
                options(true),
                TimestampMs(150),
            )
            .unwrap()
            .confirmation,
            EffectConfirmation::NotObserved
        );

        let mut fenced = completed_result();
        fenced.state = OperationState::Fenced;
        fenced.outcome = OperationOutcome::NotDispatched;
        fenced.was_dispatched = WasDispatched::False;
        fenced.effect_confirmation = EffectConfirmation::NotRequested;
        fenced.delivery_disposition = DeliveryDisposition::NotDelivered;
        fenced.dispatched_at = None;
        assert!(fenced.validate().is_ok());
        assert_eq!(
            confirm_effect(
                &fenced,
                scope(),
                &buffer,
                &Fixed(PredicateEvaluation::Satisfied),
                options(true),
                TimestampMs(150),
            )
            .unwrap()
            .confirmation,
            EffectConfirmation::NotObserved
        );
    }
}
