//! Desktop API dispatcher.
//!
//! Every authority route is one call into the single
//! [`DesktopAuthorityRuntime`]. The dispatcher stamps daemon-owned clocks,
//! derives the canonical/payload hashes, and maps runtime decisions to the
//! closed wire outcome. It never keeps claim/session/lease/fence/idempotency/
//! audit state of its own.

use std::sync::Arc;

use mgo_core::phase1::{
    audit::AuditRecord,
    capability::Sha256,
    error::ErrorCode,
    idempotency::{IdempotencyKeyScope, OriginalOperationScope},
    identity::{
        ClaimEpoch, ClaimId, CorrelationId, FenceEpoch, IdempotencyKey, MonotonicMillis,
        OperationId, RequestId, SessionGeneration, TimestampMs,
    },
    target::{TargetAction, TargetActionEnvelope},
    version::{ProtocolVersion, SchemaVersion},
};
use serde_json::Value;

use super::canonical::{desktop_canonical_hash, desktop_payload_hash};
use super::dto::{DesktopApiRequest, DesktopLeaseOperationWire, DesktopTargetActionWire};
use super::{
    DESKTOP_API_VERSION, DesktopApiError, DesktopApiOutcome, DesktopSubmitDisposition,
    MAX_DESKTOP_API_REQUEST_BYTES,
};
use crate::desktop_runtime::{
    model::{
        DesktopActivateCommand, DesktopAuthorityOutcome, DesktopConnectRequest,
        DesktopFenceCommand, DesktopHeartbeatCommand, DesktopLeaseCommandRequest,
        DesktopReleaseCommand, DesktopRequestContext, DesktopReserveCommand,
    },
    runtime::{DesktopAuthorityRuntime, DesktopClock},
    system::MemoryDesktopAuditSink,
};

pub struct DesktopApiDispatcher {
    runtime: Arc<DesktopAuthorityRuntime>,
    clock: Arc<dyn DesktopClock>,
    audit: Arc<MemoryDesktopAuditSink>,
}

impl DesktopApiDispatcher {
    pub fn new(
        runtime: Arc<DesktopAuthorityRuntime>,
        clock: Arc<dyn DesktopClock>,
        audit: Arc<MemoryDesktopAuditSink>,
    ) -> Self {
        Self {
            runtime,
            clock,
            audit,
        }
    }

    pub fn runtime(&self) -> &Arc<DesktopAuthorityRuntime> {
        &self.runtime
    }

    pub fn wall_now(&self) -> TimestampMs {
        self.clock.wall_at()
    }

    /// Authority audit records, newest `limit`, in append order.
    pub fn audit_snapshot(&self, limit: usize) -> Vec<AuditRecord> {
        self.audit.snapshot(limit)
    }

    pub fn decode(&self, bytes: &[u8]) -> Result<DesktopApiRequest, DesktopApiError> {
        if bytes.len() > MAX_DESKTOP_API_REQUEST_BYTES {
            return Err(DesktopApiError::Oversized {
                limit: MAX_DESKTOP_API_REQUEST_BYTES,
                actual: bytes.len(),
            });
        }
        let text = std::str::from_utf8(bytes).map_err(|_| DesktopApiError::Malformed)?;
        serde_json::from_str(text).map_err(|_| DesktopApiError::Malformed)
    }

    pub fn decode_value(&self, value: Value) -> Result<DesktopApiRequest, DesktopApiError> {
        serde_json::from_value(value).map_err(|_| DesktopApiError::Malformed)
    }

    pub fn validate_version(&self, version: &str) -> Result<(), DesktopApiError> {
        if version == DESKTOP_API_VERSION {
            Ok(())
        } else {
            Err(DesktopApiError::VersionMismatch {
                actual: version.to_string(),
            })
        }
    }

    fn now(&self) -> (TimestampMs, MonotonicMillis) {
        (self.clock.wall_at(), self.clock.monotonic_at())
    }

    fn context(
        &self,
        request_id: &str,
        correlation_id: &str,
    ) -> Result<DesktopRequestContext, DesktopApiError> {
        Ok(DesktopRequestContext {
            request_id: RequestId::new(request_id).map_err(|_| DesktopApiError::InvalidRequest)?,
            correlation_id: CorrelationId::new(correlation_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
        })
    }

    fn internal() -> DesktopApiError {
        DesktopApiError::Runtime {
            code: ErrorCode::InternalError,
        }
    }

    /// Dispatch one already-parsed request. Host-owned routes (`capabilities`,
    /// `status`, `audit_summary`) and the always-refused `human_takeover` route
    /// are handled by [`super::server::DesktopApiServer`], not here.
    pub fn dispatch(
        &self,
        request: DesktopApiRequest,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        self.validate_version(request.api_version())?;
        let context = self.context(request.request_id(), request.correlation_id())?;
        match request {
            DesktopApiRequest::Connect { request, .. } => self.connect(request, context),
            DesktopApiRequest::Activate { request, .. } => self.activate(request, context),
            DesktopApiRequest::Lease { request, .. } => self.lease(request, context),
            DesktopApiRequest::Submit { request, .. } => self.submit(request, context),
            DesktopApiRequest::Heartbeat { request, .. } => self.heartbeat(request, context),
            DesktopApiRequest::Fence { request, .. } => self.fence(request, context),
            DesktopApiRequest::Release { request, .. } => self.release(request, context),
            DesktopApiRequest::Recover { .. } => self.recover(context),
            DesktopApiRequest::HumanTakeover { .. } => {
                Err(DesktopApiError::HumanIdentityNotAvailable)
            }
            DesktopApiRequest::Capabilities { .. }
            | DesktopApiRequest::Status { .. }
            | DesktopApiRequest::AuditSummary { .. } => Err(DesktopApiError::HostRouteRequired),
        }
    }

    fn connect(
        &self,
        request: super::dto::ConnectRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let (wall_at, monotonic_at) = self.now();
        let command = DesktopConnectRequest {
            binding: request.binding.into_domain()?,
            claim_id: ClaimId::new(request.claim_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            actor_id: mgo_core::phase1::identity::ActorId::new(request.actor_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            allowed_actions: request
                .allowed_actions
                .into_iter()
                .map(TargetAction::from)
                .collect(),
            capability_evidence_hash: Sha256::from_hex(&request.capability_evidence_hash)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            backend_exclusivity: request.backend_exclusivity.into_domain()?,
            requested_claim_ttl_ms: request.requested_claim_ttl_ms,
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.connect(command)? {
            DesktopAuthorityOutcome::Connected {
                session_generation,
                claim_epoch,
                fence_epoch,
            } => Ok(DesktopApiOutcome::Connected {
                session_generation,
                claim_epoch,
                fence_epoch,
            }),
            _ => Err(Self::internal()),
        }
    }

    fn activate(
        &self,
        request: super::dto::ActivateRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let (wall_at, monotonic_at) = self.now();
        let command = DesktopActivateCommand {
            binding: request.binding.into_domain()?,
            claim_id: ClaimId::new(request.claim_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            claim_epoch: ClaimEpoch::new(request.claim_epoch),
            fence_epoch: FenceEpoch::new(request.fence_epoch),
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.activate(command)? {
            DesktopAuthorityOutcome::Activated {
                session_generation,
                claim_epoch,
                fence_epoch,
            } => Ok(DesktopApiOutcome::Activated {
                session_generation,
                claim_epoch,
                fence_epoch,
            }),
            _ => Err(Self::internal()),
        }
    }

    fn lease(
        &self,
        request: super::dto::LeaseRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let (wall_at, monotonic_at) = self.now();
        let operation: DesktopLeaseOperationWire = request.operation;
        let command = DesktopLeaseCommandRequest {
            binding: request.binding.into_domain()?,
            claim_id: ClaimId::new(request.claim_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            claim_epoch: ClaimEpoch::new(request.claim_epoch),
            fence_epoch: FenceEpoch::new(request.fence_epoch),
            operation: operation.into_domain()?,
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.lease(command)? {
            DesktopAuthorityOutcome::LeaseChanged { lease_id, state } => {
                Ok(DesktopApiOutcome::LeaseChanged { lease_id, state })
            }
            _ => Err(Self::internal()),
        }
    }

    fn submit(
        &self,
        request: super::dto::SubmitRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let binding = request.binding.into_domain()?;
        let actor = request.actor.into_domain()?;
        let action = request.action.into_domain()?;
        let actor_id = actor.actor_id.clone();
        let session_generation = SessionGeneration::new(request.session_generation);
        let claim_id =
            ClaimId::new(request.claim_id).map_err(|_| DesktopApiError::InvalidRequest)?;
        let claim_epoch = ClaimEpoch::new(request.claim_epoch);
        let fence_epoch = FenceEpoch::new(request.fence_epoch);
        let operation_id =
            OperationId::new(request.operation_id).map_err(|_| DesktopApiError::InvalidRequest)?;
        let idempotency_key = IdempotencyKey::new(request.idempotency_key)
            .map_err(|_| DesktopApiError::InvalidRequest)?;
        let scope = binding.authority_scope.clone();
        let canonical_hash = desktop_canonical_hash(&scope, &actor_id, &action, &idempotency_key)?;
        let payload_hash = desktop_payload_hash(&action)?;
        let original_scope = OriginalOperationScope {
            authority: scope.clone(),
            actor_id: actor_id.clone(),
            claim_scope: None,
            claim_id: claim_id.clone(),
            session_id: binding.session_id.clone(),
            session_generation,
            claim_epoch,
            fence_epoch,
        };
        let envelope = TargetActionEnvelope {
            authority_scope: scope,
            session_id: binding.session_id.clone(),
            session_generation,
            claim_id,
            claim_epoch,
            fence_epoch,
            daemon_boot_id: binding.daemon_boot_id.clone(),
            daemon_instance_id: binding.daemon_instance_id.clone(),
            backend_instance_id: binding.backend_instance_id.clone(),
            protocol_version: ProtocolVersion::CURRENT,
            schema_version: SchemaVersion::PROTOCOL_V1,
            operation_id,
            actor,
            action,
            original_scope,
            idempotency_key,
            canonical_hash,
            payload_hash,
            remote_lease_id: None,
        };
        envelope
            .validate()
            .map_err(|_| DesktopApiError::InvalidRequest)?;
        let (wall_at, monotonic_at) = self.now();
        match self.runtime.input(DesktopReserveCommand {
            envelope,
            wall_at,
            monotonic_at,
            context,
        })? {
            crate::desktop_runtime::model::DesktopInputOutcome::Dispatched { record } => {
                Ok(DesktopApiOutcome::Submitted {
                    disposition: DesktopSubmitDisposition::Dispatched,
                    record: Box::new(record),
                })
            }
            crate::desktop_runtime::model::DesktopInputOutcome::DuplicateInProgress { record } => {
                Ok(DesktopApiOutcome::Submitted {
                    disposition: DesktopSubmitDisposition::DuplicateInProgress,
                    record: Box::new(record),
                })
            }
            crate::desktop_runtime::model::DesktopInputOutcome::DuplicateTerminal { record } => {
                Ok(DesktopApiOutcome::Submitted {
                    disposition: DesktopSubmitDisposition::DuplicateTerminal,
                    record: Box::new(record),
                })
            }
        }
    }

    fn heartbeat(
        &self,
        request: super::dto::HeartbeatRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let (wall_at, monotonic_at) = self.now();
        let command = DesktopHeartbeatCommand {
            binding: request.binding.into_domain()?,
            claim_id: ClaimId::new(request.claim_id)
                .map_err(|_| DesktopApiError::InvalidRequest)?,
            claim_epoch: ClaimEpoch::new(request.claim_epoch),
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.heartbeat(command)? {
            DesktopAuthorityOutcome::Heartbeat { expires_at } => {
                Ok(DesktopApiOutcome::Heartbeat { expires_at })
            }
            _ => Err(Self::internal()),
        }
    }

    fn fence(
        &self,
        request: super::dto::FenceRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let trigger = request.trigger.into_domain()?;
        let (wall_at, monotonic_at) = self.now();
        let command = DesktopFenceCommand {
            binding: request.binding.into_domain()?,
            expected_fence_epoch: FenceEpoch::new(request.expected_fence_epoch),
            next_fence_epoch: FenceEpoch::new(request.next_fence_epoch),
            trigger,
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.fence(command)? {
            DesktopAuthorityOutcome::Fenced {
                previous_fence_epoch,
                fence_epoch,
            } => Ok(DesktopApiOutcome::Fenced {
                previous_fence_epoch,
                fence_epoch,
            }),
            _ => Err(Self::internal()),
        }
    }

    fn release(
        &self,
        request: super::dto::ReleaseRequestWire,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        let (wall_at, monotonic_at) = self.now();
        let command = DesktopReleaseCommand {
            binding: request.binding.into_domain()?,
            wall_at,
            monotonic_at,
            context,
        };
        match self.runtime.release(command)? {
            DesktopAuthorityOutcome::Released { fence_epoch } => {
                Ok(DesktopApiOutcome::Released { fence_epoch })
            }
            _ => Err(Self::internal()),
        }
    }

    fn recover(
        &self,
        context: DesktopRequestContext,
    ) -> Result<DesktopApiOutcome, DesktopApiError> {
        match self.runtime.recover(context)? {
            DesktopAuthorityOutcome::Recovered { report } => {
                Ok(DesktopApiOutcome::Recovered { report })
            }
            _ => Err(Self::internal()),
        }
    }
}

/// Build the idempotency scope used by the authority runtime. Exposed for
/// regression tests that assert the API and the runtime agree on key scope.
pub fn desktop_idempotency_scope(
    envelope: &TargetActionEnvelope,
) -> Result<IdempotencyKeyScope, DesktopApiError> {
    IdempotencyKeyScope::new(
        envelope.authority_scope.clone(),
        envelope.authority_scope.target_id.clone(),
        envelope.actor.actor_id.clone(),
        envelope.idempotency_key.clone(),
    )
    .map_err(|_| DesktopApiError::InvalidRequest)
}

/// Convenience for callers that only need the DTO action enum.
pub fn target_action(action: DesktopTargetActionWire) -> TargetAction {
    action.into()
}
