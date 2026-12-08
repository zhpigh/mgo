//! Additive, explicitly versioned daemon-local phone control API.
//!
//! The bridge owns no claim, session, lease, fence, idempotency, audit, or human
//! authority state. It converts closed wire DTOs into frozen WP1 values and
//! delegates every mutation to the existing WP3 [`SessionRuntime`]. The legacy
//! protocol and daemon CLI/MCP routes are intentionally unchanged; this module
//! does not install a transport or claim production endpoint exposure.

pub mod dto;
#[cfg(test)]
mod platform_tests;
#[cfg(test)]
mod tests;

use std::{fmt, sync::Arc};

use mgo_core::phase1::{
    action::ActionValidationError,
    error::{ContractError, ErrorCode, ProtocolError},
    human::{EmergencyFenceDecision, HumanActionGrant, HumanTakeoverDecision},
    identity::{GrantId, MonotonicMillis, OperationId, TimestampMs},
    result::OperationResult,
    session::{DeviceSession, DeviceSessionState},
};
use serde::Serialize;

use crate::host_runtime::{
    audit::{AuditSink, FenceJournal},
    claim::ClaimLedgerStorage,
    runtime::{AdmissionOutcome, SessionRuntime},
};

pub use dto::PhoneApiRequest;

/// General phone control wire version. Version 1 remains the closed eight-route
/// surface; version 2 adds the `launch_app` AI action. A v1 request cannot
/// submit this action, and no old consumer is silently upgraded.
pub const PHONE_API_VERSION_1: &str = "1";
pub const PHONE_API_VERSION_2: &str = "2";
pub const PHONE_API_VERSION: &str = PHONE_API_VERSION_2;
pub const MAX_PHONE_API_REQUEST_BYTES: usize = 65_536;
pub const MAX_PHONE_API_TIMEOUT_MS: u64 = 10_000;
pub const MAX_HUMAN_CREDENTIAL_TTL_MS: u64 = 300_000;
/// Maximum horizon for caller-supplied absolute wall-clock values that remain
/// relevant to an admitted request. Historical evidence may be older, but may
/// not be dated in the future.
pub const MAX_PHONE_API_ABSOLUTE_TIME_AHEAD_MS: u64 = MAX_HUMAN_CREDENTIAL_TTL_MS;

/// Daemon-owned clock values. They are never accepted from the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneApiContext {
    pub now: MonotonicMillis,
    pub at: TimestampMs,
}

/// Stable, redacted bridge error. Malformed input details are deliberately not
/// retained because they could contain credential proof or action text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneApiError {
    Malformed,
    Oversized {
        limit: usize,
        actual: usize,
    },
    InvalidRequest,
    /// A new route/field was addressed through an older wire version.
    UnsupportedVersion,
    Protocol(ProtocolError),
}

impl PhoneApiError {
    pub const fn invalid() -> Self {
        Self::InvalidRequest
    }

    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Malformed | Self::Oversized { .. } | Self::InvalidRequest => {
                ErrorCode::InvalidRequest
            }
            Self::UnsupportedVersion => ErrorCode::ProtocolVersionMismatch,
            Self::Protocol(error) => error.code,
        }
    }
}

impl fmt::Display for PhoneApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => formatter.write_str("malformed phone API request"),
            Self::Oversized { limit, actual } => {
                write!(
                    formatter,
                    "phone API request is {actual} bytes; limit is {limit}"
                )
            }
            Self::InvalidRequest => formatter.write_str("invalid phone API request"),
            Self::UnsupportedVersion => {
                formatter.write_str("the operation requires a newer phone API version")
            }
            Self::Protocol(error) => fmt::Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for PhoneApiError {}

impl From<serde_json::Error> for PhoneApiError {
    fn from(_: serde_json::Error) -> Self {
        Self::Malformed
    }
}

impl From<ContractError> for PhoneApiError {
    fn from(error: ContractError) -> Self {
        Self::Protocol(ProtocolError::new(error.into()))
    }
}

impl From<ErrorCode> for PhoneApiError {
    fn from(code: ErrorCode) -> Self {
        Self::Protocol(ProtocolError::new(code))
    }
}

impl From<ProtocolError> for PhoneApiError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

impl From<ActionValidationError> for PhoneApiError {
    fn from(error: ActionValidationError) -> Self {
        Self::Protocol(ProtocolError::from(error))
    }
}

/// The admission outcome of an AI submission.
///
/// The terminal duplicate carries the frozen operation result and is boxed so
/// the enum's inline size stays bounded. `Box<T>` is transparent for serde, so
/// the response bytes are unchanged.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "admission", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneApiAdmission {
    Admitted { operation_id: OperationId },
    DuplicateInProgress { operation_id: OperationId },
    DuplicateTerminal { result: Box<OperationResult> },
}

/// Read-only response values. Frozen result/session/grant types are reused here
/// because responses never cross back into an authority decision as wire input.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneApiOutcome {
    ClaimOpened { session: DeviceSession },
    AiAdmission { admission: PhoneApiAdmission },
    Dispatched { result: Option<OperationResult> },
    HumanTakeover { decision: HumanTakeoverDecision },
    HumanAction { result: OperationResult },
    HumanGrantReleased { grant: HumanActionGrant },
    EmergencyFence { decision: EmergencyFenceDecision },
    Recovered,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhoneApiResponse {
    pub api_version: &'static str,
    pub outcome: PhoneApiOutcome,
}

/// Thin dispatcher over the one authoritative runtime instance.
///
/// `S`, `A`, and `J` are the existing claim ledger, audit sink, and fence
/// journal implementations. The dispatcher stores no independent authority
/// state and accepts no caller-supplied verification assertion.
pub struct PhoneApiDispatcher<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> {
    runtime: Arc<SessionRuntime<S, A, J>>,
}

impl<S: ClaimLedgerStorage, A: AuditSink, J: FenceJournal> PhoneApiDispatcher<S, A, J> {
    pub fn new(runtime: Arc<SessionRuntime<S, A, J>>) -> Self {
        Self { runtime }
    }

    pub fn decode_request(&self, bytes: &[u8]) -> Result<PhoneApiRequest, PhoneApiError> {
        if bytes.len() > MAX_PHONE_API_REQUEST_BYTES {
            return Err(PhoneApiError::Oversized {
                limit: MAX_PHONE_API_REQUEST_BYTES,
                actual: bytes.len(),
            });
        }
        let request = serde_json::from_slice::<PhoneApiRequest>(bytes)?;
        request.validate_version()?;
        Ok(request)
    }

    pub fn dispatch_json(
        &self,
        bytes: &[u8],
        context: PhoneApiContext,
    ) -> Result<PhoneApiResponse, PhoneApiError> {
        let request = self.decode_request(bytes)?;
        self.dispatch(request, context)
    }

    pub fn dispatch(
        &self,
        request: PhoneApiRequest,
        context: PhoneApiContext,
    ) -> Result<PhoneApiResponse, PhoneApiError> {
        request.validate_version()?;
        let version = if request.api_version() == PHONE_API_VERSION_1 {
            PHONE_API_VERSION_1
        } else {
            PHONE_API_VERSION_2
        };
        let outcome = match request {
            PhoneApiRequest::ClaimOpen { request, .. } => {
                let (claim, generation, capability_revision) =
                    request.into_parts(context.now, context.at)?;
                if self.runtime.authority_scope().device_id.as_ref() != Some(&claim.device_id) {
                    return Err(PhoneApiError::invalid());
                }
                let session = self.runtime.open_claimed_session(
                    claim,
                    generation,
                    capability_revision,
                    context.at,
                )?;
                PhoneApiOutcome::ClaimOpened { session }
            }
            PhoneApiRequest::SubmitAi { request, .. } => {
                let envelope = (*request).into_envelope(context.now, context.at)?;
                if &envelope.authority_scope != self.runtime.authority_scope() {
                    return Err(PhoneApiError::invalid());
                }
                // The wire cannot substitute the bound device identity. This is
                // the same rule claim_open applies, so a foreign device is
                // malformed input rather than a stale claim.
                if self.runtime.authority_scope().device_id.as_ref() != Some(&envelope.device_id) {
                    return Err(PhoneApiError::invalid());
                }
                // A fenced session cannot accept AI work. The frozen validator
                // reports that state as StaleSession, but a request carrying a
                // pre-fence fence epoch is stale-fenced work; classify that
                // precise failure without preempting an active human grant.
                let pre_fence_epoch = self.runtime.session().is_some_and(|session| {
                    session.state == DeviceSessionState::Fenced
                        && envelope.fence_epoch != session.fence_epoch
                });
                if pre_fence_epoch {
                    return Err(PhoneApiError::from(ProtocolError::new(
                        ErrorCode::StaleFence,
                    )));
                }
                let admission = self.runtime.submit_ai(envelope, context.now, context.at)?;
                let admission = match admission {
                    AdmissionOutcome::Admitted { operation_id } => {
                        PhoneApiAdmission::Admitted { operation_id }
                    }
                    AdmissionOutcome::DuplicateInProgress { operation_id } => {
                        PhoneApiAdmission::DuplicateInProgress { operation_id }
                    }
                    AdmissionOutcome::DuplicateTerminal { result } => {
                        PhoneApiAdmission::DuplicateTerminal { result }
                    }
                };
                PhoneApiOutcome::AiAdmission { admission }
            }
            PhoneApiRequest::DispatchNext { .. } => {
                let result = self.runtime.dispatch_next(context.now, context.at)?;
                PhoneApiOutcome::Dispatched { result }
            }
            PhoneApiRequest::HumanTakeover { request, .. } => {
                let decision = self
                    .runtime
                    .human_takeover((*request).into_domain(context.at)?, context.now);
                PhoneApiOutcome::HumanTakeover { decision }
            }
            PhoneApiRequest::SubmitHuman { request, .. } => {
                if matches!(request.action, dto::ActionPayloadWire::LaunchApp { .. }) {
                    return Err(ErrorCode::UnsupportedCapability.into());
                }
                let session = self
                    .runtime
                    .session()
                    .ok_or(ProtocolError::new(ErrorCode::StaleSession))?;
                let grant_id: GrantId = request
                    .grant_id
                    .clone()
                    .parse()
                    .map_err(PhoneApiError::from)?;
                let grant = self
                    .runtime
                    .human_grant(&grant_id)
                    .ok_or(ProtocolError::new(ErrorCode::HumanActionNotAuthorized))?;
                let submission = request.into_submission(&grant, &session, context.at)?;
                let result = self
                    .runtime
                    .submit_human(submission, context.at, context.now)?;
                PhoneApiOutcome::HumanAction { result }
            }
            PhoneApiRequest::ReleaseHumanGrant { request, .. } => {
                let grant_id: GrantId = request
                    .grant_id
                    .clone()
                    .parse()
                    .map_err(PhoneApiError::from)?;
                let grant = self.runtime.release_human_grant(&grant_id, context.at)?;
                PhoneApiOutcome::HumanGrantReleased { grant }
            }
            PhoneApiRequest::EmergencyFence { request, .. } => {
                let decision = self
                    .runtime
                    .emergency_fence(request.into_domain(context.at)?, context.now);
                PhoneApiOutcome::EmergencyFence { decision }
            }
            PhoneApiRequest::Recover { .. } => {
                self.runtime
                    .recover_after_restart(context.at, context.now)?;
                PhoneApiOutcome::Recovered
            }
        };
        Ok(PhoneApiResponse {
            api_version: version,
            outcome,
        })
    }
}

impl PhoneApiRequest {
    pub fn validate_version(&self) -> Result<(), PhoneApiError> {
        let launch = match self {
            Self::SubmitAi { request, .. } => {
                matches!(request.action, dto::ActionPayloadWire::LaunchApp { .. })
            }
            Self::SubmitHuman { request, .. } => {
                matches!(request.action, dto::ActionPayloadWire::LaunchApp { .. })
            }
            _ => false,
        };
        match self.api_version() {
            PHONE_API_VERSION_1 if launch => Err(PhoneApiError::UnsupportedVersion),
            PHONE_API_VERSION_1 | PHONE_API_VERSION_2 => Ok(()),
            _ => Err(PhoneApiError::invalid()),
        }
    }
}
