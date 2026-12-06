//! Additive desktop-direction harness surface (Direction A).
//!
//! This module is the AI-Harness client for the daemon-local desktop API. It is
//! deliberately disjoint from [`crate::phase1`]:
//!
//! * separate tool namespace (`mgo_desktop_*`);
//! * separate CLI family (`mgo desktop <command>`);
//! * separate transport variable (`MGO_DESKTOP_API_ADDR`);
//! * separate request envelope (`op`, `api_version`, `request_id`,
//!   `correlation_id`, `request`) and a separate `CommonClient` method.
//!
//! Desktop screen coordinates are valid on this direction and are never sent to
//! the phone direction. There is no fallback between the two.

use std::{
    env,
    io::{BufReader, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use mgo_core::phase1::{
    error::ErrorCode,
    identity::{CorrelationId, RequestId},
};
pub use mgo_desktop_runtime::api::{DESKTOP_API_VERSION, MAX_DESKTOP_API_TIMEOUT_MS};
use mgo_desktop_runtime::api::{DesktopApiReply, DesktopApiRequest, MAX_DESKTOP_API_REQUEST_BYTES};
use serde_json::{Value, json};

use crate::phase1::{
    Phase1Result, SurfaceMetadata, map_read_error, new_request_id, read_response_limited,
    resolve_identity,
};
use crate::{
    AdapterError, CommonClient, DeliveryDisposition, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    MAX_WAIT,
};

/// The twelve desktop tool names. The namespace is disjoint from the fourteen
/// `mgo_phase1_*` phone tools.
pub const SURFACE_DESKTOP_TOOLS: [&str; 12] = [
    "mgo_desktop_capabilities",
    "mgo_desktop_status",
    "mgo_desktop_audit_summary",
    "mgo_desktop_connect",
    "mgo_desktop_activate",
    "mgo_desktop_lease",
    "mgo_desktop_submit",
    "mgo_desktop_heartbeat",
    "mgo_desktop_fence",
    "mgo_desktop_human_takeover",
    "mgo_desktop_release",
    "mgo_desktop_recover",
];

/// One desktop API route. The route is the only value passed across
/// [`CommonClient::invoke_desktop_route`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DesktopApiRoute {
    Capabilities,
    Status,
    AuditSummary,
    Connect,
    Activate,
    Lease,
    Submit,
    Heartbeat,
    Fence,
    HumanTakeover,
    Release,
    Recover,
}

impl DesktopApiRoute {
    pub const ALL: [Self; 12] = [
        Self::Capabilities,
        Self::Status,
        Self::AuditSummary,
        Self::Connect,
        Self::Activate,
        Self::Lease,
        Self::Submit,
        Self::Heartbeat,
        Self::Fence,
        Self::HumanTakeover,
        Self::Release,
        Self::Recover,
    ];

    pub const fn op(self) -> &'static str {
        match self {
            Self::Capabilities => "capabilities",
            Self::Status => "status",
            Self::AuditSummary => "audit_summary",
            Self::Connect => "connect",
            Self::Activate => "activate",
            Self::Lease => "lease",
            Self::Submit => "submit",
            Self::Heartbeat => "heartbeat",
            Self::Fence => "fence",
            Self::HumanTakeover => "human_takeover",
            Self::Release => "release",
            Self::Recover => "recover",
        }
    }

    /// MCP tool name.
    pub const fn surface_name(self) -> &'static str {
        match self {
            Self::Capabilities => "mgo_desktop_capabilities",
            Self::Status => "mgo_desktop_status",
            Self::AuditSummary => "mgo_desktop_audit_summary",
            Self::Connect => "mgo_desktop_connect",
            Self::Activate => "mgo_desktop_activate",
            Self::Lease => "mgo_desktop_lease",
            Self::Submit => "mgo_desktop_submit",
            Self::Heartbeat => "mgo_desktop_heartbeat",
            Self::Fence => "mgo_desktop_fence",
            Self::HumanTakeover => "mgo_desktop_human_takeover",
            Self::Release => "mgo_desktop_release",
            Self::Recover => "mgo_desktop_recover",
        }
    }

    /// CLI command name under `mgo desktop`.
    pub const fn command_name(self) -> &'static str {
        match self {
            Self::Capabilities => "capabilities",
            Self::Status => "status",
            Self::AuditSummary => "audit-summary",
            Self::Connect => "connect",
            Self::Activate => "activate",
            Self::Lease => "lease",
            Self::Submit => "submit",
            Self::Heartbeat => "heartbeat",
            Self::Fence => "fence",
            Self::HumanTakeover => "human-takeover",
            Self::Release => "release",
            Self::Recover => "recover",
        }
    }

    pub fn from_tool(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|route| route.surface_name() == name)
    }

    pub fn from_command(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|route| route.command_name() == name)
    }

    /// Expected success outcome tag and one required payload key.
    pub const fn outcome_tag(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Capabilities => ("capabilities", Some("host")),
            Self::Status => ("status", Some("authority_status")),
            Self::AuditSummary => ("audit_summary", Some("records")),
            Self::Connect => ("connected", Some("session_generation")),
            Self::Activate => ("activated", Some("session_generation")),
            Self::Lease => ("lease_changed", Some("lease_id")),
            Self::Submit => ("submitted", Some("disposition")),
            Self::Heartbeat => ("heartbeat", Some("expires_at")),
            Self::Fence => ("fenced", Some("fence_epoch")),
            Self::HumanTakeover => ("human_takeover", None),
            Self::Release => ("released", Some("fence_epoch")),
            Self::Recover => ("recovered", Some("report")),
        }
    }
}

/// A desktop failure with the daemon's stable reason preserved as redacted
/// `detail`. The reason never contains request text or credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopSurfaceError {
    pub error: AdapterError,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedDesktopRequest {
    pub metadata: SurfaceMetadata,
    pub input: Value,
}

/// Separate the surface metadata from the DTO arguments and move
/// `api_version` to the envelope level.
pub fn prepare_desktop(
    route: DesktopApiRoute,
    named: &Value,
    metadata: SurfaceMetadata,
) -> Result<PreparedDesktopRequest, AdapterError> {
    let object = named.as_object().ok_or_else(invalid_not_sent)?;
    let api_version = object
        .get("api_version")
        .and_then(Value::as_str)
        .ok_or_else(invalid_not_sent)?;
    let mut request = object.clone();
    request.remove("api_version");
    if matches!(
        route,
        DesktopApiRoute::Capabilities | DesktopApiRoute::Status | DesktopApiRoute::Recover
    ) && !request.is_empty()
    {
        return Err(invalid_not_sent());
    }
    Ok(PreparedDesktopRequest {
        metadata,
        input: json!({"api_version": api_version, "request": request}),
    })
}

/// Execute one desktop command end to end. This is the single entry point used
/// by the MCP and CLI surfaces.
pub fn execute_desktop_surface<C: CommonClient>(
    client: &C,
    route: DesktopApiRoute,
    named: &Value,
    metadata: SurfaceMetadata,
    default_timeout: Duration,
    surface: &str,
) -> Phase1Result {
    let fallback_request_id = metadata.request_id.clone();
    let fallback_correlation_id = metadata.correlation_id.clone();
    let prepared = match prepare_desktop(route, named, metadata) {
        Ok(prepared) => prepared,
        Err(error) => {
            return standalone_desktop_failure(
                route,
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
            return standalone_desktop_failure(
                route,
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
    execute_desktop(
        client,
        route,
        &prepared.input,
        &request_id,
        &correlation_id,
        timeout,
        surface,
    )
}

/// Execute one prepared desktop request.
pub fn execute_desktop<C: CommonClient>(
    client: &C,
    route: DesktopApiRoute,
    input: &Value,
    request_id: &RequestId,
    correlation_id: &CorrelationId,
    timeout: Duration,
    surface: &str,
) -> Phase1Result {
    let max = Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS);
    if timeout.is_zero() || timeout > max || timeout > MAX_WAIT {
        return Phase1Result::failure(
            surface,
            route.command_name(),
            request_id,
            correlation_id,
            DESKTOP_API_VERSION,
            AdapterError {
                code: ErrorCode::InvalidRequest,
                retryable: false,
                delivery: DeliveryDisposition::NotSent,
            },
            Some("timeout_ms must be between 1 and 10000"),
        );
    }
    let (api_version, body) = match parse_desktop_input(input) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Phase1Result::failure(
                surface,
                route.command_name(),
                request_id,
                correlation_id,
                DESKTOP_API_VERSION,
                error,
                None,
            );
        }
    };
    match invoke_desktop_checked(
        client,
        route,
        request_id,
        correlation_id,
        &api_version,
        &body,
        timeout,
    ) {
        Ok(outcome) => Phase1Result {
            surface: surface.to_string(),
            command: route.command_name().to_string(),
            api_version: DESKTOP_API_VERSION.to_string(),
            request_id: request_id.as_str().to_string(),
            correlation_id: correlation_id.as_str().to_string(),
            delivery: DeliveryDisposition::ResponseReceived,
            outcome: Some(outcome),
            error: None,
            reconciliation_hint: None,
        },
        Err(error) => Phase1Result::failure(
            surface,
            route.command_name(),
            request_id,
            correlation_id,
            DESKTOP_API_VERSION,
            error.error,
            error.reason.as_deref(),
        ),
    }
}

fn parse_desktop_input(input: &Value) -> Result<(String, Value), AdapterError> {
    let object = input.as_object().ok_or_else(invalid_not_sent)?;
    let api_version = object
        .get("api_version")
        .and_then(Value::as_str)
        .ok_or_else(invalid_not_sent)?
        .to_string();
    let body = object
        .get("request")
        .cloned()
        .ok_or_else(invalid_not_sent)?;
    if !body.is_object() {
        return Err(invalid_not_sent());
    }
    Ok((api_version, body))
}

/// Validate and invoke one desktop route. The daemon's closed DTO is reused at
/// the caller boundary, so unknown fields and caller clocks are rejected before
/// any transport I/O.
pub fn invoke_desktop_checked<C: CommonClient>(
    client: &C,
    route: DesktopApiRoute,
    request_id: &RequestId,
    correlation_id: &CorrelationId,
    api_version: &str,
    body: &Value,
    timeout: Duration,
) -> Result<Value, DesktopSurfaceError> {
    if api_version != DESKTOP_API_VERSION {
        return Err(not_sent(ErrorCode::ProtocolVersionIncompatible));
    }
    if timeout.is_zero() || timeout.as_millis() > u128::from(MAX_DESKTOP_API_TIMEOUT_MS) {
        return Err(not_sent(ErrorCode::InvalidRequest));
    }
    let request = json!({
        "op": route.op(),
        "api_version": api_version,
        "request_id": request_id.as_str(),
        "correlation_id": correlation_id.as_str(),
        "request": body,
    });
    let _decoded: DesktopApiRequest =
        serde_json::from_value(request.clone()).map_err(|_| not_sent(ErrorCode::InvalidRequest))?;
    let encoded = serde_json::to_vec(&request).map_err(|_| not_sent(ErrorCode::InvalidRequest))?;
    if encoded.len() > MAX_DESKTOP_API_REQUEST_BYTES || encoded.len() > MAX_REQUEST_BYTES {
        return Err(not_sent(ErrorCode::InvalidRequest));
    }
    let bytes = client
        .invoke_desktop_route(route, &encoded, timeout)
        .map_err(|error| DesktopSurfaceError {
            error,
            reason: None,
        })?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(DesktopSurfaceError {
            error: AdapterError {
                code: ErrorCode::InvalidRequest,
                retryable: false,
                delivery: DeliveryDisposition::ResponseReceived,
            },
            reason: None,
        });
    }
    let reply: DesktopApiReply =
        serde_json::from_slice(&bytes).map_err(|_| internal_response_error())?;
    if reply.api_version != DESKTOP_API_VERSION {
        return Err(DesktopSurfaceError {
            error: AdapterError {
                code: ErrorCode::ProtocolVersionMismatch,
                retryable: false,
                delivery: DeliveryDisposition::ResponseReceived,
            },
            reason: None,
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
        return Err(DesktopSurfaceError {
            error: AdapterError {
                code,
                retryable: code.is_retryable(),
                delivery: DeliveryDisposition::ResponseReceived,
            },
            reason: Some(error.reason.clone()),
        });
    }
    let outcome = reply.outcome.ok_or_else(internal_response_error)?;
    validate_outcome_tag(route, &outcome)?;
    Ok(outcome)
}

fn validate_outcome_tag(
    route: DesktopApiRoute,
    outcome: &Value,
) -> Result<(), DesktopSurfaceError> {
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

pub fn standalone_desktop_failure(
    route: DesktopApiRoute,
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
        route.command_name(),
        &request_id,
        &correlation_id,
        DESKTOP_API_VERSION,
        error,
        detail,
    )
}

fn not_sent(code: ErrorCode) -> DesktopSurfaceError {
    DesktopSurfaceError {
        error: AdapterError {
            code,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        },
        reason: None,
    }
}

fn invalid_not_sent() -> AdapterError {
    AdapterError {
        code: ErrorCode::InvalidRequest,
        retryable: false,
        delivery: DeliveryDisposition::NotSent,
    }
}

fn internal_response_error() -> DesktopSurfaceError {
    DesktopSurfaceError {
        error: AdapterError {
            code: ErrorCode::InternalError,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        },
        reason: None,
    }
}

/// Non-production, unauthenticated JSON-lines client transport for the desktop
/// API. It is a separate client from the phone transport and implements only
/// the desktop route method. A connect failure is `NotSent`; a failure after
/// writing begins is `Unknown`.
#[derive(Clone, Debug)]
pub struct DesktopTcpTransport {
    addr: SocketAddr,
    timeout: Duration,
}

impl DesktopTcpTransport {
    pub fn new(addr: SocketAddr, timeout: Duration) -> Self {
        Self { addr, timeout }
    }

    pub fn from_env() -> Result<Self, AdapterError> {
        desktop_transport_from_env(Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS))
    }

    fn exchange(&self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, AdapterError> {
        let timeout = if timeout.is_zero() {
            self.timeout
        } else {
            timeout
        };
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

impl CommonClient for DesktopTcpTransport {
    /// This transport does not serve the WP1/phone protocol. It fails closed so
    /// a desktop transport can never be used for a phone call.
    fn invoke(
        &self,
        _request: &mgo_protocol::phase1::ProtocolEnvelope<mgo_protocol::phase1::ClientRequest>,
    ) -> Result<mgo_protocol::phase1::ServerResponse, AdapterError> {
        Err(invalid_not_sent())
    }

    fn invoke_desktop_route(
        &self,
        _route: DesktopApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        self.exchange(request, timeout)
    }
}

/// Build the desktop transport from `MGO_DESKTOP_API_ADDR`. The variable is
/// opt-in and loopback-only; absence fails closed with `NotSent`.
pub fn desktop_transport_from_env(timeout: Duration) -> Result<DesktopTcpTransport, AdapterError> {
    let raw = env::var("MGO_DESKTOP_API_ADDR").map_err(|_| AdapterError {
        code: ErrorCode::BackendDisconnected,
        retryable: true,
        delivery: DeliveryDisposition::NotSent,
    })?;
    let addr = raw.parse::<SocketAddr>().map_err(|_| invalid_not_sent())?;
    if !addr.ip().is_loopback() {
        return Err(invalid_not_sent());
    }
    Ok(DesktopTcpTransport::new(addr, timeout))
}

/// Local, source-only inventory. It reports the tool names and the two
/// environment variables but never claims a bound host or a capability status;
/// `mgo_desktop_capabilities` must reach the daemon for that.
pub fn desktop_surface_inventory() -> Value {
    json!({
        "surface": "mgo-desktop",
        "api_version": DESKTOP_API_VERSION,
        "control_direction": "local_desktop",
        "tools": SURFACE_DESKTOP_TOOLS.to_vec(),
        "transport": {
            "environment_variable": "MGO_DESKTOP_API_ADDR",
            "framing": "one JSON value per line",
            "loopback_only": true,
            "caller_authentication": false,
            "persistent_store": false,
            "note": "The daemon must be started with --backend desktop. There is no fallback to the phone API."
        },
        "limitations": mgo_desktop_runtime::api::DESKTOP_LIMITATIONS,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use mgo_core::phase1::identity::{CorrelationId, RequestId};
    use mgo_core::phase1::version::ProtocolVersion;
    use mgo_protocol::phase1::{ClientRequest, ProtocolEnvelope};

    use super::*;
    use crate::phase1::SURFACE_TOOLS;

    #[derive(Default)]
    struct Recording {
        calls: Mutex<Vec<(DesktopApiRoute, Vec<u8>)>>,
        reply: Mutex<Vec<u8>>,
    }

    impl Recording {
        fn with_reply(reply: Value) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                reply: Mutex::new(serde_json::to_vec(&reply).unwrap()),
            }
        }

        fn calls(&self) -> Vec<(DesktopApiRoute, Vec<u8>)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommonClient for Recording {
        fn invoke(
            &self,
            _request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<mgo_protocol::phase1::ServerResponse, AdapterError> {
            Err(invalid_not_sent())
        }

        fn invoke_desktop_route(
            &self,
            route: DesktopApiRoute,
            request: &[u8],
            _timeout: Duration,
        ) -> Result<Vec<u8>, AdapterError> {
            self.calls.lock().unwrap().push((route, request.to_vec()));
            Ok(self.reply.lock().unwrap().clone())
        }
    }

    struct PhoneOnly;

    impl CommonClient for PhoneOnly {
        fn invoke(
            &self,
            _request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<mgo_protocol::phase1::ServerResponse, AdapterError> {
            Err(invalid_not_sent())
        }
    }

    fn ids() -> (RequestId, CorrelationId) {
        (
            RequestId::new("req-desktop-1").unwrap(),
            CorrelationId::new("corr-desktop-1").unwrap(),
        )
    }

    fn connected_reply() -> Value {
        json!({
            "api_version": DESKTOP_API_VERSION,
            "outcome": {
                "outcome": "connected",
                "session_generation": 1,
                "claim_epoch": 1,
                "fence_epoch": 1
            }
        })
    }

    #[test]
    fn desktop_tool_names_are_disjoint_from_the_phone_surface() {
        assert_eq!(SURFACE_DESKTOP_TOOLS.len(), 12);
        assert_eq!(SURFACE_TOOLS.len(), 14);
        for name in SURFACE_DESKTOP_TOOLS {
            assert!(name.starts_with("mgo_desktop_"), "{name}");
            assert!(!SURFACE_TOOLS.contains(&name), "{name} leaked into phone");
            assert_eq!(
                DesktopApiRoute::from_tool(name).unwrap().surface_name(),
                name
            );
        }
        for name in SURFACE_TOOLS {
            assert!(name.starts_with("mgo_phase1_"), "{name}");
            assert!(
                DesktopApiRoute::from_tool(name).is_none(),
                "{name} routed as desktop"
            );
        }
        assert_eq!(
            DesktopApiRoute::ALL.map(DesktopApiRoute::op).len(),
            DesktopApiRoute::ALL.len()
        );
        assert!(
            DesktopApiRoute::ALL
                .iter()
                .all(|route| route.op() != "claim_open")
        );
        assert!(
            DesktopApiRoute::ALL
                .iter()
                .all(|route| route.op() != "submit_ai")
        );
    }

    #[test]
    fn caller_clocks_and_phone_fields_are_rejected_before_transport() {
        let (request_id, correlation_id) = ids();
        for injected in [
            json!({"binding": {}, "wall_at_ms": 5}),
            json!({"binding": {}, "monotonic_at": 5}),
            json!({"binding": {}, "device_id": "device-phone-1"}),
            json!({"binding": {}, "destination_epoch": 3}),
            json!({"binding": {}, "unexpected": true}),
        ] {
            let client = Recording::with_reply(connected_reply());
            let result = execute_desktop(
                &client,
                DesktopApiRoute::Connect,
                &json!({"api_version": DESKTOP_API_VERSION, "request": injected}),
                &request_id,
                &correlation_id,
                Duration::from_millis(1_000),
                "test",
            );
            assert!(result.outcome.is_none());
            assert_eq!(
                result.error.as_ref().unwrap().code,
                ErrorCode::InvalidRequest
            );
            assert_eq!(result.delivery, DeliveryDisposition::NotSent);
            assert!(client.calls().is_empty(), "transport must not be reached");
        }
    }

    #[test]
    fn a_phone_only_client_cannot_reach_a_desktop_route() {
        let (request_id, correlation_id) = ids();
        let error = invoke_desktop_checked(
            &PhoneOnly,
            DesktopApiRoute::Status,
            &request_id,
            &correlation_id,
            DESKTOP_API_VERSION,
            &json!({}),
            Duration::from_millis(1_000),
        )
        .unwrap_err();
        assert_eq!(error.error.code, ErrorCode::UnsupportedCapability);
        assert_eq!(error.error.delivery, DeliveryDisposition::NotSent);
    }

    #[test]
    fn a_desktop_transport_cannot_reach_the_phone_protocol() {
        let transport =
            DesktopTcpTransport::new("127.0.0.1:9".parse().unwrap(), Duration::from_millis(50));
        let payload: ClientRequest = serde_json::from_str(r#"{"op":"negotiate","params":{"request":{"client_version":{"major":1,"minor":0},"client_window":{"min":{"major":1,"minor":0},"max":{"major":1,"minor":0}}}}}"#).unwrap();
        let envelope = crate::envelope(
            RequestId::new("r1").unwrap(),
            CorrelationId::new("c1").unwrap(),
            payload,
            ProtocolVersion::CURRENT,
        );
        let error = transport.invoke(&envelope).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.delivery, DeliveryDisposition::NotSent);
    }

    #[test]
    fn version_and_timeout_are_checked_before_any_io() {
        let (request_id, correlation_id) = ids();
        let client = Recording::with_reply(connected_reply());
        let wrong_version = invoke_desktop_checked(
            &client,
            DesktopApiRoute::Connect,
            &request_id,
            &correlation_id,
            "2",
            &json!({}),
            Duration::from_millis(1_000),
        )
        .unwrap_err();
        assert_eq!(
            wrong_version.error.code,
            ErrorCode::ProtocolVersionIncompatible
        );
        let zero_timeout = invoke_desktop_checked(
            &client,
            DesktopApiRoute::Connect,
            &request_id,
            &correlation_id,
            DESKTOP_API_VERSION,
            &json!({}),
            Duration::ZERO,
        )
        .unwrap_err();
        assert_eq!(zero_timeout.error.code, ErrorCode::InvalidRequest);
        let huge_timeout = invoke_desktop_checked(
            &client,
            DesktopApiRoute::Connect,
            &request_id,
            &correlation_id,
            DESKTOP_API_VERSION,
            &json!({}),
            Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS + 1),
        )
        .unwrap_err();
        assert_eq!(huge_timeout.error.code, ErrorCode::InvalidRequest);
        assert!(client.calls().is_empty());
    }

    #[test]
    fn a_daemon_refusal_keeps_its_reason_and_delivery() {
        let (request_id, correlation_id) = ids();
        let client = Recording::with_reply(json!({
            "api_version": DESKTOP_API_VERSION,
            "error": {
                "code": "human_action_not_authorized",
                "retryable": false,
                "message": "refused",
                "reason": "desktop_human_takeover_not_available"
            }
        }));
        let error = invoke_desktop_checked(
            &client,
            DesktopApiRoute::HumanTakeover,
            &request_id,
            &correlation_id,
            DESKTOP_API_VERSION,
            &json!({}),
            Duration::from_millis(1_000),
        )
        .unwrap_err();
        assert_eq!(error.error.code, ErrorCode::HumanActionNotAuthorized);
        assert_eq!(error.error.delivery, DeliveryDisposition::ResponseReceived);
        assert!(!error.error.retryable);
        assert_eq!(
            error.reason.as_deref(),
            Some("desktop_human_takeover_not_available")
        );
    }

    #[test]
    fn an_outcome_from_the_wrong_route_is_rejected() {
        let (request_id, correlation_id) = ids();
        let client = Recording::with_reply(connected_reply());
        let error = invoke_desktop_checked(
            &client,
            DesktopApiRoute::Status,
            &request_id,
            &correlation_id,
            DESKTOP_API_VERSION,
            &json!({}),
            Duration::from_millis(1_000),
        )
        .unwrap_err();
        assert_eq!(error.error.code, ErrorCode::InternalError);
        assert_eq!(error.error.delivery, DeliveryDisposition::ResponseReceived);
    }

    #[test]
    fn surface_inventory_never_claims_a_host_or_capability() {
        let inventory = desktop_surface_inventory();
        assert_eq!(inventory["surface"], "mgo-desktop");
        assert_eq!(inventory["control_direction"], "local_desktop");
        assert_eq!(
            inventory["transport"]["environment_variable"],
            "MGO_DESKTOP_API_ADDR"
        );
        assert_eq!(inventory["transport"]["loopback_only"], true);
        assert_eq!(inventory["transport"]["caller_authentication"], false);
        assert_eq!(inventory["transport"]["persistent_store"], false);
        assert!(inventory.get("capabilities").is_none());
        assert!(inventory.get("platform").is_none());
        let limitations = inventory["limitations"].as_array().unwrap();
        let text = limitations
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("in-memory and non-durable"));
        assert!(text.contains("No desktop human credential"));
        assert!(text.contains("Accessibility-tree"));
        assert!(text.contains("Screen capture"));
        assert!(text.contains("Direction D"));
    }
}
