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
