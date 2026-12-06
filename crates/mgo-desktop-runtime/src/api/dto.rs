//! Closed desktop API DTOs.
//!
//! The DTOs are deliberately narrower than the internal model:
//!
//! * the authority scope is the desktop-only `(lineage, target, app)` triple;
//!   there is no `device_id`, no `target_kind`, and no direction selector;
//! * the actor is always `ai_or_untrusted_same_user`; a caller cannot assert a
//!   human class or OS identity;
//! * the daemon stamps `wall_at`, `monotonic_at` and the request context; a
//!   caller-supplied clock is rejected by `deny_unknown_fields`;
//! * the envelope's canonical and payload hashes are derived by the daemon, not
//!   supplied by the caller.

use std::collections::BTreeSet;

use mgo_core::phase1::{
    action::{ActionPayload, SensitiveText},
    audit::FenceTrigger,
    capability::{EvidenceKind, EvidenceReference, Sha256},
    domain::AuthorityScope,
    human::{ActorClass, ActorIdentity, HarnessMetadata},
    identity::{
        ActorId, AppId, BackendInstanceId, BootId, DaemonInstanceId, EvidenceId, LeaseId,
        SessionId, TargetId, TargetLineageId, TimestampMs, TransportGeneration,
    },
    target::TargetAction,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::DesktopApiError;
use crate::desktop_runtime::model::{DesktopBackendBinding, DesktopLeaseOperation};

/// One closed request. `op` is the route namespace; it is disjoint from the
/// phone API's `op` values.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopApiRequest {
    Capabilities {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: EmptyRequestWire,
    },
    Status {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: EmptyRequestWire,
    },
    AuditSummary {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: AuditSummaryRequestWire,
    },
    Connect {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: ConnectRequestWire,
    },
    Activate {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: ActivateRequestWire,
    },
    Lease {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: LeaseRequestWire,
    },
    Submit {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: SubmitRequestWire,
    },
    Heartbeat {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: HeartbeatRequestWire,
    },
    Fence {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: FenceRequestWire,
    },
    /// Always refused. The route exists so a caller receives
    /// `human_identity_not_available`, not an unknown-op error.
    HumanTakeover {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: HumanTakeoverRequestWire,
    },
    Release {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: ReleaseRequestWire,
    },
    Recover {
        api_version: String,
        request_id: String,
        correlation_id: String,
        request: EmptyRequestWire,
    },
}

impl DesktopApiRequest {
    pub fn op(&self) -> &'static str {
        match self {
            Self::Capabilities { .. } => "capabilities",
            Self::Status { .. } => "status",
            Self::AuditSummary { .. } => "audit_summary",
            Self::Connect { .. } => "connect",
            Self::Activate { .. } => "activate",
            Self::Lease { .. } => "lease",
            Self::Submit { .. } => "submit",
            Self::Heartbeat { .. } => "heartbeat",
            Self::Fence { .. } => "fence",
            Self::HumanTakeover { .. } => "human_takeover",
            Self::Release { .. } => "release",
            Self::Recover { .. } => "recover",
        }
    }

    pub fn api_version(&self) -> &str {
        match self {
            Self::Capabilities { api_version, .. }
            | Self::Status { api_version, .. }
            | Self::AuditSummary { api_version, .. }
            | Self::Connect { api_version, .. }
            | Self::Activate { api_version, .. }
            | Self::Lease { api_version, .. }
            | Self::Submit { api_version, .. }
            | Self::Heartbeat { api_version, .. }
            | Self::Fence { api_version, .. }
            | Self::HumanTakeover { api_version, .. }
            | Self::Release { api_version, .. }
            | Self::Recover { api_version, .. } => api_version,
        }
    }

    pub fn request_id(&self) -> &str {
        match self {
            Self::Capabilities { request_id, .. }
            | Self::Status { request_id, .. }
            | Self::AuditSummary { request_id, .. }
            | Self::Connect { request_id, .. }
            | Self::Activate { request_id, .. }
            | Self::Lease { request_id, .. }
            | Self::Submit { request_id, .. }
            | Self::Heartbeat { request_id, .. }
            | Self::Fence { request_id, .. }
            | Self::HumanTakeover { request_id, .. }
            | Self::Release { request_id, .. }
            | Self::Recover { request_id, .. } => request_id,
        }
    }

    pub fn correlation_id(&self) -> &str {
        match self {
            Self::Capabilities { correlation_id, .. }
            | Self::Status { correlation_id, .. }
            | Self::AuditSummary { correlation_id, .. }
            | Self::Connect { correlation_id, .. }
            | Self::Activate { correlation_id, .. }
            | Self::Lease { correlation_id, .. }
            | Self::Submit { correlation_id, .. }
            | Self::Heartbeat { correlation_id, .. }
            | Self::Fence { correlation_id, .. }
            | Self::HumanTakeover { correlation_id, .. }
            | Self::Release { correlation_id, .. }
            | Self::Recover { correlation_id, .. } => correlation_id,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyRequestWire {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryRequestWire {
    pub actor_id: String,
    #[serde(default)]
    pub operation_id: Option<String>,
    pub limit: u64,
}

/// Desktop-only authority scope. It cannot carry a `device_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAuthorityScopeWire {
    pub target_lineage_id: String,
    pub target_id: String,
    pub app_id: String,
}

impl DesktopAuthorityScopeWire {
    pub fn into_domain(self) -> Result<AuthorityScope, DesktopApiError> {
        let scope = AuthorityScope::local_desktop(
            TargetLineageId::new(self.target_lineage_id)?,
            TargetId::new(self.target_id)?,
            AppId::new(self.app_id)?,
        );
        scope.validate()?;
        Ok(scope)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopBindingWire {
    pub authority_scope: DesktopAuthorityScopeWire,
    pub session_id: String,
    pub daemon_boot_id: String,
    pub daemon_instance_id: String,
    pub backend_instance_id: String,
    pub transport_generation: u64,
}

impl DesktopBindingWire {
    pub fn into_domain(self) -> Result<DesktopBackendBinding, DesktopApiError> {
        let binding = DesktopBackendBinding {
            authority_scope: self.authority_scope.into_domain()?,
            session_id: SessionId::new(self.session_id)?,
            daemon_boot_id: BootId::new(self.daemon_boot_id)?,
            daemon_instance_id: DaemonInstanceId::new(self.daemon_instance_id)?,
            backend_instance_id: BackendInstanceId::new(self.backend_instance_id)?,
            transport_generation: TransportGeneration::new(self.transport_generation),
            destination_epoch: 0,
        };
        binding.validate()?;
        Ok(binding)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopEvidenceKindWire {
    OfficialSource,
    MockContract,
    NamedDevice,
    RecurringRegression,
    HostIntegration,
    Release,
}

impl From<DesktopEvidenceKindWire> for EvidenceKind {
    fn from(value: DesktopEvidenceKindWire) -> Self {
        match value {
            DesktopEvidenceKindWire::OfficialSource => Self::OfficialSource,
            DesktopEvidenceKindWire::MockContract => Self::MockContract,
            DesktopEvidenceKindWire::NamedDevice => Self::NamedDevice,
            DesktopEvidenceKindWire::RecurringRegression => Self::RecurringRegression,
            DesktopEvidenceKindWire::HostIntegration => Self::HostIntegration,
            DesktopEvidenceKindWire::Release => Self::Release,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopEvidenceReferenceWire {
    pub evidence_id: String,
    pub kind: DesktopEvidenceKindWire,
    pub source: String,
    pub source_version: String,
    pub observed_at_ms: u64,
    pub hash: String,
    pub interpretation: String,
}

impl DesktopEvidenceReferenceWire {
    pub fn into_domain(self) -> Result<EvidenceReference, DesktopApiError> {
        let reference = EvidenceReference {
            evidence_id: EvidenceId::new(self.evidence_id)?,
            kind: self.kind.into(),
            source: self.source,
            source_version: self.source_version,
            observed_at: TimestampMs(self.observed_at_ms),
            hash: Sha256::from_hex(&self.hash).map_err(|_| DesktopApiError::InvalidRequest)?,
            interpretation: self.interpretation,
        };
        reference.validate()?;
        Ok(reference)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopTargetActionWire {
    Observe,
    Act,
    Cancel,
    Transfer,
    HumanTakeover,
    EmergencyFence,
}

impl From<DesktopTargetActionWire> for TargetAction {
    fn from(value: DesktopTargetActionWire) -> Self {
        match value {
            DesktopTargetActionWire::Observe => Self::Observe,
            DesktopTargetActionWire::Act => Self::Act,
            DesktopTargetActionWire::Cancel => Self::Cancel,
            DesktopTargetActionWire::Transfer => Self::Transfer,
            DesktopTargetActionWire::HumanTakeover => Self::HumanTakeover,
            DesktopTargetActionWire::EmergencyFence => Self::EmergencyFence,
        }
    }
}

fn actions(values: Vec<DesktopTargetActionWire>) -> BTreeSet<TargetAction> {
    values.into_iter().map(Into::into).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectRequestWire {
    pub binding: DesktopBindingWire,
    pub claim_id: String,
    pub actor_id: String,
    pub allowed_actions: Vec<DesktopTargetActionWire>,
    pub capability_evidence_hash: String,
    pub backend_exclusivity: DesktopEvidenceReferenceWire,
    pub requested_claim_ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivateRequestWire {
    pub binding: DesktopBindingWire,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopLeaseOperationWire {
    Issue {
        lease_id: String,
        ttl_ms: u64,
        allowed_actions: Vec<DesktopTargetActionWire>,
    },
    Renew {
        lease_id: String,
        ttl_ms: u64,
    },
    Release {
        lease_id: String,
    },
}

impl DesktopLeaseOperationWire {
    pub fn into_domain(self) -> Result<DesktopLeaseOperation, DesktopApiError> {
        Ok(match self {
            Self::Issue {
                lease_id,
                ttl_ms,
                allowed_actions,
            } => DesktopLeaseOperation::Issue {
                lease_id: LeaseId::new(lease_id)?,
                ttl_ms,
                allowed_actions: actions(allowed_actions),
            },
            Self::Renew { lease_id, ttl_ms } => DesktopLeaseOperation::Renew {
                lease_id: LeaseId::new(lease_id)?,
                ttl_ms,
            },
            Self::Release { lease_id } => DesktopLeaseOperation::Release {
                lease_id: LeaseId::new(lease_id)?,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRequestWire {
    pub binding: DesktopBindingWire,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub operation: DesktopLeaseOperationWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopHarnessWire {
    pub name: String,
    pub run_id: String,
}

/// AI caller identity. The class is fixed by the DTO; OS identity is forbidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopAiActorWire {
    pub actor_id: String,
    #[serde(default)]
    pub harness: Option<DesktopHarnessWire>,
}

impl DesktopAiActorWire {
    pub fn into_domain(self) -> Result<ActorIdentity, DesktopApiError> {
        let actor = ActorIdentity {
            actor_id: ActorId::new(self.actor_id)?,
            actor_class: ActorClass::AiOrUntrustedSameUser,
            os_user_id: None,
            os_session_id: None,
            harness: self.harness.map(|harness| HarnessMetadata {
                name: harness.name,
                run_id: harness.run_id,
            }),
        };
        actor.validate()?;
        Ok(actor)
    }
}

/// Desktop action payload. Coordinates are desktop screen coordinates, which
/// are valid only on this direction. `ui_reference` is accepted by the schema
/// only so it can be refused explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopActionWire {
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
        text: String,
    },
    PressKey {
        key: String,
    },
    UiReference {
        #[serde(default)]
        reference: Value,
        #[serde(default)]
        expected_revision: u64,
    },
}

impl DesktopActionWire {
    pub fn into_domain(self) -> Result<ActionPayload, DesktopApiError> {
        Ok(match self {
            Self::Tap { x, y } => ActionPayload::Tap { x, y },
            Self::Swipe { x1, y1, x2, y2 } => ActionPayload::Swipe { x1, y1, x2, y2 },
            Self::InputText { text } => ActionPayload::InputText {
                text: SensitiveText::new(text),
            },
            Self::PressKey { key } => ActionPayload::PressKey {
                key: SensitiveText::new(key),
            },
            Self::UiReference { .. } => {
                return Err(DesktopApiError::UnsupportedAction {
                    action: "ui_reference",
                });
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitRequestWire {
    pub binding: DesktopBindingWire,
    pub session_generation: u64,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub actor: DesktopAiActorWire,
    pub action: DesktopActionWire,
    pub operation_id: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatRequestWire {
    pub binding: DesktopBindingWire,
    pub claim_id: String,
    pub claim_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopFenceTriggerWire {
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

impl DesktopFenceTriggerWire {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaimLost => "claim_lost",
            Self::LeaseExpired => "lease_expired",
            Self::HumanTakeover => "human_takeover",
            Self::EmergencyFence => "emergency_fence",
            Self::PhysicalIntervention => "physical_intervention",
            Self::SessionRecovery => "session_recovery",
            Self::BackendFailure => "backend_failure",
            Self::TransportChanged => "transport_changed",
            Self::PermissionLost => "permission_lost",
            Self::Shutdown => "shutdown",
        }
    }

    /// Only `emergency_fence` is accepted. Every other trigger is refused with
    /// its own stable reason; none is silently rewritten to `emergency_fence`.
    pub fn into_domain(self) -> Result<FenceTrigger, DesktopApiError> {
        match self {
            Self::EmergencyFence => Ok(FenceTrigger::EmergencyFence),
            other => Err(DesktopApiError::FenceTriggerNotAvailable {
                trigger: other.as_str(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FenceRequestWire {
    pub binding: DesktopBindingWire,
    pub expected_fence_epoch: u64,
    pub next_fence_epoch: u64,
    pub trigger: DesktopFenceTriggerWire,
}

/// The takeover route accepts the phone-shaped fields only so it can return the
/// stable `desktop_human_takeover_not_available` refusal instead of a schema
/// error. The daemon never reads, stores, echoes, or logs `actor`/`credential`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverRequestWire {
    #[serde(default)]
    pub binding: Option<DesktopBindingWire>,
    #[serde(default)]
    pub actor: Option<Value>,
    #[serde(default)]
    pub credential: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseRequestWire {
    pub binding: DesktopBindingWire,
}
