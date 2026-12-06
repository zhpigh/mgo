use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::phase1::{
    capability::EvidenceReference,
    delivery::{DeliveryDisposition, EffectConfirmation},
    error::{ContractError, ErrorCode},
    identity::{
        ActorId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, OperationId, SessionId, TimestampMs,
    },
    version::SchemaVersion,
};

/// Closed operation lifecycle state. Adding or removing a variant is a
/// protocol-major compatibility change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationState {
    Accepted,
    Queued,
    Dispatched,
    Completed,
    Failed,
    CancelRequested,
    CancelledBeforeDispatch,
    CancelledByBackend,
    TimedOutBeforeDispatch,
    Fenced,
    OutcomeUnknown,
}

impl OperationState {
    pub const ALL: [Self; 11] = [
        Self::Accepted,
        Self::Queued,
        Self::Dispatched,
        Self::Completed,
        Self::Failed,
        Self::CancelRequested,
        Self::CancelledBeforeDispatch,
        Self::CancelledByBackend,
        Self::TimedOutBeforeDispatch,
        Self::Fenced,
        Self::OutcomeUnknown,
    ];

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::CancelledBeforeDispatch
                | Self::CancelledByBackend
                | Self::TimedOutBeforeDispatch
                | Self::Fenced
                | Self::OutcomeUnknown
        )
    }
}

/// Closed side-effect classification. It is independent from lifecycle state
/// except for the exhaustive compatibility table in [`OperationResult::validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OperationOutcome {
    Pending,
    Completed,
    FailedNoEffect,
    PartialEffect,
    NotDispatched,
    Unknown,
}

impl OperationOutcome {
    pub const ALL: [Self; 6] = [
        Self::Pending,
        Self::Completed,
        Self::FailedNoEffect,
        Self::PartialEffect,
        Self::NotDispatched,
        Self::Unknown,
    ];
}

/// Tri-state dispatch fact. `Unknown` is encoded as JSON `null`, never as a
/// string or a fourth boolean-like value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WasDispatched {
    False,
    True,
    Unknown,
}

impl WasDispatched {
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Self::False => Some(false),
            Self::True => Some(true),
            Self::Unknown => None,
        }
    }
}

impl Serialize for WasDispatched {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::False => serializer.serialize_bool(false),
            Self::True => serializer.serialize_bool(true),
            Self::Unknown => serializer.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for WasDispatched {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<bool>::deserialize(deserializer).map(|value| match value {
            Some(false) => Self::False,
            Some(true) => Self::True,
            None => Self::Unknown,
        })
    }
}

/// Identity-free result semantics shared by device-scoped and target-general
/// results. Keeping this validation shared prevents wire or target paths from
/// silently weakening evidence, delivery, lease, or timestamp rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultSemantics<'a> {
    pub schema_version: SchemaVersion,
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    /// Fresh postcondition observation, independent from backend completion.
    pub effect_confirmation: EffectConfirmation,
    /// Explicit retry-safety classification for target-backend delivery.
    pub delivery_disposition: DeliveryDisposition,
    /// Independent of `state` and `outcome`. Dispatched work fenced by takeover
    /// remains completed/failed/unknown, never `fenced/not_dispatched`.
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
    pub evidence: Option<&'a EvidenceReference>,
    pub accepted_at: TimestampMs,
    pub dispatched_at: Option<TimestampMs>,
    pub finished_at: Option<TimestampMs>,
    /// Actual authority observation time for a reconciled unknown outcome;
    /// never inferred from admission, acceptance, or receipt time.
    pub reconciled_at: Option<TimestampMs>,
}

impl ResultSemantics<'_> {
    /// Validate the exhaustive architecture §5.4 transition/result table and
    /// every independent observation, delivery, lease, and timestamp fact.
    /// Invalid combinations are rejected rather than normalized. In particular,
    /// dispatched work can never become `fenced` + `not_dispatched`.
    pub fn validate(self) -> Result<(), ContractError> {
        if self.schema_version != SchemaVersion::RESULT_V1 {
            return Err(ContractError::InvalidResultTransition);
        }
        if self.state.is_terminal() != self.finished_at.is_some() {
            return Err(ContractError::InvalidResultTransition);
        }
        if (self.state == OperationState::OutcomeUnknown) != self.reconciled_at.is_some() {
            return Err(ContractError::InvalidResultTransition);
        }
        if self
            .reconciled_at
            .is_some_and(|reconciled| reconciled < self.accepted_at)
            || self.reconciled_at.is_some_and(|reconciled| {
                self.finished_at
                    .is_some_and(|finished| reconciled < finished)
            })
        {
            return Err(ContractError::InvalidResultTransition);
        }
        if self
            .finished_at
            .is_some_and(|finished| finished < self.accepted_at)
            || self
                .dispatched_at
                .is_some_and(|dispatched| dispatched < self.accepted_at)
            || self.dispatched_at.is_some_and(|dispatched| {
                self.finished_at
                    .is_some_and(|finished| finished < dispatched)
            })
        {
            return Err(ContractError::InvalidResultTransition);
        }
        if self.was_dispatched == WasDispatched::True && self.dispatched_at.is_none() {
            return Err(ContractError::InvalidResultTransition);
        }
        if self.dispatched_at.is_some() && self.was_dispatched != WasDispatched::True {
            return Err(ContractError::InvalidResultTransition);
        }
        if self.state == OperationState::Dispatched
            && (self.was_dispatched != WasDispatched::True || self.dispatched_at.is_none())
        {
            return Err(ContractError::InvalidResultTransition);
        }
        // Adapter dispatch and target-backend delivery are separate facts. A
        // proven adapter dispatch can coexist with uncertain backend delivery;
        // `unknown` is not a substitute for retaining that proven dispatch fact.
        let delivery_valid = match self.delivery_disposition {
            DeliveryDisposition::NotDelivered => self.was_dispatched == WasDispatched::False,
            DeliveryDisposition::DeliveryUncertain => true,
            DeliveryDisposition::DeliveredUnverified | DeliveryDisposition::DeliveredVerified => {
                self.was_dispatched == WasDispatched::True
            }
            DeliveryDisposition::Unknown => true,
        };
        let effect_valid = (!self.effect_confirmation.requires_observation_evidence()
            || self.evidence.is_some())
            && (self.effect_confirmation != EffectConfirmation::Confirmed
                || self.delivery_disposition == DeliveryDisposition::DeliveredVerified)
            && (self.delivery_disposition != DeliveryDisposition::DeliveredVerified
                || self.effect_confirmation == EffectConfirmation::Confirmed);
        if !delivery_valid || !effect_valid {
            return Err(ContractError::InvalidResultTransition);
        }

        if valid_result_table_row(self.state, self.outcome, self.was_dispatched) {
            Ok(())
        } else {
            Err(ContractError::InvalidResultTransition)
        }
    }
}

/// The single closed operation-result schema shared by control, audit and
/// idempotency reconciliation. No field may be inferred from a compound value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationResult {
    pub schema_version: SchemaVersion,
    pub operation_id: OperationId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub actor_id: ActorId,
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub effect_confirmation: EffectConfirmation,
    pub delivery_disposition: DeliveryDisposition,
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
    pub evidence: Option<EvidenceReference>,
    pub accepted_at: TimestampMs,
    pub dispatched_at: Option<TimestampMs>,
    pub finished_at: Option<TimestampMs>,
    pub reconciled_at: Option<TimestampMs>,
}

impl OperationResult {
    pub fn semantics(&self) -> ResultSemantics<'_> {
        ResultSemantics {
            schema_version: self.schema_version,
            state: self.state,
            outcome: self.outcome,
            was_dispatched: self.was_dispatched,
            effect_confirmation: self.effect_confirmation,
            delivery_disposition: self.delivery_disposition,
            lease_invalidated: self.lease_invalidated,
            error: self.error,
            evidence: self.evidence.as_ref(),
            accepted_at: self.accepted_at,
            dispatched_at: self.dispatched_at,
            finished_at: self.finished_at,
            reconciled_at: self.reconciled_at,
        }
    }

    /// Validate the exhaustive architecture §5.4 transition/result table.
    pub fn validate(&self) -> Result<(), ContractError> {
        self.semantics().validate()
    }

    /// Restart/reconciliation helper for work whose side effect cannot be
    /// proven. It preserves identity, evidence, and any already-proven dispatch
    /// fact while making the outcome uncertainty explicit; callers must not use
    /// it to redispatch.
    pub fn mark_unknown_after_restart(
        mut self,
        now: TimestampMs,
        evidence: Option<EvidenceReference>,
    ) -> Result<Self, ContractError> {
        self.state = OperationState::OutcomeUnknown;
        self.outcome = OperationOutcome::Unknown;
        self.effect_confirmation = EffectConfirmation::Unknown;
        self.delivery_disposition = DeliveryDisposition::Unknown;
        self.lease_invalidated = true;
        self.error = Some(ErrorCode::OutcomeUnknown);
        if evidence.is_some() {
            self.evidence = evidence;
        }
        self.finished_at = Some(now);
        self.reconciled_at = Some(now);
        self.validate()?;
        Ok(self)
    }

    /// Construct the non-terminal admitted state using the closed table.
    pub fn accepted(mut self) -> Result<Self, ContractError> {
        self.state = OperationState::Accepted;
        self.outcome = OperationOutcome::Pending;
        self.was_dispatched = WasDispatched::False;
        self.effect_confirmation = EffectConfirmation::NotRequested;
        self.delivery_disposition = DeliveryDisposition::NotDelivered;
        self.dispatched_at = None;
        self.finished_at = None;
        self.validate()?;
        Ok(self)
    }
}

/// Shared exhaustive result table for device-scoped and target-general results.
pub fn valid_result_table_row(
    state: OperationState,
    outcome: OperationOutcome,
    was_dispatched: WasDispatched,
) -> bool {
    match state {
        OperationState::Accepted | OperationState::Queued => {
            outcome == OperationOutcome::Pending && was_dispatched == WasDispatched::False
        }
        OperationState::Dispatched => {
            outcome == OperationOutcome::Pending && was_dispatched == WasDispatched::True
        }
        OperationState::CancelRequested => {
            outcome == OperationOutcome::Pending
                && matches!(was_dispatched, WasDispatched::False | WasDispatched::True)
        }
        OperationState::Completed => {
            outcome == OperationOutcome::Completed && was_dispatched == WasDispatched::True
        }
        OperationState::Failed => match outcome {
            OperationOutcome::FailedNoEffect => {
                matches!(was_dispatched, WasDispatched::False | WasDispatched::True)
            }
            OperationOutcome::PartialEffect => was_dispatched == WasDispatched::True,
            OperationOutcome::Unknown => was_dispatched != WasDispatched::False,
            OperationOutcome::Pending
            | OperationOutcome::Completed
            | OperationOutcome::NotDispatched => false,
        },
        OperationState::CancelledBeforeDispatch
        | OperationState::TimedOutBeforeDispatch
        | OperationState::Fenced => {
            outcome == OperationOutcome::NotDispatched && was_dispatched == WasDispatched::False
        }
        OperationState::CancelledByBackend => {
            was_dispatched == WasDispatched::True
                && matches!(
                    outcome,
                    OperationOutcome::FailedNoEffect
                        | OperationOutcome::PartialEffect
                        | OperationOutcome::Completed
                        | OperationOutcome::Unknown
                )
        }
        OperationState::OutcomeUnknown => {
            outcome == OperationOutcome::Unknown && was_dispatched != WasDispatched::False
        }
    }
}

/// Validate a result after deserialization at a trust boundary.
pub fn validate_operation_result(result: &OperationResult) -> Result<(), ContractError> {
    result.validate()
}
