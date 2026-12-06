use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::phase1::{
    capability::{CancellationSemantics, EvidenceReference},
    domain::AuthorityScope,
    error::{ContractError, ErrorCode, ProtocolError},
    identity::{
        AppId, BootId, CancellationTokenId, CapabilityId, ClaimEpoch, ClaimId, CorrelationId,
        DeviceId, FenceEpoch, IdempotencyKey, MonotonicMillis, OperationId, RequestId, SessionId,
        SurfaceId, TargetId, TimestampMs,
    },
    observation::UiNodeReference,
    session::{DeviceSession, DeviceSessionState},
};

/// Sensitive action text is serialized only on the authenticated control wire.
/// Debug output is always redacted; audit uses [`redact_action`] instead.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SensitiveText(String);

impl SensitiveText {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose_to_authenticated_adapter(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SensitiveText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

/// Deadline on the daemon boot's monotonic clock. A foreign `clock_id` is
/// rejected rather than compared against a unrelated process clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deadline {
    pub clock_id: BootId,
    pub millis: MonotonicMillis,
}

/// Closed Phase 1 action payload. Coordinates are always device-domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "action",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ActionPayload {
    Tap {
        x: u32,
        y: u32,
    },
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
    },
    InputText {
        text: SensitiveText,
    },
    PressKey {
        key: SensitiveText,
    },
    UiReference {
        reference: UiNodeReference,
        expected_revision: crate::phase1::identity::UiRevision,
    },
}

impl ActionPayload {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::Swipe { .. } => "swipe",
            Self::InputText { .. } => "input_text",
            Self::PressKey { .. } => "press_key",
            Self::UiReference { .. } => "ui_reference",
        }
    }

    pub fn validate_bounds(&self) -> Result<(), ContractError> {
        match self {
            Self::InputText { text } => crate::phase1::bounds::text(
                text.expose_to_authenticated_adapter(),
                crate::phase1::bounds::MAX_TEXT_BYTES,
            ),
            Self::PressKey { key } => crate::phase1::bounds::text(
                key.expose_to_authenticated_adapter(),
                crate::phase1::bounds::MAX_TEXT_BYTES,
            ),
            Self::Tap { .. } | Self::Swipe { .. } | Self::UiReference { .. } => Ok(()),
        }
    }
}

/// Closed, typed predicate evaluated only through a fresh scoped observation.
/// Raw strings and arbitrary expressions are intentionally not accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "predicate", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationPredicate {
    TargetAvailable,
    AppForeground { app_id: AppId },
    SurfaceFocused { surface_id: SurfaceId },
    UiReferencePresent { reference: UiNodeReference },
    UiReferenceEnabled { reference: UiNodeReference },
    PermissionGranted { capability_id: CapabilityId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPrecondition {
    pub predicate: ObservationPredicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitPredicate {
    pub predicate: ObservationPredicate,
    /// Bounded observation loop; this is never permission to use a fixed sleep
    /// as evidence that a postcondition holds.
    pub timeout_ms: u64,
    pub poll_interval_ms: u64,
    pub on_timeout: WaitTimeoutBehavior,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum WaitTimeoutBehavior {
    Fail,
    CancelQueued,
    PreserveUnknownIfDispatched,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPostcondition {
    pub predicate: ObservationPredicate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HeldInputKind {
    Key,
    Button,
    PointerButton,
    Gesture,
    TemporaryModal,
    TemporarySession,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldInputPlan {
    pub kind: HeldInputKind,
    pub cleanup_timeout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InputCleanupOutcome {
    Confirmed,
    NotConfirmed,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputCleanupResult {
    pub kind: HeldInputKind,
    pub outcome: InputCleanupOutcome,
    pub evidence: Option<EvidenceReference>,
}

impl InputCleanupResult {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.outcome == InputCleanupOutcome::Confirmed && self.evidence.is_none() {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(evidence) = &self.evidence {
            evidence.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionEnvelope {
    pub operation_id: OperationId,
    pub device_id: DeviceId,
    pub authority_scope: AuthorityScope,
    pub target_id: TargetId,
    pub surface_id: Option<SurfaceId>,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub actor: crate::phase1::human::ActorIdentity,
    pub action: ActionPayload,
    pub preconditions: Vec<ActionPrecondition>,
    pub wait_predicate: Option<WaitPredicate>,
    pub postconditions: Vec<ActionPostcondition>,
    pub held_inputs: Vec<HeldInputPlan>,
    pub deadline: Deadline,
    /// Relative timeout used in the canonical idempotency fingerprint. The
    /// daemon derives/clamps the absolute monotonic deadline at admission.
    pub timeout_ms: u64,
    pub idempotency_key: Option<IdempotencyKey>,
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
    pub cancellation_token: Option<CancellationTokenId>,
}

impl ActionEnvelope {
    /// Validate target scope and typed execution constraints without native or
    /// live-state access. Predicates still require fresh scoped observations.
    pub fn validate_typed_constraints(&self) -> Result<(), ActionValidationError> {
        self.action
            .validate_bounds()
            .map_err(|_| ActionValidationError::InvalidScope)?;
        self.authority_scope
            .validate()
            .map_err(|_| ActionValidationError::InvalidScope)?;
        if self.target_id != self.authority_scope.target_id
            || self.surface_id != self.authority_scope.surface_id
        {
            return Err(ActionValidationError::InvalidScope);
        }
        if self.timeout_ms == 0 {
            return Err(ActionValidationError::InvalidDeadline);
        }
        crate::phase1::bounds::collection(self.preconditions.len(), 64)
            .map_err(|_| ActionValidationError::InvalidScope)?;
        crate::phase1::bounds::collection(self.postconditions.len(), 64)
            .map_err(|_| ActionValidationError::InvalidScope)?;
        crate::phase1::bounds::collection(self.held_inputs.len(), 64)
            .map_err(|_| ActionValidationError::InvalidScope)?;
        if let Some(wait) = &self.wait_predicate
            && (wait.timeout_ms == 0
                || wait.poll_interval_ms == 0
                || wait.timeout_ms > self.timeout_ms)
        {
            return Err(ActionValidationError::InvalidDeadline);
        }
        if self.held_inputs.iter().any(|input| {
            input.cleanup_timeout_ms == 0 || input.cleanup_timeout_ms > self.timeout_ms
        }) {
            return Err(ActionValidationError::InvalidDeadline);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionValidationError {
    InvalidScope,
    StaleClaim,
    StaleSession,
    StaleFence,
    InvalidDeadline,
}

impl From<ActionValidationError> for ErrorCode {
    fn from(error: ActionValidationError) -> Self {
        match error {
            ActionValidationError::InvalidScope => Self::InvalidRequest,
            ActionValidationError::StaleClaim => Self::StaleClaim,
            ActionValidationError::StaleSession => Self::StaleSession,
            ActionValidationError::StaleFence => Self::StaleFence,
            ActionValidationError::InvalidDeadline => Self::DeadlineExceeded,
        }
    }
}

impl From<ActionValidationError> for ProtocolError {
    fn from(error: ActionValidationError) -> Self {
        Self::new(error.into())
    }
}

/// Validate the common action envelope against live session state. Human
/// actions must additionally pass [`crate::phase1::human::validate_human_action`]
/// with their exact grant; this function alone never grants human authority.
pub fn validate_action_envelope(
    envelope: &ActionEnvelope,
    session: &DeviceSession,
    now: MonotonicMillis,
) -> Result<(), ActionValidationError> {
    envelope.validate_typed_constraints()?;
    if envelope.device_id != session.device_id
        || envelope.claim_id != session.claim_id
        || envelope.claim_epoch != session.claim_epoch
    {
        return Err(ActionValidationError::StaleClaim);
    }
    if envelope.session_id != session.session_id
        || session.capabilities.device_id != session.device_id
        || session.capabilities.session_id != session.session_id
        || !matches!(
            session.state,
            DeviceSessionState::Ready | DeviceSessionState::Degraded
        )
    {
        return Err(ActionValidationError::StaleSession);
    }
    if envelope.fence_epoch != session.fence_epoch {
        return Err(ActionValidationError::StaleFence);
    }
    if envelope.timeout_ms == 0
        || envelope.deadline.clock_id != session.daemon_boot_id
        || envelope.deadline.millis <= now
    {
        return Err(ActionValidationError::InvalidDeadline);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DispatchAcceptance {
    Accepted,
    NotAccepted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchReceipt {
    pub acceptance: DispatchAcceptance,
    pub observed_at: TimestampMs,
    /// Backend-reported acceptance time, when the backend supplied one.
    pub accepted_at: Option<TimestampMs>,
    pub evidence: Option<EvidenceReference>,
}

impl DispatchReceipt {
    /// Cross-check dispatch facts independently of mutation order. An accepted
    /// receipt requires exactly matching dispatch evidence/timestamps.
    pub fn validate_against_result(
        &self,
        result: &crate::phase1::result::OperationResult,
    ) -> Result<(), ContractError> {
        match self.acceptance {
            DispatchAcceptance::Accepted => {
                if result.was_dispatched != crate::phase1::result::WasDispatched::True
                    || result.dispatched_at != Some(self.observed_at)
                {
                    return Err(ContractError::InvalidResultTransition);
                }
            }
            DispatchAcceptance::NotAccepted => {
                if result.was_dispatched == crate::phase1::result::WasDispatched::True {
                    return Err(ContractError::InvalidResultTransition);
                }
            }
            DispatchAcceptance::Unknown => {
                if result.was_dispatched == crate::phase1::result::WasDispatched::False
                    && result.dispatched_at.is_some()
                {
                    return Err(ContractError::InvalidResultTransition);
                }
            }
        }
        if self
            .accepted_at
            .is_some_and(|accepted| accepted > self.observed_at)
        {
            return Err(ContractError::InvalidResultTransition);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancellationToken {
    pub token_id: CancellationTokenId,
    pub operation_id: OperationId,
    pub created_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    pub operation_id: OperationId,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub requested_at: TimestampMs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CancelOutcome {
    NotRequested,
    Pending,
    NotDispatched,
    BackendConfirmedNoEffect,
    BackendConfirmedPartialEffect,
    BackendConfirmedCompleted,
    Unknown,
    Unsupported,
}

/// Cancellation is a request/outcome, never a claim that a completed side effect
/// was rolled back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelResult {
    pub operation_id: OperationId,
    pub capability: CancellationSemantics,
    pub outcome: CancelOutcome,
    pub evidence: Option<EvidenceReference>,
    /// Cleanup is separate from cancellation and is never reported as rollback.
    pub input_cleanup: Vec<InputCleanupResult>,
}

impl CancelResult {
    /// Reject impossible capability/outcome pairs. In particular, a
    /// pre-dispatch-only or unsupported backend cannot later claim a proven
    /// backend cancellation effect.
    pub fn validate(&self) -> Result<(), ContractError> {
        for cleanup in &self.input_cleanup {
            cleanup.validate()?;
        }
        if matches!(
            self.outcome,
            CancelOutcome::BackendConfirmedNoEffect
                | CancelOutcome::BackendConfirmedPartialEffect
                | CancelOutcome::BackendConfirmedCompleted
        ) && self.evidence.is_none()
        {
            return Err(ContractError::InvalidRequest);
        }
        let valid = matches!(
            (self.capability, self.outcome),
            (
                CancellationSemantics::Unsupported,
                CancelOutcome::NotRequested | CancelOutcome::Unsupported,
            ) | (
                CancellationSemantics::PreDispatchOnly,
                CancelOutcome::NotRequested
                    | CancelOutcome::Pending
                    | CancelOutcome::NotDispatched
                    | CancelOutcome::Unknown,
            ) | (
                CancellationSemantics::Cooperative | CancellationSemantics::NativeConfirmed,
                CancelOutcome::NotRequested
                    | CancelOutcome::Pending
                    | CancelOutcome::NotDispatched
                    | CancelOutcome::BackendConfirmedNoEffect
                    | CancelOutcome::BackendConfirmedPartialEffect
                    | CancelOutcome::BackendConfirmedCompleted
                    | CancelOutcome::Unknown,
            )
        );
        if valid {
            Ok(())
        } else {
            Err(ContractError::InvalidRequest)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CoordinateRedaction {
    Include,
    Omit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionPolicy {
    pub include_coordinates: CoordinateRedaction,
}

impl Default for RedactionPolicy {
    fn default() -> Self {
        Self {
            include_coordinates: CoordinateRedaction::Omit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedactedValue {
    Number(u32),
    Redacted,
    Omitted,
}

impl Serialize for RedactedValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Number(value) => serializer.serialize_u32(*value),
            Self::Redacted => serializer.serialize_str("redacted"),
            Self::Omitted => serializer.serialize_str("omitted"),
        }
    }
}

impl<'de> Deserialize<'de> for RedactedValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Representation {
            Number(u32),
            Marker(String),
        }

        match Representation::deserialize(deserializer)? {
            Representation::Number(value) => Ok(Self::Number(value)),
            Representation::Marker(value) if value == "redacted" => Ok(Self::Redacted),
            Representation::Marker(value) if value == "omitted" => Ok(Self::Omitted),
            Representation::Marker(_) => Err(serde::de::Error::custom("invalid redaction marker")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionAuditSummary {
    pub kind: String,
    pub parameters: BTreeMap<String, RedactedValue>,
}

/// Privacy boundary for action audit. Text, keys, UI-node content, and semantic
/// references never cross this boundary. Coordinates are omitted by default.
pub fn redact_action(action: &ActionPayload, policy: &RedactionPolicy) -> ActionAuditSummary {
    let mut parameters = BTreeMap::new();
    match action {
        ActionPayload::Tap { x, y } => {
            if policy.include_coordinates == CoordinateRedaction::Include {
                parameters.insert("x".to_string(), RedactedValue::Number(*x));
                parameters.insert("y".to_string(), RedactedValue::Number(*y));
            } else {
                parameters.insert("x".to_string(), RedactedValue::Omitted);
                parameters.insert("y".to_string(), RedactedValue::Omitted);
            }
        }
        ActionPayload::Swipe { x1, y1, x2, y2 } => {
            for (name, value) in [("x1", x1), ("y1", y1), ("x2", x2), ("y2", y2)] {
                parameters.insert(
                    name.to_string(),
                    if policy.include_coordinates == CoordinateRedaction::Include {
                        RedactedValue::Number(*value)
                    } else {
                        RedactedValue::Omitted
                    },
                );
            }
        }
        ActionPayload::InputText { .. } => {
            parameters.insert("text".to_string(), RedactedValue::Redacted);
        }
        ActionPayload::PressKey { .. } => {
            parameters.insert("key".to_string(), RedactedValue::Redacted);
        }
        ActionPayload::UiReference { .. } => {
            parameters.insert("reference".to_string(), RedactedValue::Omitted);
        }
    }
    ActionAuditSummary {
        kind: action.kind().to_string(),
        parameters,
    }
}
