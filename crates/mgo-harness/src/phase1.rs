//! Additive Phase 1 mapping layer for MCP, CLI, skills, and scripts.
//!
//! Phone-control calls reuse the daemon's closed
//! [`mgo_daemon::phone_api::PhoneApiRequest`] DTOs and the eight existing phone
//! API routes only. This module owns no claim, session, lease, fence,
//! idempotency, audit, or human-authority state.
//!
//! Phase 1 serves no WP1 protocol endpoint. The five WP1 commands validate the
//! frozen request shape and [`ProtocolVersion`] locally, then fail closed with
//! an `unsupported_capability` error and the specific
//! [`NO_WP1_ENDPOINT_DETAIL`] reason. They never open a socket and never report
//! a generic backend disconnect.
//!
//! The daemon's `--backend phone` listener is loopback-only and deterministic.
//! [`TcpTransport`] is still a *non-production*, unauthenticated, client-side
//! JSON-lines framing adapter: the listener ships, but caller authentication
//! and a persistent authority store do not. A future production transport must
//! implement [`CommonClient`] without moving any authority out of the daemon's
//! `SessionRuntime`.

use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    process,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mgo_core::phase1::{
    error::ErrorCode,
    identity::{CorrelationId, RequestId},
    version::ProtocolVersion,
};
use mgo_protocol::phase1::{ClientRequest, ProtocolEnvelope, ServerResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AdapterError, CommonClient, DeliveryDisposition, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    MAX_WAIT,
};

/// Version of the daemon-local phone API. This is independent of the WP1
/// protocol semantic version (`1.0`).
pub const PHONE_API_VERSION: &str = "2";
/// The daemon's frozen phone-request byte limit.
pub const MAX_PHONE_API_REQUEST_BYTES: usize = 65_536;
/// The daemon's frozen per-phone-call timeout limit.
pub const MAX_PHONE_API_TIMEOUT_MS: u64 = 10_000;
/// Conservative default for a single Phase 1 call.
pub const DEFAULT_PHONE_API_TIMEOUT_MS: u64 = 3_000;
/// Legacy mock identity. It is rejected at this boundary before any I/O.
pub const LEGACY_LOCAL_DEVICE_ID: &str = "local";

/// Whether Phase 1 ships a WP1 protocol endpoint. It does not: the daemon phone
/// API serves only the eight closed phone routes. The five WP1 tools therefore
/// fail closed locally with [`NO_WP1_ENDPOINT_DETAIL`] and an
/// `unsupported_capability` code, never a generic backend disconnect.
pub const WP1_ENDPOINT_SERVED: bool = false;
/// The specific, honest reason every WP1 tool reports.
pub const NO_WP1_ENDPOINT_DETAIL: &str = "no WP1 endpoint is served: the daemon phone API serves only the eight closed phone routes (claim-open, submit-ai, dispatch-next, human-takeover, submit-human, release-human-grant, emergency-fence, recover); no negotiate/discover/session/observe-ui-tree/audit-summary endpoint exists";

/// Stable surface inventory. Keep this list in sync with the MCP tool schemas
/// and the CLI command parser; the capability tool reports it to callers.
pub const SURFACE_TOOLS: [&str; 14] = [
    "mgo_phase1_negotiate",
    "mgo_phase1_discover",
    "mgo_phase1_session",
    "mgo_phase1_observe_ui_tree",
    "mgo_phase1_audit_summary",
    "mgo_phase1_claim_open",
    "mgo_phase1_submit_ai",
    "mgo_phase1_dispatch_next",
    "mgo_phase1_human_takeover",
    "mgo_phase1_submit_human",
    "mgo_phase1_release_human_grant",
    "mgo_phase1_emergency_fence",
    "mgo_phase1_recover",
    "mgo_phase1_capabilities",
];

/// The only daemon phone API routes this surface may invoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneApiRoute {
    ClaimOpen,
    SubmitAi,
    DispatchNext,
    HumanTakeover,
    SubmitHuman,
    ReleaseHumanGrant,
    EmergencyFence,
    Recover,
}

impl PhoneApiRoute {
    pub const ALL: [Self; 8] = [
        Self::ClaimOpen,
        Self::SubmitAi,
        Self::DispatchNext,
        Self::HumanTakeover,
        Self::SubmitHuman,
        Self::ReleaseHumanGrant,
        Self::EmergencyFence,
        Self::Recover,
    ];

    /// Exact `op` tag from the frozen daemon DTO.
    pub const fn op(self) -> &'static str {
        match self {
            Self::ClaimOpen => "claim_open",
            Self::SubmitAi => "submit_ai",
            Self::DispatchNext => "dispatch_next",
            Self::HumanTakeover => "human_takeover",
            Self::SubmitHuman => "submit_human",
            Self::ReleaseHumanGrant => "release_human_grant",
            Self::EmergencyFence => "emergency_fence",
            Self::Recover => "recover",
        }
    }

    /// Kebab-case name used by the CLI and stable result envelope.
    pub const fn surface_name(self) -> &'static str {
        match self {
            Self::ClaimOpen => "claim-open",
            Self::SubmitAi => "submit-ai",
            Self::DispatchNext => "dispatch-next",
            Self::HumanTakeover => "human-takeover",
            Self::SubmitHuman => "submit-human",
            Self::ReleaseHumanGrant => "release-human-grant",
            Self::EmergencyFence => "emergency-fence",
            Self::Recover => "recover",
        }
    }

    const fn outcome_tag(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::ClaimOpen => ("claim_opened", Some("session")),
            Self::SubmitAi => ("ai_admission", Some("admission")),
            Self::DispatchNext => ("dispatched", Some("result")),
            Self::HumanTakeover => ("human_takeover", Some("decision")),
            Self::SubmitHuman => ("human_action", Some("result")),
            Self::ReleaseHumanGrant => ("human_grant_released", Some("grant")),
            Self::EmergencyFence => ("emergency_fence", Some("decision")),
            Self::Recover => ("recovered", None),
        }
    }
}

/// Commands shared by the MCP and CLI surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase1Command {
    Negotiate,
    Discover,
    Session,
    ObserveUiTree,
    AuditSummary,
    Phone(PhoneApiRoute),
    Capabilities,
}

impl Phase1Command {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "negotiate" => Self::Negotiate,
            "discover" => Self::Discover,
            "session" => Self::Session,
            "observe-ui-tree" => Self::ObserveUiTree,
            "audit-summary" => Self::AuditSummary,
            "claim-open" => Self::Phone(PhoneApiRoute::ClaimOpen),
            "submit-ai" => Self::Phone(PhoneApiRoute::SubmitAi),
            "dispatch-next" => Self::Phone(PhoneApiRoute::DispatchNext),
            "human-takeover" => Self::Phone(PhoneApiRoute::HumanTakeover),
            "submit-human" => Self::Phone(PhoneApiRoute::SubmitHuman),
            "release-human-grant" => Self::Phone(PhoneApiRoute::ReleaseHumanGrant),
            "emergency-fence" => Self::Phone(PhoneApiRoute::EmergencyFence),
            "recover" => Self::Phone(PhoneApiRoute::Recover),
            "capabilities" => Self::Capabilities,
            _ => return None,
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Negotiate => "negotiate",
            Self::Discover => "discover",
            Self::Session => "session",
            Self::ObserveUiTree => "observe-ui-tree",
            Self::AuditSummary => "audit-summary",
            Self::Phone(route) => route.surface_name(),
            Self::Capabilities => "capabilities",
        }
    }

    pub const fn is_phone(self) -> bool {
        matches!(self, Self::Phone(_))
    }

    /// True for the five WP1 commands (`negotiate`, `discover`, `session`,
    /// `observe-ui-tree`, `audit-summary`).
    ///
    /// Phase 1 serves no WP1 endpoint. These commands must fail closed with a
    /// specific reason instead of a generic transport disconnect, so `execute`
    /// handles them locally and never opens a socket.
    pub const fn is_wp1(self) -> bool {
        self.wp1_op().is_some()
    }

    /// Version reported in the stable result envelope.
    pub const fn api_version(self) -> &'static str {
        if self.is_phone() {
            PHONE_API_VERSION
        } else {
            "1.0"
        }
    }

    const fn wp1_op(self) -> Option<&'static str> {
        match self {
            Self::Negotiate => Some("negotiate"),
            Self::Discover => Some("discover_targets"),
            Self::Session => Some("get_session"),
            Self::ObserveUiTree => Some("snapshot_ui_tree"),
            Self::AuditSummary => Some("get_audit_summary"),
            Self::Phone(_) | Self::Capabilities => None,
        }
    }
}

/// Closed reply envelope returned by the daemon phone API listener.
///
/// The daemon ships the loopback listener (`mgo_daemon::phone_api_server::serve`)
/// and encodes each [`mgo_daemon::phone_api::PhoneApiResponse`] as one
/// JSON-lines line via its `success_reply`/`error_reply` encoders. This type
/// mirrors that wire encoding for harness-side decoding.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneApiReply {
    pub api_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PhoneApiWireError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneApiWireError {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Stable, redacted error embedded in every Phase 1 surface result.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Phase1Error {
    pub code: ErrorCode,
    pub retryable: bool,
    pub message: String,
    /// Only static, non-secret surface diagnostics are allowed here. Never put
    /// request bodies, credentials, action text, or platform diagnostics here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One stable JSON shape for every CLI command and MCP tool result.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Phase1Result {
    pub surface: String,
    pub command: String,
    pub api_version: String,
    pub request_id: String,
    pub correlation_id: String,
    pub delivery: DeliveryDisposition,
    pub outcome: Option<Value>,
    pub error: Option<Phase1Error>,
    /// Present exactly when delivery is uncertain. It is an instruction to
    /// reconcile, never permission to resend blindly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation_hint: Option<String>,
}

impl Phase1Result {
    fn success(
        surface: &str,
        command: &str,
        request_id: &RequestId,
        correlation_id: &CorrelationId,
        api_version: &str,
        outcome: Value,
    ) -> Self {
        Self {
            surface: surface.into(),
            command: command.into(),
            api_version: api_version.into(),
            request_id: request_id.as_str().into(),
            correlation_id: correlation_id.as_str().into(),
            delivery: DeliveryDisposition::ResponseReceived,
            outcome: Some(outcome),
            error: None,
            reconciliation_hint: None,
        }
    }

    /// Build a failure without dropping request/correlation identity.
    pub fn failure(
        surface: &str,
        command: &str,
        request_id: &RequestId,
        correlation_id: &CorrelationId,
        api_version: &str,
        error: AdapterError,
        detail: Option<&str>,
    ) -> Self {
        let reconciliation_hint = if error.delivery == DeliveryDisposition::Unknown {
            Some(
                "Outcome is unknown. Do not retry blindly; reconcile by idempotency key or operation id and read the audit summary before issuing a new request."
                    .into(),
            )
        } else {
            None
        };
        Self {
            surface: surface.into(),
            command: command.into(),
            api_version: api_version.into(),
            request_id: request_id.as_str().into(),
            correlation_id: correlation_id.as_str().into(),
            delivery: error.delivery,
            outcome: None,
            error: Some(Phase1Error {
                code: error.code,
                retryable: error.retryable,
                message: error.code.message().into(),
                detail: detail.map(str::to_string),
            }),
            reconciliation_hint,
        }
    }

    /// Exit code uses the existing `mgo-harness` error map. Unknown delivery is
    /// always a failure (`1`), even when the underlying code is retryable.
    pub fn exit_code(&self) -> u8 {
        match &self.error {
            None => 0,
            Some(error) if self.delivery == DeliveryDisposition::Unknown => 1,
            Some(error) => crate::exit_code_for(error.code),
        }
    }
}

/// Generate an opaque, non-secret request identity. No authority is implied.
pub fn new_request_id() -> RequestId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    RequestId::new(format!("req-{}-{nanos}-{counter}", process::id()))
        .expect("generated request id satisfies the opaque-id contract")
}

/// Resolve optional caller identities, defaulting correlation to request id.
pub fn resolve_identity(
    request_id: Option<&str>,
    correlation_id: Option<&str>,
) -> Result<(RequestId, CorrelationId), AdapterError> {
    let request_id = match request_id {
        Some(value) => RequestId::new(value).map_err(|_| invalid_not_sent())?,
        None => new_request_id(),
    };
    let correlation_id = match correlation_id {
        Some(value) => CorrelationId::new(value).map_err(|_| invalid_not_sent())?,
        None => CorrelationId::new(request_id.as_str()).map_err(|_| invalid_not_sent())?,
    };
    Ok((request_id, correlation_id))
}

/// Transport metadata that a caller may attach to a surface request.
///
/// The three keys are removed from the caller's argument object before the
/// arguments are mapped onto a frozen DTO, so a DTO can never carry a second
/// identity or a caller clock. The MCP surface uses the `mgo_`-prefixed key
/// names so that metadata can never collide with a DTO field such as the
/// `submit_ai` request's own `request_id`, `correlation_id`, or `timeout_ms`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceMetadata {
    pub request_id: Option<String>,
    pub correlation_id: Option<String>,
    pub timeout_ms: Option<u64>,
}

/// Argument keys reserved for surface metadata by the MCP surface.
pub const METADATA_KEYS: [&str; 3] = ["mgo_request_id", "mgo_correlation_id", "mgo_timeout_ms"];

/// Remove and validate the prefixed transport metadata keys from a caller
/// argument object. Unknown keys are left in place and are rejected later by
/// the frozen DTO validation.
pub fn take_prefixed_metadata(input: &mut Value) -> Result<SurfaceMetadata, AdapterError> {
    let object = input.as_object_mut().ok_or_else(invalid_not_sent)?;
    let request_id = take_optional_string(object, "mgo_request_id")?;
    let correlation_id = take_optional_string(object, "mgo_correlation_id")?;
    let timeout_ms = match object.remove("mgo_timeout_ms") {
        Some(Value::Number(number)) => Some(number.as_u64().ok_or_else(invalid_not_sent)?),
        Some(_) => return Err(invalid_not_sent()),
        None => None,
    };
    Ok(SurfaceMetadata {
        request_id,
        correlation_id,
        timeout_ms,
    })
}

fn take_optional_string(
    object: &mut serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, AdapterError> {
    match object.remove(key) {
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(invalid_not_sent()),
        None => Ok(None),
    }
}

/// Map a caller's named arguments onto the closed wire input shape.
///
/// Named arguments are the frozen DTO fields, plus the version field:
/// * WP1: `{"version":{"major":1,"minor":0}, ...dto fields}`
/// * phone: `{"api_version":"2", ...dto fields}`
/// * capabilities: `{}`
///
/// The mapping is closed: `get_session` accepts exactly one DTO field, and
/// every other WP1 command carries its DTO under the frozen `request` key.
pub fn normalize_named_input(command: Phase1Command, named: &Value) -> Result<Value, AdapterError> {
    let object = named.as_object().ok_or_else(invalid_not_sent)?;
    if command == Phase1Command::Capabilities {
        if !object.is_empty() {
            return Err(invalid_not_sent());
        }
        return Ok(json!({}));
    }
    if command.is_phone() {
        let api_version = object
            .get("api_version")
            .and_then(Value::as_str)
            .ok_or_else(invalid_not_sent)?;
        let mut request = object.clone();
        request.remove("api_version");
        return Ok(json!({"api_version": api_version, "request": request}));
    }
    let version = object
        .get("version")
        .cloned()
        .ok_or_else(invalid_not_sent)?;
    let mut fields = object.clone();
    fields.remove("version");
    let params = match command {
        Phase1Command::Session => {
            if fields.len() != 1 || !fields.contains_key("device_id") {
                return Err(invalid_not_sent());
            }
            Value::Object(fields)
        }
        _ => json!({"request": fields}),
    };
    Ok(json!({"version": version, "params": params}))
}

/// A caller request after the surface metadata has been separated from the
/// DTO arguments and the DTO arguments have been mapped onto the closed wire
/// shape.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedRequest {
    pub metadata: SurfaceMetadata,
    pub input: Value,
}

/// Prepare one caller request.
///
/// The `submit_ai` DTO carries its own `request_id` and `correlation_id`. When
/// the caller does not supply surface metadata, the surface adopts the DTO's
/// identity so that exactly one identity exists per call. When the caller
/// supplies metadata that disagrees with the DTO, the request is rejected
/// before any I/O.
pub fn prepare_with_metadata(
    command: Phase1Command,
    named: &Value,
    metadata: SurfaceMetadata,
) -> Result<PreparedRequest, AdapterError> {
    let object = named.as_object().ok_or_else(invalid_not_sent)?;
    let fields = object.clone();
    let mut metadata = metadata;
    if command.is_phone() {
        merge_identity(
            &mut metadata.request_id,
            fields.get("request_id").and_then(Value::as_str),
        )?;
        merge_identity(
            &mut metadata.correlation_id,
            fields.get("correlation_id").and_then(Value::as_str),
        )?;
    }
    let input = normalize_named_input(command, &Value::Object(fields))?;
    Ok(PreparedRequest { metadata, input })
}

/// Adopt the DTO's own identity when the caller did not supply one, and reject
/// a disagreement between the caller's identity and the DTO's identity.
fn merge_identity(slot: &mut Option<String>, dto_value: Option<&str>) -> Result<(), AdapterError> {
    let Some(dto_value) = dto_value else {
        return Ok(());
    };
    match (*slot).clone() {
        Some(provided) => {
            if provided != dto_value {
                return Err(invalid_not_sent());
            }
        }
        None => {
            *slot = Some(dto_value.to_string());
        }
    }
    Ok(())
}

/// Build a failure envelope before a request reaches the shared execute path.
/// Valid caller-supplied request/correlation ids are preserved in the result;
/// malformed caller ids are replaced by a generated identity so the result
/// still always contains a request id.
pub fn standalone_failure(
    command: Phase1Command,
    request_id: Option<&str>,
    correlation_id: Option<&str>,
    error: AdapterError,
    detail: Option<&str>,
    surface: &str,
) -> Phase1Result {
    let (request_id, correlation_id) =
        resolve_identity(request_id, correlation_id).unwrap_or_else(|_| {
            let request_id = new_request_id();
            let correlation_id =
                CorrelationId::new(request_id.as_str()).expect("generated correlation id");
            (request_id, correlation_id)
        });
    Phase1Result::failure(
        surface,
        command.name(),
        &request_id,
        &correlation_id,
        command.api_version(),
        error,
        detail,
    )
}

/// Execute one caller request end to end.
///
/// This is the single entry point used by both the MCP tool surface and the
/// CLI, so both surfaces share the same identity rules, version rules, timeout
/// bounds, delivery semantics, and error map.
pub fn execute_surface<C: CommonClient>(
    client: &C,
    command: Phase1Command,
    named: &Value,
    metadata: SurfaceMetadata,
    default_timeout: Duration,
    surface: &str,
) -> Phase1Result {
    let fallback_request_id = metadata.request_id.clone();
    let fallback_correlation_id = metadata.correlation_id.clone();
    let prepared = match prepare_with_metadata(command, named, metadata) {
        Ok(prepared) => prepared,
        Err(error) => {
            return standalone_failure(
                command,
                fallback_request_id.as_deref(),
                fallback_correlation_id.as_deref(),
                error,
                None,
                surface,
            );
        }
    };
    let (request_id, correlation_id) = match resolve_identity(
        prepared.metadata.request_id.as_deref(),
        prepared.metadata.correlation_id.as_deref(),
    ) {
        Ok(pair) => pair,
        Err(error) => {
            return standalone_failure(
                command,
                fallback_request_id.as_deref(),
                fallback_correlation_id.as_deref(),
                error,
                None,
                surface,
            );
        }
    };
    let timeout = prepared
        .metadata
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(default_timeout);
    execute(
        client,
        command,
        &prepared.input,
        &request_id,
        &correlation_id,
        timeout,
        surface,
    )
}

/// Execute one command through the shared adapter path.
///
/// `input` is exactly one of:
/// * WP1: `{"version":{"major":1,"minor":0},"params":{...}}`
/// * phone: `{"api_version":"2","request":{...}}`
/// * capabilities: `{}` (local inventory; no I/O)
///
/// Surface-level request/correlation ids and timeout are passed separately so
/// the closed input shapes cannot smuggle a second identity or daemon clock.
/// `client` must be configured by its caller with the same `timeout`.
pub fn execute<C: CommonClient>(
    client: &C,
    command: Phase1Command,
    input: &Value,
    request_id: &RequestId,
    correlation_id: &CorrelationId,
    timeout: Duration,
    surface: &str,
) -> Phase1Result {
    let command_name = command.name();
    let api_version = command.api_version();

    if timeout.is_zero() || timeout > MAX_WAIT {
        return Phase1Result::failure(
            surface,
            command_name,
            request_id,
            correlation_id,
            api_version,
            AdapterError {
                code: ErrorCode::InvalidRequest,
                retryable: false,
                delivery: DeliveryDisposition::NotSent,
            },
            Some("timeout_ms must be between 1 and 30000"),
        );
    }

    if command == Phase1Command::Capabilities {
        return Phase1Result::success(
            surface,
            command_name,
            request_id,
            correlation_id,
            api_version,
            surface_capabilities(),
        );
    }

    if command.is_wp1() {
        // Phase 1 serves no WP1 endpoint. Validate the frozen envelope shape and
        // version so a malformed caller is told `invalid_request`, then fail
        // closed with the specific unserved reason. The params payload is not
        // deserialized because no endpoint exists to consume it, and no
        // transport is needed or contacted.
        return match validate_wp1_shape(input) {
            Ok(_) => Phase1Result::failure(
                surface,
                command_name,
                request_id,
                correlation_id,
                api_version,
                AdapterError {
                    code: ErrorCode::UnsupportedCapability,
                    retryable: false,
                    delivery: DeliveryDisposition::NotSent,
                },
                Some(NO_WP1_ENDPOINT_DETAIL),
            ),
            Err(error) => Phase1Result::failure(
                surface,
                command_name,
                request_id,
                correlation_id,
                api_version,
                error,
                None,
            ),
        };
    }

    let result: Result<Value, AdapterError> = match command {
        Phase1Command::Phone(route) => match parse_phone_input(input) {
            Ok((version, body)) => invoke_phone_checked(
                client,
                route,
                request_id,
                correlation_id,
                &version,
                &body,
                timeout,
            ),
            Err(error) => Err(error),
        },
        Phase1Command::Capabilities => unreachable!("capabilities handled above"),
        _ => unreachable!("WP1 commands are handled locally before dispatch"),
    };

    match result {
        Ok(outcome) => Phase1Result::success(
            surface,
            command_name,
            request_id,
            correlation_id,
            api_version,
            outcome,
        ),
        Err(error) => Phase1Result::failure(
            surface,
            command_name,
            request_id,
            correlation_id,
            api_version,
            error,
            None,
        ),
    }
}

fn parse_phone_input(input: &Value) -> Result<(String, Value), AdapterError> {
    let object = input.as_object().ok_or_else(invalid_not_sent)?;
    if object.len() != 2 || !object.contains_key("api_version") || !object.contains_key("request") {
        return Err(invalid_not_sent());
    }
    let api_version = object
        .get("api_version")
        .and_then(Value::as_str)
        .ok_or_else(invalid_not_sent)?
        .to_string();
    let body = object
        .get("request")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(invalid_not_sent)?;
    Ok((api_version, Value::Object(body)))
}

/// Validate the frozen WP1 request shape (`version` + `params`) and version.
///
/// The params payload is intentionally not deserialized: Phase 1 serves no WP1
/// endpoint, so the honest answer is [`NO_WP1_ENDPOINT_DETAIL`], not a promise
/// that a well-formed payload would be accepted anywhere.
fn validate_wp1_shape(input: &Value) -> Result<(), AdapterError> {
    let object = input.as_object().ok_or_else(invalid_not_sent)?;
    if object.len() != 2 || !object.contains_key("version") || !object.contains_key("params") {
        return Err(invalid_not_sent());
    }
    let version: ProtocolVersion = object
        .get("version")
        .cloned()
        .ok_or_else(invalid_not_sent)
        .and_then(|value| serde_json::from_value(value).map_err(|_| invalid_not_sent()))?;
    if version != ProtocolVersion::CURRENT {
        return Err(AdapterError {
            code: ErrorCode::ProtocolVersionIncompatible,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        });
    }
    Ok(())
}

/// Validate and invoke one existing daemon phone API route.
///
/// The caller identity is transport metadata. It is never stored and never
/// replaces the frozen DTO's operation/idempotency authority. For `submit_ai`,
/// the DTO's `request_id`/`correlation_id` are checked against this identity by
/// [`check_submit_ai_identity`] before any bytes are sent.
pub fn invoke_phone_checked<C: CommonClient>(
    client: &C,
    route: PhoneApiRoute,
    request_id: &RequestId,
    correlation_id: &CorrelationId,
    api_version: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, AdapterError> {
    if api_version != PHONE_API_VERSION && api_version != "1" {
        return Err(AdapterError {
            code: ErrorCode::ProtocolVersionIncompatible,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        });
    }
    if timeout.is_zero() || timeout.as_millis() > MAX_PHONE_API_TIMEOUT_MS as u128 {
        return Err(AdapterError {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        });
    }
    if route == PhoneApiRoute::SubmitAi {
        check_submit_ai_identity(body, request_id, correlation_id)?;
    }
    if contains_legacy_local(body) {
        return Err(invalid_not_sent());
    }

    let request = json!({
        "op": route.op(),
        "api_version": api_version,
        "request": body,
    });
    // Reuse the daemon's closed DTO at the caller boundary. This rejects
    // unknown fields before serialization and before any network or device I/O.
    let _decoded: mgo_daemon::phone_api::PhoneApiRequest =
        serde_json::from_value(request.clone()).map_err(|_| invalid_not_sent())?;
    let encoded = serde_json::to_vec(&request).map_err(|_| invalid_not_sent())?;
    if encoded.len() > MAX_PHONE_API_REQUEST_BYTES || encoded.len() > MAX_REQUEST_BYTES {
        return Err(invalid_not_sent());
    }

    let bytes = client.invoke_phone_route(route, &encoded, timeout)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(AdapterError {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    let reply: PhoneApiReply =
        serde_json::from_slice(&bytes).map_err(|_| internal_response_error())?;
    if reply.api_version != api_version {
        return Err(AdapterError {
            code: ErrorCode::ProtocolVersionMismatch,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    if let Some(error) = &reply.error {
        if reply.outcome.is_some() {
            return Err(internal_response_error());
        }
        let code = ErrorCode::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == error.code)
            .ok_or_else(internal_response_error)?;
        return Err(AdapterError {
            code,
            retryable: code.is_retryable(),
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    let outcome = reply.outcome.ok_or_else(internal_response_error)?;
    validate_outcome_tag(route, &outcome)?;
    Ok(outcome)
}

/// `submit_ai` is the one phone DTO that carries request/correlation ids. They
/// must name the same call as the surface envelope; a mismatch is rejected
/// before transport rather than creating a second identity.
pub fn check_submit_ai_identity(
    body: &Value,
    request_id: &RequestId,
    correlation_id: &CorrelationId,
) -> Result<(), AdapterError> {
    let object = body.as_object().ok_or_else(invalid_not_sent)?;
    for (key, expected) in [
        ("request_id", request_id.as_str()),
        ("correlation_id", correlation_id.as_str()),
    ] {
        if let Some(actual) = object.get(key).and_then(Value::as_str)
            && actual != expected
        {
            return Err(invalid_not_sent());
        }
    }
    Ok(())
}

fn validate_outcome_tag(route: PhoneApiRoute, outcome: &Value) -> Result<(), AdapterError> {
    let object = outcome.as_object().ok_or_else(internal_response_error)?;
    let (tag, payload_key) = route.outcome_tag();
    if object.get("outcome").and_then(Value::as_str) != Some(tag) {
        return Err(internal_response_error());
    }
    if let Some(key) = payload_key
        && !object.contains_key(key)
    {
        return Err(internal_response_error());
    }
    Ok(())
}

fn contains_legacy_local(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "device_id" && value.as_str() == Some(LEGACY_LOCAL_DEVICE_ID))
                || contains_legacy_local(value)
        }),
        Value::Array(values) => values.iter().any(contains_legacy_local),
        _ => false,
    }
}

fn invalid_not_sent() -> AdapterError {
    AdapterError {
        code: ErrorCode::InvalidRequest,
        retryable: false,
        delivery: DeliveryDisposition::NotSent,
    }
}

fn internal_response_error() -> AdapterError {
    AdapterError {
        code: ErrorCode::InternalError,
        retryable: false,
        delivery: DeliveryDisposition::ResponseReceived,
    }
}

/// Local surface inventory. It reports source-level support only and never
/// asserts real-device capability or authority.
pub fn surface_capabilities() -> Value {
    json!({
        "surface": "mgo-phase1",
        "protocol_version": {"major": 1, "minor": 0},
        "phone_api_version": PHONE_API_VERSION,
        "tools": SURFACE_TOOLS.to_vec(),
        "transport": {
            "environment_variable": "MGO_PHONE_API_ADDR",
            "framing": "one JSON value per line",
            "listener_shipped": true,
            "listener_backend": "phone",
            "listener_default_address": "127.0.0.1:8791",
            "caller_authentication": false,
            "persistent_store": false,
            "wp1_endpoint_served": WP1_ENDPOINT_SERVED,
            "served_phone_routes": PhoneApiRoute::ALL
                .iter()
                .map(|route| route.surface_name())
                .collect::<Vec<_>>(),
            "note": "The daemon --backend phone binds a loopback-only listener that serves the eight closed phone routes through the existing PhoneApiDispatcher. The five WP1 tools have no endpoint: they fail closed with unsupported_capability and the reason \"no WP1 endpoint is served\". The listener is deterministic and device-free; it is not a real-device authority and provides no caller authentication or persistent store."
        },
        "platforms": [
            {
                "platform": "android",
                "status": "implemented_not_real_device_verified",
                "source": "crates/mgo-backend-android/src/lib.rs:84-166; crates/mgo-daemon/src/host_runtime/android.rs:101-166"
            },
            {
                "platform": "ios",
                "status": "platform_blocked",
                "source": "crates/mgo-backend-ios/src/public_boundary.rs:22-38"
            },
            {
                "platform": "harmonyos",
                "status": "mock_only_not_real_device_verified",
                "source": "crates/mgo-backend-harmonyos/src/lib.rs:42-90; crates/mgo-daemon/src/host_runtime/harmonyos.rs:26-28"
            }
        ]
    })
}

/// Non-production, unauthenticated JSON-lines client transport.
///
/// This is a framing adapter for a future listener, not a production daemon
/// transport. It provides no authentication, TLS, pairing, credential storage,
/// reconnect, or blind retry. A connect failure is `NotSent`; any failure after
/// writing begins is `Unknown` and must be reconciled rather than replayed.
#[derive(Clone, Debug)]
pub struct TcpTransport {
    addr: SocketAddr,
    timeout: Duration,
}

impl TcpTransport {
    pub fn new(addr: SocketAddr, timeout: Duration) -> Self {
        Self { addr, timeout }
    }

    /// Read `MGO_PHONE_API_ADDR`. There is intentionally no fallback to the
    /// legacy `MGO_DAEMON_ADDR`: the legacy daemon cannot parse Phase 1 bodies.
    pub fn from_env() -> Result<Self, AdapterError> {
        tcp_transport_from_env(Duration::from_millis(DEFAULT_PHONE_API_TIMEOUT_MS))
    }

    fn exchange(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, AdapterError> {
        let mut stream =
            TcpStream::connect_timeout(&self.addr, timeout).map_err(|_| AdapterError {
                code: ErrorCode::BackendDisconnected,
                retryable: true,
                delivery: DeliveryDisposition::NotSent,
            })?;
        if stream.set_read_timeout(Some(timeout)).is_err()
            || stream.set_write_timeout(Some(timeout)).is_err()
        {
            return Err(AdapterError {
                code: ErrorCode::BackendDisconnected,
                retryable: true,
                delivery: DeliveryDisposition::NotSent,
            });
        }
        let mut wire = request.to_vec();
        wire.push(b'\n');
        if stream.write_all(&wire).is_err() || stream.flush().is_err() {
            return Err(AdapterError {
                code: ErrorCode::OutcomeUnknown,
                retryable: false,
                delivery: DeliveryDisposition::Unknown,
            });
        }
        let mut reader = BufReader::new(stream);
        match read_response_limited(&mut reader, MAX_RESPONSE_BYTES) {
            Ok(Some(line)) => Ok(line),
            Ok(None) => Err(AdapterError {
                code: ErrorCode::OutcomeUnknown,
                retryable: false,
                delivery: DeliveryDisposition::Unknown,
            }),
            Err(error) => Err(map_read_error(error)),
        }
    }
}

impl CommonClient for TcpTransport {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        let bytes = serde_json::to_vec(request).map_err(|_| invalid_not_sent())?;
        let reply = self.exchange(&bytes, self.timeout)?;
        serde_json::from_slice(&reply).map_err(|_| internal_response_error())
    }

    fn invoke_phone_route(
        &self,
        route: PhoneApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        let _ = route;
        self.exchange(request, timeout)
    }
}

/// Build the non-production transport from `MGO_PHONE_API_ADDR` with an
/// explicit per-call timeout. The variable is opt-in: when it is absent the
/// surface fails closed with a `NotSent` backend error and performs no I/O.
pub fn tcp_transport_from_env(timeout: Duration) -> Result<TcpTransport, AdapterError> {
    let raw = env::var("MGO_PHONE_API_ADDR").map_err(|_| AdapterError {
        code: ErrorCode::BackendDisconnected,
        retryable: true,
        delivery: DeliveryDisposition::NotSent,
    })?;
    let addr = raw.parse::<SocketAddr>().map_err(|_| invalid_not_sent())?;
    // The daemon binds only numeric loopback. Mirror that rule here so a
    // misconfigured non-loopback address fails closed before any I/O.
    if !addr.ip().is_loopback() {
        return Err(invalid_not_sent());
    }
    Ok(TcpTransport::new(addr, timeout))
}

/// A client that cannot reach any backend.
///
/// It is used for local-only commands such as capability discovery, so those
/// commands never open a socket and never depend on a listener existing.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableClient;

impl CommonClient for UnavailableClient {
    fn invoke(
        &self,
        _request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        Err(AdapterError {
            code: ErrorCode::UnsupportedCapability,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        })
    }
}

pub(crate) fn read_response_limited<R: BufRead>(
    reader: &mut R,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::with_capacity(max.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete response",
                ))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if line.len() + needed > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response too large",
            ));
        }
        line.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

pub(crate) fn map_read_error(error: io::Error) -> AdapterError {
    match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => AdapterError {
            code: ErrorCode::BackendTimeout,
            retryable: true,
            delivery: DeliveryDisposition::Unknown,
        },
        io::ErrorKind::InvalidData => AdapterError {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        },
        io::ErrorKind::UnexpectedEof => AdapterError {
            code: ErrorCode::OutcomeUnknown,
            retryable: false,
            delivery: DeliveryDisposition::Unknown,
        },
        _ => AdapterError {
            code: ErrorCode::OutcomeUnknown,
            retryable: false,
            delivery: DeliveryDisposition::Unknown,
        },
    }
}
