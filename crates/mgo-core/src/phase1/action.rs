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
    LaunchApp {
        target: LaunchTarget,
    },
}

/// Restricted application identifier, never a shell fragment. Names are private
/// and must not be included in debug or audit output.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct AppPackage(String);

impl AppPackage {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
        let value = value.into();
        if value.len() > 255
            || !value.contains('.')
            || !value.split('.').all(|part| {
                let mut bytes = part.bytes();
                bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
                    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AppPackage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl<'de> Deserialize<'de> for AppPackage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// The launch target is expressed in the vocabulary of the selected control
/// direction. No caller supplies an executable path, intent, shell fragment, or
/// vendor-specific application identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
pub enum LaunchTarget {
    /// Direction B: a connected phone addressed by a daemon-issued device id.
    ConnectedPhone {
        device_id: DeviceId,
        package: AppPackage,
    },
    /// Direction C: this phone's own application surface.
    LocalPhone {
        app_id: AppId,
        surface_id: SurfaceId,
    },
    /// Direction A: a desktop application on this installation.
    LocalDesktop { app_id: AppId },
    /// Direction D: a desktop application on the paired computer. The remote
    /// lease is checked separately by the authority runtime.
    ConnectedComputer { app_id: AppId },
}

impl LaunchTarget {
    pub fn package(&self) -> Option<&AppPackage> {
        match self {
            Self::ConnectedPhone { package, .. } => Some(package),
            _ => None,
        }
    }
}

impl ActionPayload {
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::Swipe { .. } => "swipe",
            Self::InputText { .. } => "input_text",
            Self::PressKey { .. } => "press_key",
            Self::UiReference { .. } => "ui_reference",
            Self::LaunchApp { .. } => "launch_app",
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
            Self::Tap { .. }
            | Self::Swipe { .. }
            | Self::UiReference { .. }
            | Self::LaunchApp { .. } => Ok(()),
        }
    }

    /// A launch is bound to the exact authority target and direction. Direction D
    /// additionally requires the peer/pairing/principal tuple; the subordinate
    /// remote lease is validated by the authority runtime, not inferred here.
    pub fn launch_target_matches_scope(&self, scope: &AuthorityScope) -> bool {
        use crate::phase1::domain::{ControlDirection, TargetKind};

        let (expected_direction, expected_kind, expected_app_id, expected_surface_id) = match self {
            Self::Tap { .. }
            | Self::Swipe { .. }
            | Self::InputText { .. }
            | Self::PressKey { .. }
            | Self::UiReference { .. } => return true,
            Self::LaunchApp { target } => match target {
                LaunchTarget::ConnectedPhone { device_id, .. } => {
                    return scope.control_direction == ControlDirection::ConnectedPhone
                        && scope.target_kind == TargetKind::ConnectedPhone
                        && scope.device_id.as_ref() == Some(device_id)
                        && scope.app_id.is_none()
                        && scope.surface_id.is_none()
                        && scope.origin_peer_id.is_none()
                        && scope.pairing_id.is_none()
                        && scope.remote_principal_id.is_none()
                        && scope.remote_session_generation.is_none();
                }
                LaunchTarget::LocalPhone { app_id, surface_id } => (
                    ControlDirection::LocalPhone,
                    TargetKind::PhoneAppSurface,
                    app_id,
                    Some(surface_id),
                ),
                LaunchTarget::LocalDesktop { app_id } => (
                    ControlDirection::LocalDesktop,
                    TargetKind::DesktopApp,
                    app_id,
                    None,
                ),
                LaunchTarget::ConnectedComputer { app_id } => (
                    ControlDirection::ConnectedComputer,
                    TargetKind::DesktopApp,
                    app_id,
                    None,
                ),
            },
        };
        if scope.control_direction != expected_direction
            || scope.target_kind != expected_kind
            || scope.app_id.as_ref() != Some(expected_app_id)
            || scope.surface_id.as_ref() != expected_surface_id
            || scope.device_id.is_some()
        {
            return false;
        }
        match expected_direction {
            ControlDirection::ConnectedComputer => {
                scope.origin_peer_id.is_some()
                    && scope.pairing_id.is_some()
                    && scope.remote_principal_id.is_some()
            }
            _ => {
                scope.origin_peer_id.is_none()
                    && scope.pairing_id.is_none()
                    && scope.remote_principal_id.is_none()
            }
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
            || (matches!(self.action, ActionPayload::LaunchApp { .. })
                && !self
                    .action
                    .launch_target_matches_scope(&self.authority_scope))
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
        ActionPayload::LaunchApp { .. } => {
            parameters.insert("target".to_string(), RedactedValue::Redacted);
        }
    }
    ActionAuditSummary {
        kind: action.kind().to_string(),
        parameters,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phase1::human::{HumanActionKind, HumanActionScope};
    use crate::phase1::{PairingId, PeerId, RemotePrincipalId, SessionGeneration, TargetLineageId};

    fn scope(direction: crate::phase1::domain::ControlDirection) -> AuthorityScope {
        use crate::phase1::domain::{ControlDirection, TargetKind};

        let app = direction != ControlDirection::ConnectedPhone;
        let phone = direction == ControlDirection::ConnectedPhone;
        let local_phone = direction == ControlDirection::LocalPhone;
        let remote = direction == ControlDirection::ConnectedComputer;
        AuthorityScope {
            target_lineage_id: TargetLineageId::new("launch-lineage").unwrap(),
            target_id: TargetId::new("launch-target").unwrap(),
            target_kind: if phone {
                TargetKind::ConnectedPhone
            } else if local_phone {
                TargetKind::PhoneAppSurface
            } else {
                TargetKind::DesktopApp
            },
            deployment_mode: direction.deployment_mode(),
            control_direction: direction,
            device_id: phone.then(|| DeviceId::new("phone-1").unwrap()),
            app_id: app.then(|| AppId::new("app-1").unwrap()),
            surface_id: local_phone.then(|| SurfaceId::new("surface-1").unwrap()),
            origin_peer_id: remote.then(|| PeerId::new("peer-1").unwrap()),
            pairing_id: remote.then(|| PairingId::new("pairing-1").unwrap()),
            remote_principal_id: remote.then(|| RemotePrincipalId::new("principal-1").unwrap()),
            remote_session_generation: remote.then(|| SessionGeneration::new(1)),
        }
    }

    #[test]
    fn launch_app_accepts_only_bounded_package_names() {
        assert!(AppPackage::new("com.example.app").is_ok());
        for invalid in [
            "",
            "com",
            ".example.app",
            "com..app",
            "com.example-app",
            "com.example/app",
            "com.example.$app",
        ] {
            assert!(AppPackage::new(invalid).is_err(), "accepted {invalid:?}");
        }
    }

    #[test]
    fn launch_app_is_bound_to_direction_and_rejects_legacy_grants() {
        let action = ActionPayload::LaunchApp {
            target: LaunchTarget::ConnectedPhone {
                device_id: DeviceId::new("phone-1").unwrap(),
                package: AppPackage::new("com.example.secret").unwrap(),
            },
        };
        assert!(AppPackage::new(format!("a.{}", "b".repeat(254))).is_err());
        assert!(
            serde_json::from_str::<ActionPayload>(
                r#"{"action":"launch_app","params":{"package":"com.example.app","extra":"x"}}"#
            )
            .is_err()
        );
        let legacy =
            HumanActionScope::new(vec![HumanActionKind::Tap, HumanActionKind::PressKey]).unwrap();
        assert!(!legacy.permits(HumanActionKind::for_action(&action)));
        let launch = HumanActionScope::new(vec![HumanActionKind::LaunchApp]).unwrap();
        assert!(launch.permits(HumanActionKind::for_action(&action)));
        assert_eq!(action.kind(), "launch_app");
        assert!(format!("{:?}", action).contains("[redacted]"));
        let audit = redact_action(&action, &RedactionPolicy::default());
        assert_eq!(
            audit.parameters.get("target"),
            Some(&RedactedValue::Redacted)
        );
        assert!(action.launch_target_matches_scope(&scope(
            crate::phase1::domain::ControlDirection::ConnectedPhone
        )));
        assert!(!action.launch_target_matches_scope(&scope(
            crate::phase1::domain::ControlDirection::LocalDesktop
        )));
    }

    #[test]
    fn launch_app_expresses_all_four_control_directions() {
        use crate::phase1::domain::ControlDirection;

        let cases = [
            (
                LaunchTarget::ConnectedPhone {
                    device_id: DeviceId::new("phone-1").unwrap(),
                    package: AppPackage::new("com.example.app").unwrap(),
                },
                ControlDirection::ConnectedPhone,
            ),
            (
                LaunchTarget::LocalPhone {
                    app_id: AppId::new("app-1").unwrap(),
                    surface_id: SurfaceId::new("surface-1").unwrap(),
                },
                ControlDirection::LocalPhone,
            ),
            (
                LaunchTarget::LocalDesktop {
                    app_id: AppId::new("app-1").unwrap(),
                },
                ControlDirection::LocalDesktop,
            ),
            (
                LaunchTarget::ConnectedComputer {
                    app_id: AppId::new("app-1").unwrap(),
                },
                ControlDirection::ConnectedComputer,
            ),
        ];
        for (target, direction) in cases {
            let action = ActionPayload::LaunchApp { target };
            assert!(action.launch_target_matches_scope(&scope(direction)));
            for other in ControlDirection::ALL {
                if other != direction {
                    assert!(!action.launch_target_matches_scope(&scope(other)));
                }
            }
        }
    }
}
