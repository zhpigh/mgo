use serde::{Deserialize, Serialize};

use crate::phase1::error::ErrorCode;

/// Independent observation of the requested postcondition. Backend completion
/// alone never implies `Confirmed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectConfirmation {
    NotRequested,
    Pending,
    Confirmed,
    NotObserved,
    Contradicted,
    Unknown,
    Unsupported,
}

impl EffectConfirmation {
    pub const ALL: [Self; 7] = [
        Self::NotRequested,
        Self::Pending,
        Self::Confirmed,
        Self::NotObserved,
        Self::Contradicted,
        Self::Unknown,
        Self::Unsupported,
    ];

    pub const fn requires_observation_evidence(self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::NotObserved | Self::Contradicted
        )
    }
}

/// Retry-safety classification for delivery to the target backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DeliveryDisposition {
    NotDelivered,
    DeliveryUncertain,
    DeliveredUnverified,
    DeliveredVerified,
    Unknown,
}

impl DeliveryDisposition {
    pub const ALL: [Self; 5] = [
        Self::NotDelivered,
        Self::DeliveryUncertain,
        Self::DeliveredUnverified,
        Self::DeliveredVerified,
        Self::Unknown,
    ];

    pub const fn requires_observation_or_reconciliation(self) -> bool {
        !matches!(self, Self::NotDelivered)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RetryKeyMode {
    SameKeySamePayload,
    SameKeyDifferentPayload,
    NewKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthorityTransferStage {
    BeforeTransfer,
    DuringTransfer,
    AfterTransfer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RetryAuthorityOwner {
    Source,
    Destination,
}

/// Destination state after transfer. `Active` has atomically committed a
/// verified import and may answer retained-key status, but cannot admit new
/// mutation until `Ready`. `ImportIncomplete` fails closed for every key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DestinationAuthorityState {
    ImportIncomplete,
    Active,
    Ready,
}

impl DestinationAuthorityState {
    pub const ALL: [Self; 3] = [Self::ImportIncomplete, Self::Active, Self::Ready];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RetryDisposition {
    ReturnRetained,
    ObserveAndReconcile,
    AdmitNewOperation,
    IdempotencyConflict,
    MutationDisabledDuringTransfer,
    TransferIncomplete,
    AuthorityTransferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryDecision {
    pub delivery_disposition: DeliveryDisposition,
    pub key_mode: RetryKeyMode,
    pub transfer_stage: AuthorityTransferStage,
    pub destination_state: DestinationAuthorityState,
    pub authority_owner: RetryAuthorityOwner,
    pub disposition: RetryDisposition,
    pub redispatch_allowed: bool,
    pub error: Option<ErrorCode>,
}

/// Normative retry decision table. A retained same-key request never dispatches,
/// including `not_delivered`; a new key is a new operation only when the prior
/// delivery is proven absent and the current authority is ready. During transfer
/// no new mutation is admitted. After transfer, a verified import must exist
/// before any retained-key answer; `active` may answer retained status but new
/// mutation waits for `ready`.
pub fn retry_decision(
    delivery_disposition: DeliveryDisposition,
    key_mode: RetryKeyMode,
    transfer_stage: AuthorityTransferStage,
    destination_state: DestinationAuthorityState,
) -> RetryDecision {
    let authority_owner = match transfer_stage {
        AuthorityTransferStage::BeforeTransfer | AuthorityTransferStage::DuringTransfer => {
            RetryAuthorityOwner::Source
        }
        AuthorityTransferStage::AfterTransfer => RetryAuthorityOwner::Destination,
    };
    // Incomplete import takes precedence after transfer because neither the
    // alias nor its original payload hash can be verified yet. Outside that
    // state, same-key/different-payload is an idempotency conflict.
    let (disposition, redispatch_allowed, error) =
        if transfer_stage == AuthorityTransferStage::DuringTransfer {
            (
                RetryDisposition::MutationDisabledDuringTransfer,
                false,
                Some(ErrorCode::OwnershipUncertain),
            )
        } else if transfer_stage == AuthorityTransferStage::AfterTransfer
            && destination_state == DestinationAuthorityState::ImportIncomplete
        {
            (
                RetryDisposition::TransferIncomplete,
                false,
                Some(ErrorCode::TransferIncomplete),
            )
        } else {
            match key_mode {
                RetryKeyMode::SameKeyDifferentPayload => (
                    RetryDisposition::IdempotencyConflict,
                    false,
                    Some(ErrorCode::IdempotencyConflict),
                ),
                RetryKeyMode::SameKeySamePayload => match transfer_stage {
                    AuthorityTransferStage::BeforeTransfer => (
                        if delivery_disposition.requires_observation_or_reconciliation() {
                            RetryDisposition::ObserveAndReconcile
                        } else {
                            RetryDisposition::ReturnRetained
                        },
                        false,
                        None,
                    ),
                    AuthorityTransferStage::DuringTransfer => (
                        RetryDisposition::MutationDisabledDuringTransfer,
                        false,
                        Some(ErrorCode::OwnershipUncertain),
                    ),
                    AuthorityTransferStage::AfterTransfer => match destination_state {
                        DestinationAuthorityState::ImportIncomplete => (
                            RetryDisposition::TransferIncomplete,
                            false,
                            Some(ErrorCode::TransferIncomplete),
                        ),
                        DestinationAuthorityState::Active | DestinationAuthorityState::Ready => (
                            if delivery_disposition.requires_observation_or_reconciliation() {
                                RetryDisposition::ObserveAndReconcile
                            } else {
                                RetryDisposition::ReturnRetained
                            },
                            false,
                            None,
                        ),
                    },
                },
                RetryKeyMode::NewKey => match transfer_stage {
                    AuthorityTransferStage::DuringTransfer => (
                        RetryDisposition::MutationDisabledDuringTransfer,
                        false,
                        Some(ErrorCode::OwnershipUncertain),
                    ),
                    AuthorityTransferStage::AfterTransfer => match destination_state {
                        DestinationAuthorityState::ImportIncomplete => (
                            RetryDisposition::TransferIncomplete,
                            false,
                            Some(ErrorCode::TransferIncomplete),
                        ),
                        DestinationAuthorityState::Active => (
                            RetryDisposition::MutationDisabledDuringTransfer,
                            false,
                            Some(ErrorCode::OwnershipUncertain),
                        ),
                        DestinationAuthorityState::Ready => match delivery_disposition {
                            DeliveryDisposition::NotDelivered => {
                                (RetryDisposition::AdmitNewOperation, true, None)
                            }
                            DeliveryDisposition::DeliveryUncertain
                            | DeliveryDisposition::DeliveredUnverified
                            | DeliveryDisposition::DeliveredVerified
                            | DeliveryDisposition::Unknown => (
                                RetryDisposition::ObserveAndReconcile,
                                false,
                                Some(ErrorCode::OutcomeUnknown),
                            ),
                        },
                    },
                    AuthorityTransferStage::BeforeTransfer => match delivery_disposition {
                        DeliveryDisposition::NotDelivered => {
                            (RetryDisposition::AdmitNewOperation, true, None)
                        }
                        DeliveryDisposition::DeliveryUncertain
                        | DeliveryDisposition::DeliveredUnverified
                        | DeliveryDisposition::DeliveredVerified
                        | DeliveryDisposition::Unknown => (
                            RetryDisposition::ObserveAndReconcile,
                            false,
                            Some(ErrorCode::OutcomeUnknown),
                        ),
                    },
                },
            }
        };
    RetryDecision {
        delivery_disposition,
        key_mode,
        transfer_stage,
        destination_state,
        authority_owner,
        disposition,
        redispatch_allowed,
        error,
    }
}

/// The 15 `after_transfer` + `ready` rows are the normative steady-state table.
/// The remaining 120 rows make before/during-transfer and incomplete/active
/// recovery behavior explicit.
pub const NORMATIVE_RETRY_DECISION_ROWS: usize = 5 * 3;
pub const RETRY_DECISION_ROWS: usize = 5 * 3 * 3 * 3;
