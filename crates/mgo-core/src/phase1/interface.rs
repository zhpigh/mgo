//! Harness-neutral interface semantics for MCP, CLI, Skill, custom scripts, and
//! SDK/API adapters. Adapters are transport/rendering layers only: every request
//! still passes through authenticated actor binding, claim/session/lease/fence
//! validation, idempotency, native policy, privacy, and audit admission.

use serde::{Deserialize, Serialize};

use crate::peer_ports::{PeerBridgeOperation, PeerBridgeRequest, validate_peer_request};
use crate::phase1::{
    capability::CapabilitySnapshot,
    domain::AuthorityScope,
    error::{ContractError, ErrorCode, ProtocolError},
    human::{ActorClass, ActorIdentity},
    identity::{
        ActorId, CancellationTokenId, CorrelationId, IdempotencyKey, OperationId, RequestId,
        TargetId,
    },
    observation::UiTreeSnapshot,
    session::DeviceSession,
    version::{CompatibilityWindow, ProtocolVersion},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InterfaceKind {
    Mcp,
    Cli,
    Skill,
    CustomScript,
    SdkApi,
}

impl InterfaceKind {
    pub const ALL: [Self; 5] = [
        Self::Mcp,
        Self::Cli,
        Self::Skill,
        Self::CustomScript,
        Self::SdkApi,
    ];
}

/// Closed operation vocabulary shared by every interface. The concrete request
/// payload is carried by the corresponding versioned protocol operation; this
/// vocabulary is for audit correlation and adapter capability reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum HarnessOperation {
    DiscoverTargets,
    DescribeTarget,
    DescribeCapabilities,
    AcquireSession,
    ObserveState,
    SnapshotTree,
    SubscribeFrames,
    Act,
    Cancel,
    Takeover,
    EmergencyFence,
    ReleaseSession,
    SubscribeEvents,
    GetAuditSummary,
    Pair,
    Authenticate,
    Negotiate,
    OpenSession,
    RenewSession,
    FenceSession,
    RevokePairing,
    CloseSession,
    MapRemotePrincipal,
    AuthorizeRemoteRequest,
    ReconcileRemoteState,
    IssueRemoteLease,
    RenewRemoteLease,
    FenceRemoteLease,
    RevokeRemoteLease,
    TransferManifest,
    AuthorizeActivation,
    CommitActivation,
    GetActivationStatus,
    MarkDestinationReady,
    AbortTransfer,
}

impl HarnessOperation {
    pub const ALL: [Self; 35] = [
        Self::DiscoverTargets,
        Self::DescribeTarget,
        Self::DescribeCapabilities,
        Self::AcquireSession,
        Self::ObserveState,
        Self::SnapshotTree,
        Self::SubscribeFrames,
        Self::Act,
        Self::Cancel,
        Self::Takeover,
        Self::EmergencyFence,
        Self::ReleaseSession,
        Self::SubscribeEvents,
        Self::GetAuditSummary,
        Self::Pair,
        Self::Authenticate,
        Self::Negotiate,
        Self::OpenSession,
        Self::RenewSession,
        Self::FenceSession,
        Self::RevokePairing,
        Self::CloseSession,
        Self::MapRemotePrincipal,
        Self::AuthorizeRemoteRequest,
        Self::ReconcileRemoteState,
        Self::IssueRemoteLease,
        Self::RenewRemoteLease,
        Self::FenceRemoteLease,
        Self::RevokeRemoteLease,
        Self::TransferManifest,
        Self::AuthorizeActivation,
        Self::CommitActivation,
        Self::GetActivationStatus,
        Self::MarkDestinationReady,
        Self::AbortTransfer,
    ];

    pub const fn requires_mutation_authority(self) -> bool {
        matches!(
            self,
            Self::Act
                | Self::Cancel
                | Self::Takeover
                | Self::EmergencyFence
                | Self::ReleaseSession
                | Self::Pair
                | Self::OpenSession
                | Self::RevokePairing
                | Self::CloseSession
                | Self::MapRemotePrincipal
                | Self::IssueRemoteLease
                | Self::FenceRemoteLease
                | Self::RevokeRemoteLease
                | Self::TransferManifest
                | Self::AuthorizeActivation
                | Self::CommitActivation
                | Self::MarkDestinationReady
                | Self::AbortTransfer
        )
    }

    pub const fn peer_operation(self) -> Option<PeerBridgeOperation> {
        match self {
            Self::Pair => Some(PeerBridgeOperation::Pair),
            Self::Authenticate => Some(PeerBridgeOperation::Authenticate),
            Self::Negotiate => Some(PeerBridgeOperation::Negotiate),
            Self::OpenSession => Some(PeerBridgeOperation::OpenSession),
            Self::RenewSession => Some(PeerBridgeOperation::RenewSession),
            Self::FenceSession => Some(PeerBridgeOperation::FenceSession),
            Self::RevokePairing => Some(PeerBridgeOperation::RevokePairing),
            Self::CloseSession => Some(PeerBridgeOperation::CloseSession),
            Self::MapRemotePrincipal => Some(PeerBridgeOperation::MapRemotePrincipal),
            Self::AuthorizeRemoteRequest => Some(PeerBridgeOperation::AuthorizeRemoteRequest),
            Self::ReconcileRemoteState => Some(PeerBridgeOperation::ReconcileRemoteState),
            Self::IssueRemoteLease => Some(PeerBridgeOperation::IssueRemoteLease),
            Self::RenewRemoteLease => Some(PeerBridgeOperation::RenewRemoteLease),
            Self::FenceRemoteLease => Some(PeerBridgeOperation::FenceRemoteLease),
            Self::RevokeRemoteLease => Some(PeerBridgeOperation::RevokeRemoteLease),
            Self::TransferManifest => Some(PeerBridgeOperation::TransferManifest),
            Self::AuthorizeActivation => Some(PeerBridgeOperation::AuthorizeActivation),
            Self::CommitActivation => Some(PeerBridgeOperation::CommitActivation),
            Self::GetActivationStatus => Some(PeerBridgeOperation::GetActivationStatus),
            Self::MarkDestinationReady => Some(PeerBridgeOperation::MarkDestinationReady),
            Self::AbortTransfer => Some(PeerBridgeOperation::AbortTransfer),
            _ => None,
        }
    }
}

/// Stable, content-free audit correlation carried by every interface. Action
/// parameters and secret proofs never belong here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InterfaceAuditContext {
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
    pub operation_id: Option<OperationId>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub cancellation_token: Option<CancellationTokenId>,
}

impl InterfaceAuditContext {
    pub fn validate(&self) -> Result<(), ContractError> {
        // Cancellation correlates to an existing operation and deliberately has
        // no new idempotency key. A key, when present, still requires its original
        // operation identity.
        if self.idempotency_key.is_some() && self.operation_id.is_none() {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

/// Common semantics that an adapter must preserve when translating its native
/// request into a protocol request. `actor_id` is authenticated by the adapter's
/// host runtime; a remote assertion alone is never sufficient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessRequest {
    pub interface: InterfaceKind,
    pub operation: HarnessOperation,
    pub actor: ActorIdentity,
    pub target_id: Option<TargetId>,
    /// Authenticated target authority supplied by the owning runtime, never an
    /// adapter-created grant.
    pub authority_scope: Option<AuthorityScope>,
    /// Required exactly for pairing-aware operations; validated with the same
    /// closed peer contract as the protocol boundary.
    pub peer_request: Option<Box<PeerBridgeRequest>>,
    pub audit: InterfaceAuditContext,
}

impl HarnessRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        let bytes = serde_json::to_vec(self).map_err(|_| ContractError::InvalidRequest)?;
        crate::phase1::bounds::request_bytes(&bytes)?;
        self.actor.validate()?;
        self.audit.validate()?;
        let targetless = matches!(
            self.operation,
            HarnessOperation::DiscoverTargets
                | HarnessOperation::SubscribeEvents
                | HarnessOperation::GetAuditSummary
                | HarnessOperation::Pair
                | HarnessOperation::Authenticate
                | HarnessOperation::Negotiate
                | HarnessOperation::RevokePairing
        );
        if targetless != self.target_id.is_none() {
            return Err(ContractError::InvalidRequest);
        }
        if targetless {
            if self.authority_scope.is_some() {
                return Err(ContractError::InvalidScope);
            }
        } else {
            let scope = self
                .authority_scope
                .as_ref()
                .ok_or(ContractError::InvalidScope)?;
            scope.validate()?;
            if self.target_id.as_ref() != Some(&scope.target_id) {
                return Err(ContractError::InvalidScope);
            }
        }
        if let Some(peer_operation) = self.operation.peer_operation() {
            let request = self
                .peer_request
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            validate_peer_request(request)?;
            if request.operation() != peer_operation {
                return Err(ContractError::InvalidRequest);
            }
            match request.target_scope() {
                Some((target_id, scope)) => {
                    if self.target_id.as_ref() != Some(target_id)
                        || self.authority_scope.as_ref() != Some(scope)
                    {
                        return Err(ContractError::InvalidScope);
                    }
                }
                None if targetless => {}
                None => return Err(ContractError::InvalidScope),
            }
        } else if self.peer_request.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        if self.operation == HarnessOperation::Act
            && (self.audit.operation_id.is_none() || self.audit.idempotency_key.is_none())
        {
            return Err(ContractError::InvalidRequest);
        }
        if self.operation == HarnessOperation::Cancel && self.audit.operation_id.is_none() {
            return Err(ContractError::InvalidRequest);
        }
        let requires_human_confirmation = matches!(
            self.operation,
            HarnessOperation::Pair
                | HarnessOperation::RevokePairing
                | HarnessOperation::Takeover
                | HarnessOperation::EmergencyFence
                | HarnessOperation::FenceSession
                | HarnessOperation::CloseSession
                | HarnessOperation::MapRemotePrincipal
                | HarnessOperation::FenceRemoteLease
                | HarnessOperation::RevokeRemoteLease
                | HarnessOperation::TransferManifest
                | HarnessOperation::AuthorizeActivation
                | HarnessOperation::CommitActivation
                | HarnessOperation::MarkDestinationReady
                | HarnessOperation::AbortTransfer
        );
        if requires_human_confirmation && self.actor.actor_class != ActorClass::HumanBrokerVerified
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    /// Interface adapters cannot use this mapping to skip native authority or
    /// policy checks; it only produces the stable external error taxonomy.
    pub fn map_error(error: ErrorCode) -> ErrorCode {
        error
    }
}

/// Native-policy input to capability disclosure. The runtime supplies this
/// policy after authenticating the actor; an adapter or caller cannot use it to
/// grant a permission that the native authority does not grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityVisibilityRule {
    pub allowed_permissions: Vec<String>,
    pub human_only_permissions: Vec<String>,
}

impl CapabilityVisibilityRule {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::collection(
            self.allowed_permissions.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        crate::phase1::bounds::collection(
            self.human_only_permissions.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        for permission in self
            .allowed_permissions
            .iter()
            .chain(&self.human_only_permissions)
        {
            crate::phase1::bounds::text(permission, 256)?;
        }
        let mut allowed = self.allowed_permissions.clone();
        let mut human_only = self.human_only_permissions.clone();
        allowed.sort();
        allowed.dedup();
        human_only.sort();
        human_only.dedup();
        if allowed != self.allowed_permissions
            || human_only != self.human_only_permissions
            || human_only
                .iter()
                .any(|permission| !allowed.iter().any(|allowed| allowed == permission))
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Filter a capability snapshot for an already authenticated actor. Filtering
/// changes disclosure only; every later operation is still authorized by the
/// same native policy and authority path.
pub fn filter_capabilities_for_actor(
    snapshot: &CapabilitySnapshot,
    actor: &ActorIdentity,
    target_id: TargetId,
    rule: &CapabilityVisibilityRule,
) -> Result<HarnessCapabilities, ContractError> {
    actor.validate()?;
    snapshot.validate()?;
    rule.validate()?;
    let mut capabilities = snapshot.clone();
    capabilities.records.retain(|_, record| {
        record.availability != crate::phase1::capability::Availability::PermissionDenied
            && record.required_permissions.iter().all(|permission| {
                rule.allowed_permissions
                    .iter()
                    .any(|allowed| allowed == permission)
            })
            && (actor.actor_class == ActorClass::HumanBrokerVerified
                || !record.required_permissions.iter().any(|permission| {
                    rule.human_only_permissions
                        .iter()
                        .any(|human| human == permission)
                }))
    });
    Ok(HarnessCapabilities {
        actor_id: actor.actor_id.clone(),
        target_id,
        capabilities,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessCapabilities {
    pub actor_id: ActorId,
    pub target_id: TargetId,
    pub capabilities: CapabilitySnapshot,
}

/// Version and operation negotiation is explicit for every interface. The
/// runtime supplies the server window and policy-allowed operations; requested
/// operations are caller preferences, never authority grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessNegotiationRequest {
    pub interface: InterfaceKind,
    pub actor: ActorIdentity,
    pub audit: InterfaceAuditContext,
    pub client_version: ProtocolVersion,
    pub client_window: CompatibilityWindow,
    pub requested_operations: Vec<HarnessOperation>,
}

impl HarnessNegotiationRequest {
    pub fn validate(&self) -> Result<(), ContractError> {
        let bytes = serde_json::to_vec(self).map_err(|_| ContractError::InvalidRequest)?;
        crate::phase1::bounds::request_bytes(&bytes)?;
        self.actor.validate()?;
        self.audit.validate()?;
        crate::phase1::bounds::collection(
            self.requested_operations.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        if self.requested_operations.is_empty() || !self.client_window.contains(self.client_version)
        {
            return Err(ContractError::InvalidRequest);
        }
        let mut operations = self.requested_operations.clone();
        operations.sort_by_key(|operation| *operation as u8);
        operations.dedup();
        if operations != self.requested_operations {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessNegotiationReply {
    pub interface: InterfaceKind,
    pub actor_id: ActorId,
    pub protocol_version: ProtocolVersion,
    pub enabled_operations: Vec<HarnessOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum HarnessNegotiationOutcome {
    Negotiated { reply: HarnessNegotiationReply },
    Incompatible { error: ErrorCode },
    Rejected { error: ErrorCode },
}

/// Deterministic negotiation semantics shared by MCP, CLI, Skill, custom
/// scripts, and SDK/API adapters. A rejected operation set cannot be escalated
/// by an adapter because the policy list is supplied by the owning runtime.
pub fn negotiate_harness(
    request: &HarnessNegotiationRequest,
    server_version: ProtocolVersion,
    server_window: CompatibilityWindow,
    policy_allowed_operations: &[HarnessOperation],
) -> Result<HarnessNegotiationOutcome, ContractError> {
    request.validate()?;
    let protocol_version = match CompatibilityWindow::negotiate(
        request.client_window,
        request.client_version,
        server_window,
        server_version,
    ) {
        Ok(version) => version,
        Err(_) => {
            return Ok(HarnessNegotiationOutcome::Incompatible {
                error: ErrorCode::ProtocolVersionIncompatible,
            });
        }
    };
    let enabled_operations = HarnessOperation::ALL
        .into_iter()
        .filter(|operation| {
            request.requested_operations.contains(operation)
                && policy_allowed_operations.contains(operation)
        })
        .collect::<Vec<_>>();
    if enabled_operations.is_empty() {
        return Ok(HarnessNegotiationOutcome::Rejected {
            error: ErrorCode::PermissionDenied,
        });
    }
    Ok(HarnessNegotiationOutcome::Negotiated {
        reply: HarnessNegotiationReply {
            interface: request.interface,
            actor_id: request.actor.actor_id.clone(),
            protocol_version,
            enabled_operations,
        },
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessObservation {
    pub session: DeviceSession,
    pub tree: Option<UiTreeSnapshot>,
}

/// Typed adapter outcome. Error responses use the same closed `ErrorCode`
/// taxonomy as protocol responses; adapters must preserve unknown outcomes.
// The public by-value outcome intentionally carries complete typed replies.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum HarnessOutcome {
    Negotiated {
        negotiation: HarnessNegotiationOutcome,
    },
    Discovered {
        targets: Vec<crate::phase1::AuthorityScope>,
    },
    Capabilities {
        capabilities: HarnessCapabilities,
    },
    Session {
        session: DeviceSession,
    },
    Observation {
        observation: HarnessObservation,
    },
    Tree {
        tree: UiTreeSnapshot,
    },
    ActionAccepted {
        operation_id: OperationId,
        idempotency_key: Option<IdempotencyKey>,
    },
    AuditSummary {
        records: Vec<crate::phase1::audit::AuditRecord>,
        health: crate::phase1::audit::AuditHealth,
        truncated: bool,
    },
    TargetSession {
        session: crate::phase1::TargetSession,
    },
    TargetOperation {
        result: crate::phase1::TargetOperationResult,
    },
    TargetObservation {
        observation: crate::phase1::TargetObservation,
    },
    TargetCancellation {
        cancellation: crate::phase1::TargetCancellation,
    },
    PeerBridge {
        reply: crate::peer_ports::PeerBridgeReply,
    },
    Unit,
}

/// Runtime boundary implemented by each interface adapter. Implementations must
/// call the same authority and native policy path as protocol adapters; there is
/// deliberately no platform mutation method on this trait.
pub trait HarnessInterfacePort: Send + Sync {
    fn interface_kind(&self) -> InterfaceKind;

    fn negotiate(
        &self,
        _request: HarnessNegotiationRequest,
        _server_version: ProtocolVersion,
        _server_window: CompatibilityWindow,
        _policy_allowed_operations: &[HarnessOperation],
    ) -> Result<HarnessNegotiationOutcome, ProtocolError> {
        Err(ProtocolError::new(ErrorCode::UnsupportedCapability))
    }

    fn execute(
        &self,
        request: HarnessRequest,
    ) -> Result<HarnessOutcome, crate::phase1::error::ProtocolError>;
}
