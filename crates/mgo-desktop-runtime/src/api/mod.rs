//! Daemon-local desktop API (Direction A).
//!
//! This is the AI-Harness reachability surface for the **desktop** direction.
//! It is deliberately separate from the phone API in `mgo-daemon::phone_api`:
//!
//! * a separate listener (`MGO_DESKTOP_API_ADDR` on the client side);
//! * a separate request envelope and `op` namespace;
//! * a separate tool-name namespace (`mgo_desktop_*`);
//! * the same single [`crate::desktop_runtime::DesktopAuthorityRuntime`] that
//!   owns claim, session, lease, fence, idempotency, audit and takeover. The API
//!   layer never keeps a second copy of any of those.
//!
//! Desktop coordinates are correct on this direction. They are never valid on
//! the phone direction, and this API never falls back to a phone target.
//!
//! Human takeover is intentionally **not** granted here. The route exists only
//! so a caller receives an explicit, distinguishable refusal instead of an
//! unknown-op or malformed-request error.

pub mod canonical;
pub mod dispatch;
pub mod dto;
pub mod server;

#[cfg(test)]
mod tests;

use mgo_core::phase1::{
    audit::AuditRecord,
    error::ErrorCode,
    identity::{ClaimEpoch, FenceEpoch, LeaseId, MonotonicMillis, SessionGeneration},
    session::LeaseState,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::desktop_runtime::model::{DesktopAuthorityStatus, DesktopRecoveryReport};

pub use dispatch::DesktopApiDispatcher;
pub use dto::{
    DesktopActionWire, DesktopAiActorWire, DesktopApiRequest, DesktopAuthorityScopeWire,
    DesktopBindingWire, DesktopEvidenceKindWire, DesktopEvidenceReferenceWire,
    DesktopFenceTriggerWire, DesktopHarnessWire, DesktopTargetActionWire,
};
pub use server::DesktopApiServer;

/// Wire version of the daemon-local desktop API.
pub const DESKTOP_API_VERSION: &str = "1";

/// Maximum accepted request line, including the trailing newline.
pub const MAX_DESKTOP_API_REQUEST_BYTES: usize = 65_536;

/// Maximum accepted per-request timeout hint.
pub const MAX_DESKTOP_API_TIMEOUT_MS: u64 = 10_000;

/// Maximum number of authority audit records returned by one summary call.
pub const MAX_DESKTOP_AUDIT_SUMMARY_RECORDS: usize = 1_000;

/// Maximum number of API refusals retained by one server instance.
pub const MAX_DESKTOP_API_REFUSALS: usize = 256;

/// Stable control-direction label for every row this API can reach.
pub const DESKTOP_CONTROL_DIRECTION: &str = "local_desktop";

/// Limitations that every `capabilities`/`status` response states at runtime.
///
/// A harness must not infer desktop human takeover, durable persistence,
/// accessibility observation or screen capture from a successful `connect`.
pub const DESKTOP_LIMITATIONS: [&str; 5] = [
    "The desktop authority store is in-memory and non-durable; a daemon restart loses claim, lease, fence and idempotency state.",
    "No desktop human credential exists in Phase 1; human takeover is not available over this API.",
    "Accessibility-tree observation is not implemented; ui_reference actions are refused with unsupported_capability.",
    "Screen capture is not implemented; no frame or free-text content is persisted.",
    "Connected-computer (Direction D) authority is not reachable through this API.",
];

/// A closed desktop API error. Every variant has a stable `reason` string so a
/// harness can distinguish a policy refusal from a malformed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopApiError {
    /// The request line exceeded [`MAX_DESKTOP_API_REQUEST_BYTES`].
    Oversized { limit: usize, actual: usize },
    /// The body was not valid JSON for the closed request schema.
    Malformed,
    /// The body was valid JSON but a field or identifier was invalid.
    InvalidRequest,
    /// The wire version is not [`DESKTOP_API_VERSION`].
    VersionMismatch { actual: String },
    /// A known-but-unimplemented desktop action was requested.
    UnsupportedAction { action: &'static str },
    /// The caller attempted human takeover on a surface that grants no human
    /// identity. This is a policy refusal, not a malformed request.
    HumanIdentityNotAvailable,
    /// The caller attempted a fence trigger other than `emergency_fence`.
    FenceTriggerNotAvailable { trigger: &'static str },
    /// The authority runtime refused the operation.
    Runtime { code: ErrorCode },
    /// A host-owned route was dispatched without a bound host.
    HostRouteRequired,
}

impl DesktopApiError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Oversized { .. } | Self::Malformed | Self::InvalidRequest => {
                ErrorCode::InvalidRequest
            }
            Self::VersionMismatch { .. } => ErrorCode::ProtocolVersionMismatch,
            Self::UnsupportedAction { .. } => ErrorCode::UnsupportedCapability,
            Self::HumanIdentityNotAvailable => ErrorCode::HumanActionNotAuthorized,
            Self::FenceTriggerNotAvailable { .. } => ErrorCode::PermissionDenied,
            Self::Runtime { code } => *code,
            Self::HostRouteRequired => ErrorCode::InternalError,
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::Oversized { .. } => "desktop_request_too_large".to_string(),
            Self::Malformed => "desktop_request_malformed".to_string(),
            Self::InvalidRequest => "desktop_request_invalid".to_string(),
            Self::VersionMismatch { actual } => {
                format!("desktop_api_version_mismatch:{actual}")
            }
            Self::UnsupportedAction { action } => {
                format!("desktop_action_{action}_not_implemented")
            }
            Self::HumanIdentityNotAvailable => "desktop_human_takeover_not_available".to_string(),
            Self::FenceTriggerNotAvailable { trigger } => {
                format!("desktop_fence_trigger_{trigger}_not_available")
            }
            Self::Runtime { code } => format!("desktop_runtime_{}", code.as_str()),
            Self::HostRouteRequired => "desktop_route_requires_bound_host".to_string(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Oversized { limit, actual } => format!(
                "The desktop request is {actual} bytes; the limit is {limit} bytes."
            ),
            Self::Malformed => {
                "The request does not satisfy the closed desktop wire schema.".to_string()
            }
            Self::InvalidRequest => {
                "The desktop request contains an invalid field or identifier.".to_string()
            }
            Self::VersionMismatch { actual } => format!(
                "The desktop API version is {actual}; this daemon serves version {DESKTOP_API_VERSION}."
            ),
            Self::UnsupportedAction { action } => format!(
                "Desktop action '{action}' is not implemented on this surface; it was not dispatched."
            ),
            Self::HumanIdentityNotAvailable => "This surface does not grant human identity. Human takeover is an OS-level operation and is not available over the desktop API in Phase 1.".to_string(),
            Self::FenceTriggerNotAvailable { trigger } => format!(
                "Fence trigger '{trigger}' is not available over the desktop API; only 'emergency_fence' is accepted."
            ),
            Self::Runtime { code } => code.message().to_string(),
            Self::HostRouteRequired => {
                "This route is served by a bound desktop host, not by the authority dispatcher."
                    .to_string()
            }
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            Self::Runtime { code } => code.is_retryable(),
            _ => false,
        }
    }

    pub fn wire(&self) -> DesktopApiWireError {
        DesktopApiWireError {
            code: self.code().as_str().to_string(),
            retryable: self.retryable(),
            message: self.message(),
            reason: self.reason(),
        }
    }
}

impl From<mgo_core::phase1::error::ContractError> for DesktopApiError {
    fn from(error: mgo_core::phase1::error::ContractError) -> Self {
        Self::Runtime {
            code: ErrorCode::from(error),
        }
    }
}

impl From<crate::desktop_runtime::model::DesktopRuntimeError> for DesktopApiError {
    fn from(error: crate::desktop_runtime::model::DesktopRuntimeError) -> Self {
        Self::Runtime {
            code: error.error_code(),
        }
    }
}

/// Redacted wire error. It never carries request text, credentials, node text,
/// or action payload content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopApiWireError {
    pub code: String,
    pub retryable: bool,
    pub message: String,
    pub reason: String,
}

/// One JSON object per request, matching the phone API's stable reply shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopApiReply {
    pub api_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<DesktopApiWireError>,
}

impl DesktopApiReply {
    pub fn success(outcome: DesktopApiOutcome) -> Result<Self, DesktopApiError> {
        let value = serde_json::to_value(outcome).map_err(|_| DesktopApiError::InvalidRequest)?;
        Ok(Self {
            api_version: DESKTOP_API_VERSION.to_string(),
            outcome: Some(value),
            error: None,
        })
    }

    pub fn failure(error: &DesktopApiError) -> Self {
        Self {
            api_version: DESKTOP_API_VERSION.to_string(),
            outcome: None,
            error: Some(error.wire()),
        }
    }
}

/// A successful desktop API outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopApiOutcome {
    Connected {
        session_generation: SessionGeneration,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
    },
    Activated {
        session_generation: SessionGeneration,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
    },
    LeaseChanged {
        lease_id: LeaseId,
        state: LeaseState,
    },
    Submitted {
        disposition: DesktopSubmitDisposition,
        record: Box<mgo_core::phase1::idempotency::IdempotencyRecord>,
    },
    Heartbeat {
        expires_at: MonotonicMillis,
    },
    Fenced {
        previous_fence_epoch: FenceEpoch,
        fence_epoch: FenceEpoch,
    },
    Released {
        fence_epoch: FenceEpoch,
    },
    Recovered {
        report: DesktopRecoveryReport,
    },
    AuditSummary {
        records: Vec<AuditRecord>,
        /// API-layer refusals (for example a refused human-claim fence). These
        /// are daemon-local observability records, not authority audit events.
        refusals: Vec<DesktopRefusalRecord>,
        truncated: bool,
    },
    Status {
        authority_status: DesktopAuthorityStatus,
        host: DesktopHostSummary,
    },
    Capabilities {
        host: DesktopHostDescription,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopSubmitDisposition {
    Dispatched,
    DuplicateInProgress,
    DuplicateTerminal,
}

/// One API refusal. It intentionally has no actor identity, action text, or
/// credential field: the refusal is recorded so an operator can see that a
/// policy-gated attempt happened, without turning the API into a second audit
/// ledger or retaining sensitive input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRefusalRecord {
    pub route: String,
    pub request_id: String,
    pub correlation_id: String,
    pub reason: String,
    pub recorded_at_ms: u64,
}

/// Compact host identity used by `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopHostSummary {
    pub platform: String,
    pub mode: String,
    pub control_direction: String,
    pub api_version: String,
    pub store: String,
    pub store_durable: bool,
    pub human_takeover_over_api: bool,
}

/// Full host description used by `capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopHostDescription {
    pub platform: String,
    pub mode: String,
    pub control_direction: String,
    pub api_version: String,
    pub store: String,
    pub store_durable: bool,
    pub human_takeover_over_api: bool,
    pub capabilities: Vec<DesktopCapabilityRow>,
    pub limitations: Vec<String>,
}

impl DesktopHostDescription {
    pub fn summary(&self) -> DesktopHostSummary {
        DesktopHostSummary {
            platform: self.platform.clone(),
            mode: self.mode.clone(),
            control_direction: self.control_direction.clone(),
            api_version: self.api_version.clone(),
            store: self.store.clone(),
            store_durable: self.store_durable,
            human_takeover_over_api: self.human_takeover_over_api,
        }
    }
}

/// One serializable capability row. It is derived from the host's authoritative
/// matrix; this type does not invent a status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopCapabilityRow {
    pub platform: String,
    pub capability: String,
    pub status: String,
    pub required_permissions: Vec<String>,
    pub display_servers: Vec<String>,
    pub fails_closed: bool,
    pub note: String,
}
