use crate::result_table;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Visible boundary marker carried by every fake fixture and adapter response.
pub const MOCK_ONLY: bool = true;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentMode {
    DesktopInstallation,
    MobileEmbedded,
}

impl DeploymentMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DesktopInstallation => "desktop_installation",
            Self::MobileEmbedded => "mobile_embedded",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    LocalDesktop,
    ConnectedPhone,
    LocalPhone,
    ConnectedComputer,
}

impl Direction {
    pub const ALL: [Self; 4] = [
        Self::LocalDesktop,
        Self::ConnectedPhone,
        Self::LocalPhone,
        Self::ConnectedComputer,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::LocalDesktop => "A",
            Self::ConnectedPhone => "B",
            Self::LocalPhone => "C",
            Self::ConnectedComputer => "D",
        }
    }

    pub const fn default_mode(self) -> DeploymentMode {
        match self {
            Self::LocalDesktop | Self::ConnectedPhone => DeploymentMode::DesktopInstallation,
            Self::LocalPhone | Self::ConnectedComputer => DeploymentMode::MobileEmbedded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    DesktopApp,
    ConnectedPhone,
    PhoneAppSurface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityKind {
    HostClaim,
    PhoneResident,
    ComputerDaemon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interface {
    Mcp,
    Cli,
    Skill,
    Script,
    SdkApi,
}

impl Interface {
    pub const ALL: [Self; 5] = [
        Self::Mcp,
        Self::Cli,
        Self::Skill,
        Self::Script,
        Self::SdkApi,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Cli => "cli",
            Self::Skill => "skill",
            Self::Script => "script",
            Self::SdkApi => "sdk_api",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Queued => "queued",
            Self::Dispatched => "dispatched",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::CancelRequested => "cancel_requested",
            Self::CancelledBeforeDispatch => "cancelled_before_dispatch",
            Self::CancelledByBackend => "cancelled_by_backend",
            Self::TimedOutBeforeDispatch => "timed_out_before_dispatch",
            Self::Fenced => "fenced",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::FailedNoEffect => "failed_no_effect",
            Self::PartialEffect => "partial_effect",
            Self::NotDispatched => "not_dispatched",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WasDispatched {
    False,
    True,
    Unknown,
}

impl WasDispatched {
    pub const ALL: [Self; 3] = [Self::False, Self::True, Self::Unknown];

    pub const fn as_json(self) -> &'static str {
        match self {
            Self::False => "false",
            Self::True => "true",
            Self::Unknown => "null",
        }
    }
}

impl Serialize for WasDispatched {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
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
        D: serde::Deserializer<'de>,
    {
        struct WasDispatchedVisitor;

        impl<'de> serde::de::Visitor<'de> for WasDispatchedVisitor {
            type Value = WasDispatched;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a boolean or null dispatch fact")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(if value {
                    WasDispatched::True
                } else {
                    WasDispatched::False
                })
            }

            fn visit_none<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(WasDispatched::Unknown)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(WasDispatched::Unknown)
            }
        }

        deserializer.deserialize_any(WasDispatchedVisitor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::NotObserved => "not_observed",
            Self::Contradicted => "contradicted",
            Self::Unknown => "unknown",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotDelivered => "not_delivered",
            Self::DeliveryUncertain => "delivery_uncertain",
            Self::DeliveredUnverified => "delivered_unverified",
            Self::DeliveredVerified => "delivered_verified",
            Self::Unknown => "unknown",
        }
    }

    pub const fn blind_replay_allowed(self) -> bool {
        matches!(self, Self::NotDelivered)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldInputCleanup {
    Confirmed,
    NotConfirmed,
    Unsupported,
    Unknown,
}

impl HeldInputCleanup {
    pub const ALL: [Self; 4] = [
        Self::Confirmed,
        Self::NotConfirmed,
        Self::Unsupported,
        Self::Unknown,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NotConfirmed => "not_confirmed",
            Self::Unsupported => "unsupported",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    UnknownDevice,
    DeviceClaimed,
    OwnershipUncertain,
    StaleClaim,
    StaleSession,
    StaleFence,
    InvalidLease,
    LeaseExpired,
    ActorMismatch,
    HumanCredentialInvalid,
    HumanCredentialReplayed,
    HumanCredentialWrongScope,
    HumanActionNotAuthorized,
    BrokerUnavailable,
    IdempotencyConflict,
    IdempotencyUnavailable,
    LedgerUnavailable,
    LedgerCorrupt,
    AuditUnavailable,
    FenceJournalUnavailable,
    StaleReference,
    TreeInvalidated,
    UnsupportedCapability,
    CapabilityUnavailable,
    PermissionDenied,
    InvalidScope,
    DeadlineExceeded,
    CancellationUnsupported,
    ProtocolVersionIncompatible,
    ProtocolVersionMismatch,
    BackendError,
    BackendDisconnected,
    BackendTimeout,
    OutcomeUnknown,
    AuthorityTransferred,
    TransferIncomplete,
    TransferRejected,
    InternalError,
}

impl ErrorCode {
    pub const ALL: [Self; 39] = [
        Self::InvalidRequest,
        Self::UnknownDevice,
        Self::DeviceClaimed,
        Self::OwnershipUncertain,
        Self::StaleClaim,
        Self::StaleSession,
        Self::StaleFence,
        Self::InvalidLease,
        Self::LeaseExpired,
        Self::ActorMismatch,
        Self::HumanCredentialInvalid,
        Self::HumanCredentialReplayed,
        Self::HumanCredentialWrongScope,
        Self::HumanActionNotAuthorized,
        Self::BrokerUnavailable,
        Self::IdempotencyConflict,
        Self::IdempotencyUnavailable,
        Self::LedgerUnavailable,
        Self::LedgerCorrupt,
        Self::AuditUnavailable,
        Self::FenceJournalUnavailable,
        Self::StaleReference,
        Self::TreeInvalidated,
        Self::UnsupportedCapability,
        Self::CapabilityUnavailable,
        Self::PermissionDenied,
        Self::InvalidScope,
        Self::DeadlineExceeded,
        Self::CancellationUnsupported,
        Self::ProtocolVersionIncompatible,
        Self::ProtocolVersionMismatch,
        Self::BackendError,
        Self::BackendDisconnected,
        Self::BackendTimeout,
        Self::OutcomeUnknown,
        Self::AuthorityTransferred,
        Self::TransferIncomplete,
        Self::TransferRejected,
        Self::InternalError,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::UnknownDevice => "unknown_device",
            Self::DeviceClaimed => "device_claimed",
            Self::OwnershipUncertain => "ownership_uncertain",
            Self::StaleClaim => "stale_claim",
            Self::StaleSession => "stale_session",
            Self::StaleFence => "stale_fence",
            Self::InvalidLease => "invalid_lease",
            Self::LeaseExpired => "lease_expired",
            Self::ActorMismatch => "actor_mismatch",
            Self::HumanCredentialInvalid => "human_credential_invalid",
            Self::HumanCredentialReplayed => "human_credential_replayed",
            Self::HumanCredentialWrongScope => "human_credential_wrong_scope",
            Self::HumanActionNotAuthorized => "human_action_not_authorized",
            Self::BrokerUnavailable => "broker_unavailable",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::IdempotencyUnavailable => "idempotency_unavailable",
            Self::LedgerUnavailable => "ledger_unavailable",
            Self::LedgerCorrupt => "ledger_corrupt",
            Self::AuditUnavailable => "audit_unavailable",
            Self::FenceJournalUnavailable => "fence_journal_unavailable",
            Self::StaleReference => "stale_reference",
            Self::TreeInvalidated => "tree_invalidated",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::CapabilityUnavailable => "capability_unavailable",
            Self::PermissionDenied => "permission_denied",
            Self::InvalidScope => "invalid_scope",
            Self::DeadlineExceeded => "deadline_exceeded",
            Self::CancellationUnsupported => "cancellation_unsupported",
            Self::ProtocolVersionIncompatible => "protocol_version_incompatible",
            Self::ProtocolVersionMismatch => "protocol_version_mismatch",
            Self::BackendError => "backend_error",
            Self::BackendDisconnected => "backend_disconnected",
            Self::BackendTimeout => "backend_timeout",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::AuthorityTransferred => "authority_transferred",
            Self::TransferIncomplete => "transfer_incomplete",
            Self::TransferRejected => "transfer_rejected",
            Self::InternalError => "internal_error",
        }
    }

    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::OwnershipUncertain
                | Self::BrokerUnavailable
                | Self::IdempotencyUnavailable
                | Self::LedgerUnavailable
                | Self::AuditUnavailable
                | Self::FenceJournalUnavailable
                | Self::CapabilityUnavailable
                | Self::BackendDisconnected
                | Self::BackendTimeout
        )
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub fixture_id: String,
    pub mock: bool,
    pub target_id: String,
    pub target_lineage_id: String,
    pub target_kind: TargetKind,
    pub direction: Direction,
    pub mode: DeploymentMode,
    pub authority_kind: AuthorityKind,
    pub authority_scope: String,
    pub device_id: Option<String>,
    pub app_id: Option<String>,
    pub target_surface_id: Option<String>,
    pub session_id: String,
    /// Internal mock control-surface reference, distinct from the target scope's
    /// optional phone-surface identity.
    pub surface_id: String,
    pub actor_id: String,
    pub queue_namespace: String,
    pub ledger_namespace: String,
    pub pairing_id: Option<String>,
    pub peer_endpoint_owner: Option<String>,
    pub desktop_authority: Option<String>,
}

impl Fixture {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if !self.mock
            || self.fixture_id.is_empty()
            || self.target_id.is_empty()
            || self.target_lineage_id.is_empty()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.queue_namespace.is_empty()
            || self.ledger_namespace.is_empty()
            || self.authority_scope.is_empty()
            || self.session_id.is_empty()
            || self.surface_id.is_empty()
            || self.actor_id.is_empty()
            || self.mode != self.direction.default_mode()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        match self.direction {
            Direction::ConnectedPhone => {
                if self.device_id.as_deref().unwrap_or_default().is_empty()
                    || self.app_id.is_some()
                    || self.target_surface_id.is_some()
                {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
            _ => {
                if self.device_id.is_some() || self.app_id.as_deref().unwrap_or_default().is_empty()
                {
                    return Err(ErrorCode::InvalidRequest);
                }
                if self.direction == Direction::LocalPhone {
                    if self
                        .target_surface_id
                        .as_deref()
                        .unwrap_or_default()
                        .is_empty()
                    {
                        return Err(ErrorCode::InvalidRequest);
                    }
                } else if self.target_surface_id.is_some() {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
        }
        let expected_target_and_authority = match self.direction {
            Direction::LocalDesktop => (TargetKind::DesktopApp, AuthorityKind::HostClaim),
            Direction::ConnectedPhone => (TargetKind::ConnectedPhone, AuthorityKind::HostClaim),
            Direction::LocalPhone => (TargetKind::PhoneAppSurface, AuthorityKind::PhoneResident),
            Direction::ConnectedComputer => (TargetKind::DesktopApp, AuthorityKind::ComputerDaemon),
        };
        if (self.target_kind, self.authority_kind) != expected_target_and_authority {
            return Err(ErrorCode::InvalidRequest);
        }
        match self.direction {
            Direction::ConnectedComputer => {
                if self.peer_endpoint_owner.as_deref() != Some("wp4b")
                    || self.desktop_authority.is_none()
                    || self.pairing_id.is_none()
                {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
            Direction::ConnectedPhone
                if self.pairing_id.is_none()
                    || self.peer_endpoint_owner.as_deref() != Some("wp4b") =>
            {
                return Err(ErrorCode::InvalidRequest);
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationRequest {
    pub operation_id: String,
    pub fixture_id: String,
    pub actor_id: String,
    pub idempotency_key: String,
    pub canonical_hash: String,
    pub action_kind: String,
    pub sensitive: bool,
    pub submitted_at: u64,
    pub deadline_ms: u64,
    pub expected_fence_epoch: u64,
    pub expected_surface_generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationResult {
    pub operation_id: String,
    pub state: OperationState,
    pub outcome: OperationOutcome,
    pub was_dispatched: WasDispatched,
    pub lease_invalidated: bool,
    pub error: Option<ErrorCode>,
    pub accepted_at: u64,
    pub dispatched_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub reconciled_at: Option<u64>,
    pub effect_confirmation: EffectConfirmation,
    pub delivery_disposition: DeliveryDisposition,
    pub held_input_cleanup: HeldInputCleanup,
}

impl OperationResult {
    pub fn historical_valid(&self) -> bool {
        result_table::historical_valid(self.state, self.outcome, self.was_dispatched)
    }
}
