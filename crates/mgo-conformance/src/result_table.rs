use crate::model::{
    DeliveryDisposition, EffectConfirmation, OperationOutcome, OperationState, WasDispatched,
};
use serde::Serialize;

/// Exact WP1 architecture §5.4 historical compatibility table.
///
/// The revised effect-confirmation and delivery-disposition dimensions are
/// intentionally not folded into this function. They are separate observations.
pub const fn historical_valid(
    state: OperationState,
    outcome: OperationOutcome,
    was_dispatched: WasDispatched,
) -> bool {
    match state {
        OperationState::Accepted | OperationState::Queued => {
            matches!(outcome, OperationOutcome::Pending)
                && matches!(was_dispatched, WasDispatched::False)
        }
        OperationState::Dispatched => {
            matches!(outcome, OperationOutcome::Pending)
                && matches!(was_dispatched, WasDispatched::True)
        }
        OperationState::CancelRequested => {
            matches!(outcome, OperationOutcome::Pending)
                && matches!(was_dispatched, WasDispatched::False | WasDispatched::True)
        }
        OperationState::Completed => {
            matches!(outcome, OperationOutcome::Completed)
                && matches!(was_dispatched, WasDispatched::True)
        }
        OperationState::Failed => match outcome {
            OperationOutcome::FailedNoEffect => {
                matches!(was_dispatched, WasDispatched::False | WasDispatched::True)
            }
            OperationOutcome::PartialEffect => matches!(was_dispatched, WasDispatched::True),
            OperationOutcome::Unknown => !matches!(was_dispatched, WasDispatched::False),
            OperationOutcome::Pending
            | OperationOutcome::Completed
            | OperationOutcome::NotDispatched => false,
        },
        OperationState::CancelledBeforeDispatch
        | OperationState::TimedOutBeforeDispatch
        | OperationState::Fenced => {
            matches!(outcome, OperationOutcome::NotDispatched)
                && matches!(was_dispatched, WasDispatched::False)
        }
        OperationState::CancelledByBackend => {
            matches!(was_dispatched, WasDispatched::True)
                && matches!(
                    outcome,
                    OperationOutcome::FailedNoEffect
                        | OperationOutcome::PartialEffect
                        | OperationOutcome::Completed
                        | OperationOutcome::Unknown
                )
        }
        OperationState::OutcomeUnknown => {
            matches!(outcome, OperationOutcome::Unknown)
                && !matches!(was_dispatched, WasDispatched::False)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HistoricalRow {
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub valid: bool,
}

pub fn historical_rows() -> Vec<HistoricalRow> {
    let mut rows = Vec::with_capacity(11 * 6 * 3);
    for state in OperationState::ALL {
        for outcome in OperationOutcome::ALL {
            for was_dispatched in WasDispatched::ALL {
                rows.push(HistoricalRow {
                    state,
                    outcome,
                    was_dispatched,
                    valid: historical_valid(state, outcome, was_dispatched),
                });
            }
        }
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EffectDeliveryRow {
    pub effect_confirmation: EffectConfirmation,
    pub delivery_disposition: DeliveryDisposition,
    pub observation_evidence_present: bool,
    pub dispatched: bool,
    pub valid: bool,
    pub observation_evidence_required: bool,
    pub confirmed_iff_delivered_verified: bool,
}

/// The completed effect anchor is exact: completed state/outcome and a known
/// positive dispatch fact. Unknown or negative dispatch facts cannot anchor it.
pub fn effect_anchor_valid(result: &crate::model::OperationResult) -> bool {
    result.state == OperationState::Completed
        && result.outcome == OperationOutcome::Completed
        && result.was_dispatched == WasDispatched::True
}

pub const fn effect_delivery_valid(
    effect_confirmation: EffectConfirmation,
    delivery_disposition: DeliveryDisposition,
    observation_evidence_present: bool,
) -> bool {
    let requires_evidence = matches!(
        effect_confirmation,
        EffectConfirmation::Confirmed
            | EffectConfirmation::NotObserved
            | EffectConfirmation::Contradicted
    );
    let delivery_valid = matches!(
        delivery_disposition,
        DeliveryDisposition::DeliveryUncertain
            | DeliveryDisposition::DeliveredUnverified
            | DeliveryDisposition::DeliveredVerified
            | DeliveryDisposition::Unknown
    );
    delivery_valid
        && (!requires_evidence || observation_evidence_present)
        && (matches!(
            (effect_confirmation, delivery_disposition),
            (
                EffectConfirmation::Confirmed,
                DeliveryDisposition::DeliveredVerified
            )
        ) || (!matches!(effect_confirmation, EffectConfirmation::Confirmed)
            && !matches!(delivery_disposition, DeliveryDisposition::DeliveredVerified)))
}

/// Final WP1 compatibility matrix: 7 effects × 5 delivery dispositions × 2
/// observation-evidence states. The compatibility matrix fixes dispatch to true.
pub fn effect_delivery_rows() -> Vec<EffectDeliveryRow> {
    let mut rows = Vec::with_capacity(7 * 5 * 2);
    for effect_confirmation in EffectConfirmation::ALL {
        for delivery_disposition in DeliveryDisposition::ALL {
            for observation_evidence_present in [false, true] {
                let observation_evidence_required = matches!(
                    effect_confirmation,
                    EffectConfirmation::Confirmed
                        | EffectConfirmation::NotObserved
                        | EffectConfirmation::Contradicted
                );
                rows.push(EffectDeliveryRow {
                    effect_confirmation,
                    delivery_disposition,
                    observation_evidence_present,
                    dispatched: true,
                    valid: effect_delivery_valid(
                        effect_confirmation,
                        delivery_disposition,
                        observation_evidence_present,
                    ),
                    observation_evidence_required,
                    confirmed_iff_delivered_verified: true,
                });
            }
        }
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryKeyMode {
    SameKeySamePayload,
    SameKeyDifferentPayload,
    NewKey,
}

impl RetryKeyMode {
    pub const ALL: [Self; 3] = [
        Self::SameKeySamePayload,
        Self::SameKeyDifferentPayload,
        Self::NewKey,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryTransferStage {
    BeforeTransfer,
    DuringTransfer,
    AfterTransfer,
}

impl RetryTransferStage {
    pub const ALL: [Self; 3] = [
        Self::BeforeTransfer,
        Self::DuringTransfer,
        Self::AfterTransfer,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DestinationState {
    ImportIncomplete,
    Active,
    Ready,
}

impl DestinationState {
    pub const ALL: [Self; 3] = [Self::ImportIncomplete, Self::Active, Self::Ready];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RetryRow {
    pub delivery_disposition: DeliveryDisposition,
    pub key_mode: RetryKeyMode,
    pub transfer_stage: RetryTransferStage,
    pub destination_state: DestinationState,
    pub authority_owner: &'static str,
    pub disposition: &'static str,
    pub redispatch_allowed: bool,
    pub error: Option<&'static str>,
    pub normative_ready_state: bool,
}

/// Final WP1 retry matrix: 5 deliveries × 3 key modes × 3 transfer stages × 3
/// destination states. Same-key/same-payload never redispatches, and a new key
/// is admitted only for proven non-delivery while authority is ready.
pub fn retry_decision(
    delivery_disposition: DeliveryDisposition,
    key_mode: RetryKeyMode,
    transfer_stage: RetryTransferStage,
    destination_state: DestinationState,
) -> RetryRow {
    let authority_owner = match transfer_stage {
        RetryTransferStage::BeforeTransfer | RetryTransferStage::DuringTransfer => "source",
        RetryTransferStage::AfterTransfer => "destination",
    };
    let mut redispatch_allowed = false;
    let (disposition, error) = if transfer_stage == RetryTransferStage::DuringTransfer {
        (
            "mutation_disabled_during_transfer",
            Some("ownership_uncertain"),
        )
    } else if transfer_stage == RetryTransferStage::AfterTransfer
        && destination_state == DestinationState::ImportIncomplete
    {
        ("transfer_incomplete", Some("transfer_incomplete"))
    } else {
        match key_mode {
            RetryKeyMode::SameKeyDifferentPayload => {
                ("idempotency_conflict", Some("idempotency_conflict"))
            }
            RetryKeyMode::SameKeySamePayload => {
                if delivery_disposition == DeliveryDisposition::NotDelivered {
                    ("return_retained", None)
                } else {
                    ("observe_and_reconcile", None)
                }
            }
            RetryKeyMode::NewKey => {
                if transfer_stage == RetryTransferStage::AfterTransfer
                    && destination_state == DestinationState::Active
                {
                    (
                        "mutation_disabled_during_transfer",
                        Some("ownership_uncertain"),
                    )
                } else if delivery_disposition == DeliveryDisposition::NotDelivered {
                    redispatch_allowed = true;
                    ("admit_new_operation", None)
                } else {
                    ("observe_and_reconcile", None)
                }
            }
        }
    };
    RetryRow {
        delivery_disposition,
        key_mode,
        transfer_stage,
        destination_state,
        authority_owner,
        disposition,
        redispatch_allowed,
        error,
        normative_ready_state: transfer_stage == RetryTransferStage::AfterTransfer
            && destination_state == DestinationState::Ready,
    }
}

pub fn retry_rows() -> Vec<RetryRow> {
    let mut rows = Vec::with_capacity(5 * 3 * 3 * 3);
    for delivery_disposition in DeliveryDisposition::ALL {
        for key_mode in RetryKeyMode::ALL {
            for transfer_stage in RetryTransferStage::ALL {
                for destination_state in DestinationState::ALL {
                    rows.push(retry_decision(
                        delivery_disposition,
                        key_mode,
                        transfer_stage,
                        destination_state,
                    ));
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_exhaustive() {
        assert_eq!(historical_rows().len(), 198);
        assert_eq!(effect_delivery_rows().len(), 70);
        assert_eq!(retry_rows().len(), 135);
    }

    #[test]
    fn final_retry_partitions_are_exact() {
        let rows = retry_rows();
        assert_eq!(
            rows.iter().filter(|row| row.normative_ready_state).count(),
            15
        );
        assert_eq!(
            rows.iter().filter(|row| !row.normative_ready_state).count(),
            120
        );
    }

    #[test]
    fn same_key_after_transfer_observes_unless_delivery_is_proven_absent() {
        let observe = retry_decision(
            DeliveryDisposition::Unknown,
            RetryKeyMode::SameKeySamePayload,
            RetryTransferStage::AfterTransfer,
            DestinationState::Ready,
        );
        assert_eq!(observe.disposition, "observe_and_reconcile");
        assert_eq!(observe.error, None);
        assert!(!observe.redispatch_allowed);

        let retained = retry_decision(
            DeliveryDisposition::NotDelivered,
            RetryKeyMode::SameKeySamePayload,
            RetryTransferStage::AfterTransfer,
            DestinationState::Ready,
        );
        assert_eq!(retained.disposition, "return_retained");
        assert_eq!(retained.error, None);
        assert!(!retained.redispatch_allowed);
    }

    #[test]
    fn mutation_and_incomplete_import_precede_payload_resolution() {
        for key_mode in RetryKeyMode::ALL {
            let during = retry_decision(
                DeliveryDisposition::NotDelivered,
                key_mode,
                RetryTransferStage::DuringTransfer,
                DestinationState::Ready,
            );
            assert_eq!(during.disposition, "mutation_disabled_during_transfer");
            assert!(!during.redispatch_allowed);
            assert!(!during.normative_ready_state);

            let incomplete = retry_decision(
                DeliveryDisposition::NotDelivered,
                key_mode,
                RetryTransferStage::AfterTransfer,
                DestinationState::ImportIncomplete,
            );
            assert_eq!(incomplete.disposition, "transfer_incomplete");
            assert!(!incomplete.redispatch_allowed);
            assert!(!incomplete.normative_ready_state);
        }
    }

    #[test]
    fn only_proven_absent_new_keys_redispatch() {
        for row in retry_rows() {
            if row.redispatch_allowed {
                assert_eq!(row.key_mode, RetryKeyMode::NewKey);
                assert_eq!(row.delivery_disposition, DeliveryDisposition::NotDelivered);
                assert!(
                    row.transfer_stage == RetryTransferStage::BeforeTransfer
                        || (row.transfer_stage == RetryTransferStage::AfterTransfer
                            && row.destination_state == DestinationState::Ready)
                );
            }
        }
    }

    #[test]
    fn completed_effect_anchor_requires_positive_dispatch() {
        let mut result = crate::transfer::unknown_result("operation:anchor", 10);
        assert!(!effect_anchor_valid(&result));
        result.state = OperationState::Completed;
        result.outcome = OperationOutcome::Completed;
        assert!(!effect_anchor_valid(&result));
        result.was_dispatched = WasDispatched::True;
        assert!(effect_anchor_valid(&result));
        result.was_dispatched = WasDispatched::Unknown;
        assert!(!effect_anchor_valid(&result));
    }

    #[test]
    fn confirmed_requires_verified_delivery_and_evidence() {
        assert!(effect_delivery_valid(
            EffectConfirmation::Confirmed,
            DeliveryDisposition::DeliveredVerified,
            true
        ));
        assert!(!effect_delivery_valid(
            EffectConfirmation::Confirmed,
            DeliveryDisposition::DeliveredVerified,
            false
        ));
        assert!(!effect_delivery_valid(
            EffectConfirmation::Confirmed,
            DeliveryDisposition::DeliveredUnverified,
            true
        ));
        assert!(effect_delivery_valid(
            EffectConfirmation::NotRequested,
            DeliveryDisposition::DeliveryUncertain,
            false
        ));
    }

    #[test]
    fn dispatched_work_cannot_be_fenced_not_dispatched() {
        assert!(!historical_valid(
            OperationState::Fenced,
            OperationOutcome::NotDispatched,
            WasDispatched::True
        ));
    }
}
