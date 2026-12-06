use mgo_core::phase1::{
    Deadline,
    error::ErrorCode,
    identity::{MonotonicMillis, OperationId, TimestampMs},
    result::{OperationOutcome, OperationState, WasDispatched},
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalTarget {
    pub target_id: String,
    pub surface_id: String,
    pub discovery_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSession {
    pub session_id: String,
    pub target: LocalTarget,
    pub claim_epoch: u64,
    pub session_generation: u64,
    pub fence_epoch: u64,
    pub transport_generation: u64,
    pub state: LocalSessionState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalSessionState {
    Active,
    Suspended,
    Backgrounded,
    Fenced,
    Lost,
    ProcessDied,
    PermissionRevoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorClass {
    HostApp,
    EmbeddedAutomation,
    LocalHuman,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalActor {
    pub(crate) actor_id: String,
    pub(crate) class: ActorClass,
}

impl LocalActor {
    pub(crate) fn new(actor_id: String, class: ActorClass) -> Self {
        Self { actor_id, class }
    }

    pub fn actor_id(&self) -> &str {
        &self.actor_id
    }

    pub fn class(&self) -> ActorClass {
        self.class
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalLease {
    pub lease_id: String,
    pub target: LocalTarget,
    pub session_id: String,
    pub actor: LocalActor,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub expires_at: MonotonicMillis,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalClaim {
    pub claim_id: String,
    pub target: LocalTarget,
    pub epoch: u64,
    pub daemon_instance_id: String,
    pub session_id: String,
}

/// Phone-local, non-wire projection of the closed WP1 operation-result taxonomy.
///
/// WP1 remains the owner of the full `ResultSemantics`, `OperationResult`, and
/// `TargetOperationResult` contracts. This compact runtime status reuses their
/// state, outcome, and tri-state dispatch facts so the runtime cannot invent a
/// fourth boolean-like dispatch state or collapse unknown side effects into
/// success. It intentionally omits schema, evidence, delivery/effect
/// confirmation, and timestamps; it must not be serialized or substituted for a
/// frozen wire result. Peer integration returns frozen DTOs and errors directly,
/// and full result construction remains an explicit runtime integration delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationStatus {
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
}

impl OperationStatus {
    pub const fn queued() -> Self {
        Self {
            state: OperationState::Queued,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::False,
            lease_invalidated: false,
            error: None,
        }
    }

    pub const fn dispatched() -> Self {
        Self {
            state: OperationState::Dispatched,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: None,
        }
    }

    pub const fn completed() -> Self {
        Self {
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: None,
        }
    }

    pub const fn failed_no_effect() -> Self {
        Self {
            state: OperationState::Failed,
            outcome: OperationOutcome::FailedNoEffect,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: Some(ErrorCode::BackendError),
        }
    }

    pub const fn partial_effect() -> Self {
        Self {
            state: OperationState::Failed,
            outcome: OperationOutcome::PartialEffect,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: Some(ErrorCode::BackendError),
        }
    }

    pub const fn outcome_unknown(was_dispatched: WasDispatched) -> Self {
        Self {
            state: OperationState::OutcomeUnknown,
            outcome: OperationOutcome::Unknown,
            was_dispatched,
            lease_invalidated: false,
            error: Some(ErrorCode::OutcomeUnknown),
        }
    }

    pub const fn outcome_unknown_after_restart(was_dispatched: WasDispatched) -> Self {
        Self {
            state: OperationState::OutcomeUnknown,
            outcome: OperationOutcome::Unknown,
            was_dispatched,
            lease_invalidated: true,
            error: Some(ErrorCode::OutcomeUnknown),
        }
    }

    pub const fn fenced_before_dispatch() -> Self {
        Self {
            state: OperationState::Fenced,
            outcome: OperationOutcome::NotDispatched,
            was_dispatched: WasDispatched::False,
            lease_invalidated: true,
            error: Some(ErrorCode::StaleFence),
        }
    }

    pub const fn timed_out_before_dispatch() -> Self {
        Self {
            state: OperationState::TimedOutBeforeDispatch,
            outcome: OperationOutcome::NotDispatched,
            was_dispatched: WasDispatched::False,
            lease_invalidated: false,
            error: Some(ErrorCode::DeadlineExceeded),
        }
    }

    pub const fn cancel_requested(was_dispatched: WasDispatched) -> Self {
        Self {
            state: OperationState::CancelRequested,
            outcome: OperationOutcome::Pending,
            was_dispatched,
            lease_invalidated: false,
            error: None,
        }
    }

    pub const fn cancelled_before_dispatch() -> Self {
        Self {
            state: OperationState::CancelledBeforeDispatch,
            outcome: OperationOutcome::NotDispatched,
            was_dispatched: WasDispatched::False,
            lease_invalidated: false,
            error: None,
        }
    }

    pub const fn cancelled_by_backend() -> Self {
        Self {
            state: OperationState::CancelledByBackend,
            outcome: OperationOutcome::Unknown,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: Some(ErrorCode::OutcomeUnknown),
        }
    }

    pub const fn with_lease_invalidated(mut self) -> Self {
        self.lease_invalidated = true;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOperation {
    pub operation_id: OperationId,
    pub session_id: String,
    pub target: LocalTarget,
    pub actor: LocalActor,
    pub lease_id: String,
    pub deadline: Deadline,
    /// Opaque action payload supplied by the host app when the operation was
    /// submitted. It is handed to the native seam unchanged and never logged.
    pub payload: String,
    pub status: OperationStatus,
    pub cancellation_requested: bool,
    pub approval_id: Option<String>,
    pub approval_consumed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanApproval {
    pub approval_id: String,
    pub operation_id: OperationId,
    pub target: LocalTarget,
    pub session_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub actor: LocalActor,
    pub action_digest: String,
    pub created_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub state: ApprovalState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalState {
    Pending,
    Consumed,
    Rejected,
    Expired,
    Invalidated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAppIdentity {
    pub app_id: String,
    pub installation_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleEvent {
    Suspended,
    Backgrounded,
    Foregrounded,
    ProcessDied,
    PermissionRevoked,
    TargetLost,
}
