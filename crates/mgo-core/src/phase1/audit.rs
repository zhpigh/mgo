use serde::{Deserialize, Serialize};

use crate::phase1::{
    action::{ActionAuditSummary, RedactedValue},
    capability::{CapabilityChange, Sha256},
    claim::{ClaimLostReason, ClaimState},
    domain::AuthorityScope,
    error::{ContractError, ErrorCode},
    human::{ActorClass, HumanGrantState},
    identity::{
        ActorId, AppId, AuditEventId, BackendInstanceId, BootId, ClaimEpoch, ClaimId,
        CorrelationId, CredentialId, DaemonInstanceId, DeviceId, EventSequence, FenceEpoch,
        GrantId, LeaseId, OperationId, PairingId, PeerId, RemotePrincipalId, RequestId, SessionId,
        StreamId, SubscriptionId, TargetId, TargetLineageId, TimestampMs, TransferId, TreeId,
    },
    observation::{FrameDropReason, TreeInvalidationReason},
    result::{OperationOutcome, OperationState, WasDispatched},
    session::{DeviceSessionState, LeaseState},
};

/// Non-sensitive actor attribution stored in audit. `actor_id` may be omitted
/// for system events, but `human_broker_verified` is never inferred.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditActor {
    pub actor_id: Option<ActorId>,
    pub actor_class: ActorClass,
}

/// Explicit human-confirmation attribution. This is distinct from the remote
/// principal, phone app, and paired computer identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanConfirmationAttribution {
    pub actor_id: ActorId,
    pub grant_id: GrantId,
    pub confirmed_at: TimestampMs,
}

/// Phone-runtime attestation for the phone app identity used in peer audit. It is
/// deliberately separate from `AuthorityScope.app_id`: direction D's authority
/// identifies the paired computer's desktop app, not this phone-side app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneAppRuntimeEvidence {
    pub phone_app_id: AppId,
    pub device_id: DeviceId,
    pub phone_session_id: SessionId,
    pub phone_session_generation: crate::phase1::identity::SessionGeneration,
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: DaemonInstanceId,
    pub pairing_id: PairingId,
    pub paired_computer_peer_id: PeerId,
    pub observed_at: TimestampMs,
}

impl PhoneAppRuntimeEvidence {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.phone_session_generation.get() == 0 {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionTransitionReason {
    ClaimGranted,
    ClaimLost,
    BackendOpened,
    BackendRestart,
    PermissionChanged,
    TransportChanged,
    HumanTakeover,
    EmergencyFence,
    RecoveryCompleted,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAuditTransition {
    pub from: DeviceSessionState,
    pub to: DeviceSessionState,
    pub reason: SessionTransitionReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimAuditTransition {
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub from: ClaimState,
    pub to: ClaimState,
    pub reason: Option<ClaimLostReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanCredentialAuditOutcome {
    Accepted,
    Invalid,
    Expired,
    Replayed,
    WrongScope,
    Revoked,
    BrokerUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HumanGrantAuditOutcome {
    Issued,
    Released,
    Expired,
    Revoked,
    Fenced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LeaseAuditOutcome {
    Granted,
    Renewed,
    Released,
    Expired,
    Fenced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FenceTrigger {
    ClaimLost,
    LeaseExpired,
    HumanTakeover,
    EmergencyFence,
    PhysicalIntervention,
    SessionRecovery,
    BackendFailure,
    TransportChanged,
    PermissionLost,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceAuditTransition {
    pub previous_fence_epoch: FenceEpoch,
    pub fence_epoch: FenceEpoch,
    pub trigger: FenceTrigger,
    pub queued_ai_removed: u64,
    pub cancellation_requested: bool,
    pub journaled: bool,
}

pub fn validate_fence_transition(transition: &FenceAuditTransition) -> Result<(), ContractError> {
    if transition.previous_fence_epoch >= transition.fence_epoch {
        Err(ContractError::StaleFence)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationResultSummary {
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
}

impl From<&crate::phase1::result::OperationResult> for OperationResultSummary {
    fn from(result: &crate::phase1::result::OperationResult) -> Self {
        Self {
            state: result.state,
            outcome: result.outcome,
            was_dispatched: result.was_dispatched,
            lease_invalidated: result.lease_invalidated,
            error: result.error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameSubscriptionAudit {
    pub stream_id: StreamId,
    pub subscription_id: SubscriptionId,
    pub policy: crate::phase1::observation::BackpressurePolicy,
    pub drop_reason: Option<FrameDropReason>,
    pub dropped_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTreeAccessAudit {
    pub tree_id: TreeId,
    pub operation: UiTreeAuditOperation,
    pub node_count: u32,
    pub cache_hit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum UiTreeAuditOperation {
    Snapshot,
    CacheRead,
    ReferenceUse,
    Invalidation,
    ExportDenied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AuditSinkState {
    Available,
    Backpressured,
    Unavailable,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FenceJournalState {
    Available,
    NearCapacity,
    Full,
    Unavailable,
    Corrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditHealth {
    pub main_sink: AuditSinkState,
    pub fence_journal: FenceJournalState,
    pub normal_mutation_admission: bool,
    pub emergency_fence_available: bool,
}

impl AuditHealth {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.fence_journal == FenceJournalState::Full && self.normal_mutation_admission {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

/// Closed audit event taxonomy with typed, already-redacted payloads. Raw input
/// text, keys, clipboard, frame bytes, UI-node text, serials, account IDs and
/// secret broker proof cannot be represented here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuditEvent {
    Discovery {
        event: crate::phase1::identity::DiscoveryEvent,
    },
    SessionChanged {
        transition: SessionAuditTransition,
    },
    ClaimChanged {
        transition: ClaimAuditTransition,
    },
    HumanCredential {
        credential_id: CredentialId,
        outcome: HumanCredentialAuditOutcome,
    },
    HumanGrant {
        grant_id: GrantId,
        credential_id: CredentialId,
        state: HumanGrantState,
        outcome: HumanGrantAuditOutcome,
    },
    LeaseChanged {
        lease_id: LeaseId,
        state: LeaseState,
        outcome: LeaseAuditOutcome,
    },
    FenceChanged {
        transition: FenceAuditTransition,
    },
    ActionAdmitted {
        operation_id: OperationId,
        action: ActionAuditSummary,
    },
    ActionDispatched {
        operation_id: OperationId,
    },
    ActionResult {
        operation_id: OperationId,
        result: OperationResultSummary,
    },
    CapabilityChanged {
        change: CapabilityChange,
    },
    BackendRestart {
        backend_instance_id: BackendInstanceId,
    },
    RecoveryDecision {
        decision: RecoveryDecision,
    },
    FrameSubscription {
        event: FrameSubscriptionAudit,
    },
    UiTreeAccess {
        event: UiTreeAccessAudit,
    },
    TreeInvalidated {
        tree_id: TreeId,
        reason: TreeInvalidationReason,
    },
    RemoteLeaseIssued {
        lease_id: LeaseId,
        target_session_id: SessionId,
        expires_at: TimestampMs,
    },
    RemoteLeaseRenewed {
        lease_id: LeaseId,
        target_session_id: SessionId,
        expires_at: TimestampMs,
    },
    RemoteLeaseFenced {
        lease_id: LeaseId,
        fence_epoch: FenceEpoch,
    },
    RemoteLeaseRevoked {
        lease_id: LeaseId,
    },
    TransferManifestStaged {
        transfer_id: TransferId,
        manifest_hash: Sha256,
        record_count: u64,
    },
    ActivationAuthorized {
        transfer_id: TransferId,
        authorization_hash: Sha256,
    },
    ActivationCommitted {
        transfer_id: TransferId,
        receipt_hash: Sha256,
    },
    ActivationOutcomeUnknown {
        transfer_id: TransferId,
    },
    TransferAborted {
        transfer_id: TransferId,
    },
    DestinationReady {
        transfer_id: TransferId,
    },
    AuditHealthChanged {
        health: AuditHealth,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecoveryDecision {
    FencedPendingReconciliation,
    RediscoveryRequired,
    ClaimRevalidationRequired,
    BackendReopenRequired,
    Ready,
    ControlDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditRecord {
    pub schema_version: crate::phase1::version::SchemaVersion,
    pub event_id: AuditEventId,
    pub sequence: EventSequence,
    pub occurred_at: TimestampMs,
    pub actor: AuditActor,
    pub device_id: Option<DeviceId>,
    pub session_id: Option<SessionId>,
    pub claim_id: Option<ClaimId>,
    pub claim_epoch: Option<ClaimEpoch>,
    pub fence_epoch: Option<FenceEpoch>,
    pub operation_id: Option<OperationId>,
    pub target_id: Option<TargetId>,
    pub target_lineage_id: Option<TargetLineageId>,
    pub authority_scope: Option<AuthorityScope>,
    pub pairing_id: Option<PairingId>,
    pub origin_peer_id: Option<PeerId>,
    pub remote_principal_id: Option<RemotePrincipalId>,
    pub phone_app_id: Option<AppId>,
    pub paired_computer_peer_id: Option<PeerId>,
    /// Required when a phone app is attributed; validated from phone-runtime evidence.
    pub phone_app_runtime_evidence: Option<PhoneAppRuntimeEvidence>,
    pub human_confirmation: Option<HumanConfirmationAttribution>,
    pub request_id: Option<RequestId>,
    pub correlation_id: Option<CorrelationId>,
    pub event: AuditEvent,
}

impl AuditRecord {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.schema_version != crate::phase1::version::SchemaVersion::AUDIT_V1 {
            return Err(ContractError::InvalidRequest);
        }
        if self.actor.actor_class == ActorClass::HumanBrokerVerified
            && self.actor.actor_id.is_none()
        {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(scope) = &self.authority_scope {
            scope.validate()?;
            if self
                .target_id
                .as_ref()
                .is_some_and(|target| target != &scope.target_id)
                || self
                    .target_lineage_id
                    .as_ref()
                    .is_some_and(|lineage| lineage != &scope.target_lineage_id)
                || self
                    .pairing_id
                    .as_ref()
                    .is_some_and(|pairing| scope.pairing_id.as_ref() != Some(pairing))
                || self
                    .origin_peer_id
                    .as_ref()
                    .is_some_and(|peer| scope.origin_peer_id.as_ref() != Some(peer))
                || self
                    .remote_principal_id
                    .as_ref()
                    .is_some_and(|principal| scope.remote_principal_id.as_ref() != Some(principal))
                || self.device_id != scope.device_id
            {
                return Err(ContractError::InvalidScope);
            }
        }
        match (&self.phone_app_id, &self.phone_app_runtime_evidence) {
            (None, None) => {}
            (Some(phone_app_id), Some(evidence)) => {
                evidence.validate()?;
                if evidence.phone_app_id != *phone_app_id
                    || evidence.observed_at > self.occurred_at
                    || self
                        .paired_computer_peer_id
                        .as_ref()
                        .is_none_or(|peer| *peer != evidence.paired_computer_peer_id)
                    || self
                        .pairing_id
                        .as_ref()
                        .is_none_or(|pairing| *pairing != evidence.pairing_id)
                {
                    return Err(ContractError::InvalidScope);
                }
            }
            _ => return Err(ContractError::InvalidScope),
        }
        if let Some(confirmation) = &self.human_confirmation
            && confirmation.confirmed_at > self.occurred_at
        {
            return Err(ContractError::InvalidRequest);
        }
        match &self.event {
            AuditEvent::HumanCredential { outcome, .. } => {
                let verified = self.actor.actor_class == ActorClass::HumanBrokerVerified;
                if verified != (*outcome == HumanCredentialAuditOutcome::Accepted) {
                    return Err(ContractError::InvalidRequest);
                }
            }
            AuditEvent::HumanGrant { outcome, .. } => {
                if *outcome == HumanGrantAuditOutcome::Issued
                    && self.actor.actor_class != ActorClass::HumanBrokerVerified
                {
                    return Err(ContractError::InvalidRequest);
                }
            }
            AuditEvent::FenceChanged { transition } => validate_fence_transition(transition)?,
            _ => {}
        }
        let event_operation_id = match &self.event {
            AuditEvent::ActionAdmitted { operation_id, .. }
            | AuditEvent::ActionDispatched { operation_id }
            | AuditEvent::ActionResult { operation_id, .. } => Some(operation_id),
            _ => None,
        };
        if let Some(operation_id) = event_operation_id
            && self.operation_id.as_ref() != Some(operation_id)
        {
            return Err(ContractError::InvalidRequest);
        }
        if let AuditEvent::ActionAdmitted { action, .. } = &self.event {
            validate_action_audit_summary(action)?;
        }
        Ok(())
    }
}

/// Minimized parameters are the only action data allowed in audit. The exact
/// key set is closed so an arbitrary numeric or string-like field cannot be
/// smuggled through an otherwise valid redaction marker.
pub fn validate_action_audit_summary(summary: &ActionAuditSummary) -> Result<(), ContractError> {
    let valid = match summary.kind.as_str() {
        "tap" => {
            summary.parameters.len() == 2
                && matches!(
                    summary.parameters.get("x"),
                    Some(RedactedValue::Number(_) | RedactedValue::Omitted)
                )
                && matches!(
                    summary.parameters.get("y"),
                    Some(RedactedValue::Number(_) | RedactedValue::Omitted)
                )
        }
        "swipe" => {
            summary.parameters.len() == 4
                && ["x1", "y1", "x2", "y2"].iter().all(|key| {
                    matches!(
                        summary.parameters.get(*key),
                        Some(RedactedValue::Number(_) | RedactedValue::Omitted)
                    )
                })
        }
        "launch_app" => {
            summary.parameters.len() == 1
                && matches!(
                    summary.parameters.get("target"),
                    Some(RedactedValue::Redacted)
                )
        }
        "input_text" => {
            summary.parameters.len() == 1
                && matches!(
                    summary.parameters.get("text"),
                    Some(RedactedValue::Redacted)
                )
        }
        "press_key" => {
            summary.parameters.len() == 1
                && matches!(summary.parameters.get("key"), Some(RedactedValue::Redacted))
        }
        "ui_reference" => {
            summary.parameters.len() == 1
                && matches!(
                    summary.parameters.get("reference"),
                    Some(RedactedValue::Omitted)
                )
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AuditAdmission {
    Allowed,
    Denied,
    FenceJournalOnly,
}

/// Normative fail-closed policy for main audit sink and reserved fence journal.
/// Normal mutation requires the main sink; emergency fencing/takeover may use
/// the reserved journal, but is denied/degraded if that journal is unavailable.
pub fn audit_admission(
    mutating: bool,
    emergency_fence_or_takeover: bool,
    health: AuditHealth,
) -> AuditAdmission {
    let journal_available = matches!(
        health.fence_journal,
        FenceJournalState::Available | FenceJournalState::NearCapacity
    );
    if emergency_fence_or_takeover {
        if !journal_available || !health.emergency_fence_available {
            AuditAdmission::Denied
        } else if matches!(health.main_sink, AuditSinkState::Available) {
            AuditAdmission::Allowed
        } else {
            AuditAdmission::FenceJournalOnly
        }
    } else if mutating
        && (!health.normal_mutation_admission
            || !matches!(health.main_sink, AuditSinkState::Available))
    {
        AuditAdmission::Denied
    } else {
        AuditAdmission::Allowed
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceJournalRecord {
    pub journal_sequence: EventSequence,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub transition: FenceAuditTransition,
    pub reserved_bytes: u32,
    pub fsynced_before_ack: bool,
    pub recorded_at: TimestampMs,
    pub reconciled: bool,
}

impl FenceJournalRecord {
    pub fn validate(&self) -> Result<(), ContractError> {
        if !self.fsynced_before_ack || self.reserved_bytes == 0 || !self.transition.journaled {
            return Err(ContractError::InvalidRequest);
        }
        validate_fence_transition(&self.transition)
    }
}
