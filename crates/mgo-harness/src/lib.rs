//! Mock-first adapters over the WP1 versioned protocol contract.
//!
//! Adapters are deliberately thin: they forward an authenticated protocol
//! envelope to one common client, preserve its response/error taxonomy, and
//! never create claims, leases, grants, or fence epochs. The runtime remains the
//! authority for capability, direction, and interface support.

pub mod desktop;
pub mod phase1;

use std::{fmt, time::Duration};

use mgo_core::phase1::{
    capability::{Availability, CapabilitySnapshot, EvidenceLevel},
    error::{ErrorCode, ProtocolError},
    identity::{CorrelationId, DeviceId, RequestId, SessionId},
    version::{ProtocolVersion, SchemaVersion},
};
use mgo_protocol::phase1::{
    AuditSummaryReply, ClientRequest, DiscoveryReply, ProtocolEnvelope, ResponseBody, ResponseData,
    ServerResponse,
};
use serde::{Deserialize, Serialize};

pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_WAIT: Duration = Duration::from_secs(30);

/// Directions are explicit so adapters cannot imply a capability by exposing
/// an API surface. Support is read only from the runtime capability snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Observe,
    Control,
    Bidirectional,
    Stream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Interface {
    McpTool,
    McpResource,
    Cli,
    Skill,
    CustomScript,
    Sdk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SupportRequest {
    pub mode: String,
    pub direction: Direction,
    pub interface: Interface,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum SupportResult {
    Supported,
    Unsupported { code: String, message: String },
}

/// Check only positively advertised runtime capabilities. An absent record,
/// unavailable capability, or L0 record is not support. Interface mapping does
/// not raise evidence level or turn support into authority.
pub fn check_support(snapshot: &CapabilitySnapshot, request: &SupportRequest) -> SupportResult {
    let key = format!(
        "{}:{}:{}",
        request.mode,
        direction_name(request.direction),
        interface_name(request.interface)
    );
    match snapshot.records.get(&key) {
        Some(record)
            if record.availability == Availability::Available
                && record.level != EvidenceLevel::L0 =>
        {
            SupportResult::Supported
        }
        Some(record) if record.availability == Availability::PermissionDenied => {
            unsupported("permission_denied", "Runtime permission is denied.")
        }
        Some(record) if record.availability == Availability::TransportDisconnected => {
            unsupported("backend_disconnected", "Runtime transport is disconnected.")
        }
        Some(record) if record.availability == Availability::Uncertain => {
            unsupported("ownership_uncertain", "Runtime support is uncertain.")
        }
        Some(record) if record.availability == Availability::Unavailable => unsupported(
            "capability_unavailable",
            "Runtime capability is unavailable.",
        ),
        _ => unsupported(
            "unsupported_capability",
            "Runtime does not advertise this mode and direction.",
        ),
    }
}

fn interface_name(interface: Interface) -> &'static str {
    match interface {
        Interface::McpTool => "mcp_tool",
        Interface::McpResource => "mcp_resource",
        Interface::Cli => "cli",
        Interface::Skill => "skill",
        Interface::CustomScript => "custom_script",
        Interface::Sdk => "sdk",
    }
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Observe => "observe",
        Direction::Control => "control",
        Direction::Bidirectional => "bidirectional",
        Direction::Stream => "stream",
    }
}

fn unsupported(code: &str, message: &str) -> SupportResult {
    SupportResult::Unsupported {
        code: code.into(),
        message: message.into(),
    }
}

/// The single transport-independent contract every adapter calls. Implementors
/// must preserve request/correlation IDs and return the daemon's response as-is.
pub trait CommonClient: Send + Sync {
    /// Implementations enforce the shared 30 second request deadline, 1 MiB
    /// wire bounds, authenticated daemon transport, and uncertainty reporting.
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError>;

    /// Additive Phase 1 extension for the daemon-local phone API routes.
    ///
    /// The bytes are the closed `PhoneApiRequest` JSON body (including `op`,
    /// `api_version`, and `request`). The default is fail-closed so every
    /// pre-existing `CommonClient` implementation remains source compatible and
    /// cannot accidentally serve a phone route it does not understand.
    fn invoke_phone_route(
        &self,
        route: crate::phase1::PhoneApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        let _ = (route, request, timeout);
        Err(AdapterError {
            code: ErrorCode::UnsupportedCapability,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        })
    }

    /// Additive Phase 1 extension for the daemon-local **desktop** API routes.
    ///
    /// This is a separate namespace from [`Self::invoke_phone_route`]. The
    /// default is fail-closed so no existing client can accidentally serve a
    /// desktop route, and no desktop client can serve a phone route.
    fn invoke_desktop_route(
        &self,
        route: crate::desktop::DesktopApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        let _ = (route, request, timeout);
        Err(AdapterError {
            code: ErrorCode::UnsupportedCapability,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryDisposition {
    NotSent,
    ResponseReceived,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterError {
    pub code: ErrorCode,
    pub retryable: bool,
    pub delivery: DeliveryDisposition,
}

impl AdapterError {
    pub fn from_protocol(error: &ProtocolError) -> Self {
        Self {
            code: error.code,
            retryable: error.retryable,
            delivery: DeliveryDisposition::ResponseReceived,
        }
    }

    /// An uncertain delivery is never retried blindly. Callers must reconcile
    /// by request/idempotency identity through the common protocol first.
    pub fn retry_permitted(&self) -> bool {
        self.retryable && self.delivery == DeliveryDisposition::NotSent
    }
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (retryable={}, delivery={:?})",
            self.code.as_str(),
            self.retryable,
            self.delivery
        )
    }
}
impl std::error::Error for AdapterError {}

pub fn invoke_checked<C: CommonClient>(
    client: &C,
    request: &ProtocolEnvelope<ClientRequest>,
) -> Result<ServerResponse, AdapterError> {
    if request.payload.schema_version() != request.schema_version {
        return Err(local_error(ErrorCode::InvalidRequest));
    }
    let encoded = serde_json::to_vec(request).map_err(|_| AdapterError {
        code: ErrorCode::InvalidRequest,
        retryable: false,
        delivery: DeliveryDisposition::NotSent,
    })?;
    if encoded.len() > MAX_REQUEST_BYTES {
        return Err(AdapterError {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            delivery: DeliveryDisposition::NotSent,
        });
    }
    let response = client.invoke(request)?;
    if response.version != request.version {
        return Err(AdapterError {
            code: ErrorCode::ProtocolVersionMismatch,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    if response.request_id != request.request_id
        || response.correlation_id != request.correlation_id
    {
        return Err(AdapterError {
            code: ErrorCode::ProtocolVersionMismatch,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    if let ResponseBody::Err { error } = &response.body {
        error.validate().map_err(|_| AdapterError {
            code: ErrorCode::InternalError,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        })?;
    }
    let bytes = serde_json::to_vec(&response).map_err(|_| AdapterError {
        code: ErrorCode::InternalError,
        retryable: false,
        delivery: DeliveryDisposition::ResponseReceived,
    })?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(AdapterError {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            delivery: DeliveryDisposition::ResponseReceived,
        });
    }
    Ok(response)
}

#[derive(Clone)]
pub struct McpAdapter<C>(pub C);
impl<C: CommonClient> McpAdapter<C> {
    pub fn call_tool(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        invoke_checked(&self.0, request)
    }
    /// Resources expose read-only snapshots/events. Mutating requests are
    /// rejected here rather than smuggled through a resource URI.
    pub fn read_resource(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        if is_mutation(&request.payload) {
            return Err(local_error(ErrorCode::PermissionDenied));
        }
        invoke_checked(&self.0, request)
    }
}

/// Additive: an MCP adapter is itself a common client, so the Phase 1 surface
/// can reuse the shared checked invocation path instead of forking it.
impl<C: CommonClient> CommonClient for McpAdapter<C> {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        invoke_checked(&self.0, request)
    }

    fn invoke_phone_route(
        &self,
        route: crate::phase1::PhoneApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        self.0.invoke_phone_route(route, request, timeout)
    }

    fn invoke_desktop_route(
        &self,
        route: crate::desktop::DesktopApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        self.0.invoke_desktop_route(route, request, timeout)
    }
}

#[derive(Clone)]
pub struct CliAdapter<C>(pub C);
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliOutput {
    pub request_id: RequestId,
    pub correlation_id: CorrelationId,
    pub exit_code: u8,
    pub response: Option<ServerResponse>,
    pub error: Option<StableCliError>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StableCliError {
    pub code: String,
    pub retryable: bool,
    pub delivery: DeliveryDisposition,
}
impl<C: CommonClient> CliAdapter<C> {
    pub fn execute(&self, request: &ProtocolEnvelope<ClientRequest>) -> CliOutput {
        match invoke_checked(&self.0, request) {
            Ok(response) => {
                let exit_code = match &response.body {
                    ResponseBody::Ok { .. } => 0,
                    ResponseBody::Err { error } => error_exit(error.code),
                };
                let error = match &response.body {
                    ResponseBody::Err { error } => Some(StableCliError {
                        code: error.code.as_str().into(),
                        retryable: error.retryable,
                        delivery: DeliveryDisposition::ResponseReceived,
                    }),
                    _ => None,
                };
                CliOutput {
                    request_id: request.request_id.clone(),
                    correlation_id: request.correlation_id.clone(),
                    exit_code,
                    response: Some(response),
                    error,
                }
            }
            Err(error) => CliOutput {
                request_id: request.request_id.clone(),
                correlation_id: request.correlation_id.clone(),
                exit_code: error_exit(error.code),
                error: Some(StableCliError {
                    code: error.code.as_str().into(),
                    retryable: error.retryable,
                    delivery: error.delivery,
                }),
                response: None,
            },
        }
    }
}

/// Additive: a CLI adapter is itself a common client, so the Phase 1 CLI
/// surface reuses the shared checked invocation path and error map.
impl<C: CommonClient> CommonClient for CliAdapter<C> {
    fn invoke(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        invoke_checked(&self.0, request)
    }

    fn invoke_phone_route(
        &self,
        route: crate::phase1::PhoneApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        self.0.invoke_phone_route(route, request, timeout)
    }

    fn invoke_desktop_route(
        &self,
        route: crate::desktop::DesktopApiRoute,
        request: &[u8],
        timeout: Duration,
    ) -> Result<Vec<u8>, AdapterError> {
        self.0.invoke_desktop_route(route, request, timeout)
    }
}
fn error_exit(code: ErrorCode) -> u8 {
    exit_code_for(code)
}

/// Stable exit-code map shared by every CLI surface.
///
/// `2` invalid request, `4` permission or human authority, `5` protocol
/// version, `6` backend or broker unavailable, `1` any other failure, `0`
/// success. An uncertain delivery is never reported as a success.
pub fn exit_code_for(code: ErrorCode) -> u8 {
    match code {
        ErrorCode::InvalidRequest => 2,
        ErrorCode::PermissionDenied | ErrorCode::HumanActionNotAuthorized => 4,
        ErrorCode::ProtocolVersionIncompatible | ErrorCode::ProtocolVersionMismatch => 5,
        ErrorCode::BackendDisconnected | ErrorCode::BrokerUnavailable => 6,
        _ => 1,
    }
}

#[derive(Clone)]
pub struct SkillAdapter<C>(pub C);
impl<C: CommonClient> SkillAdapter<C> {
    pub fn run_step(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
        guidance_protocol: ProtocolVersion,
    ) -> Result<ServerResponse, AdapterError> {
        if request.version != guidance_protocol {
            return Err(AdapterError {
                code: ErrorCode::ProtocolVersionMismatch,
                retryable: false,
                delivery: DeliveryDisposition::ResponseReceived,
            });
        }
        invoke_checked(&self.0, request)
    }
    pub fn operational_guidance(protocol: ProtocolVersion) -> String {
        format!(
            "mgo protocol {}.{}: discover; negotiate; verify runtime-advertised capability and direction; obtain an authorized session/lease; observe; act with preconditions, bounded waits, and postconditions; cancel and clean held inputs when supported; respect takeover/fence; release; read audit summary. Never synthesize authority or blindly retry uncertain delivery.",
            protocol.major, protocol.minor
        )
    }
}

#[derive(Clone)]
pub struct ScriptAdapter<C>(pub C);
impl<C: CommonClient> ScriptAdapter<C> {
    /// Custom scripts get the same bounded, typed call as every other surface;
    /// scripts must not connect directly to platform backends.
    pub fn call(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        invoke_checked(&self.0, request)
    }
}

#[derive(Clone)]
pub struct SdkClient<C>(pub C);
impl<C: CommonClient> SdkClient<C> {
    pub fn call(
        &self,
        request: &ProtocolEnvelope<ClientRequest>,
    ) -> Result<ServerResponse, AdapterError> {
        invoke_checked(&self.0, request)
    }
}

fn local_error(code: ErrorCode) -> AdapterError {
    AdapterError {
        code,
        retryable: false,
        delivery: DeliveryDisposition::NotSent,
    }
}
fn is_mutation(request: &ClientRequest) -> bool {
    match request {
        ClientRequest::Negotiate { .. }
        | ClientRequest::DiscoverTargets { .. }
        | ClientRequest::GetAuditSummary { .. }
        | ClientRequest::GetSession { .. }
        | ClientRequest::SnapshotUiTree { .. }
        | ClientRequest::GetTargetSession { .. }
        | ClientRequest::ObserveTarget { .. } => false,
        // Peer bridge operations share one closed request variant. Runtime
        // authorization is not adapter-visible, so this fail-closed mapping
        // allows no peer operation through the read-only resource surface.
        ClientRequest::PeerBridge { .. }
        | ClientRequest::AcquireLease { .. }
        | ClientRequest::RenewLease { .. }
        | ClientRequest::ReleaseLease { .. }
        | ClientRequest::SubmitAction { .. }
        | ClientRequest::SubmitHumanAction { .. }
        | ClientRequest::Cancel { .. }
        | ClientRequest::HumanTakeover { .. }
        | ClientRequest::EmergencyFence { .. }
        | ClientRequest::ReleaseHumanGrant { .. }
        | ClientRequest::SubscribeFrames { .. }
        | ClientRequest::GrantFrameCredits { .. }
        | ClientRequest::CloseFrameSubscription { .. }
        | ClientRequest::SubmitTargetAction { .. }
        | ClientRequest::CancelTarget { .. }
        | ClientRequest::FenceTarget { .. } => true,
    }
}

/// Typed request factory keeps version/schema/request IDs explicit. It creates
/// no actor credentials, claim identity, lease, or fence authority.
pub fn envelope(
    request_id: RequestId,
    correlation_id: CorrelationId,
    payload: ClientRequest,
    version: ProtocolVersion,
) -> ProtocolEnvelope<ClientRequest> {
    let schema_version = payload.schema_version();
    ProtocolEnvelope {
        version,
        schema_version,
        request_id,
        correlation_id,
        payload,
    }
}

/// Helpers for adapters to interpret successful responses without translating
/// effects or lifecycle state into their own competing taxonomy.
pub fn response_data(response: &ServerResponse) -> Option<&ResponseData> {
    match &response.body {
        ResponseBody::Ok { data } => Some(data),
        ResponseBody::Err { .. } => None,
    }
}

/// Extract the typed, capability-filtered discovery result without translating it.
pub fn discovery_reply(response: &ServerResponse) -> Option<&DiscoveryReply> {
    match response_data(response)? {
        ResponseData::Targets { discovery } => Some(discovery),
        _ => None,
    }
}

/// Extract the typed, read-only audit projection without translating it.
pub fn audit_summary_reply(response: &ServerResponse) -> Option<&AuditSummaryReply> {
    match response_data(response)? {
        ResponseData::AuditSummary { summary } => Some(summary),
        _ => None,
    }
}

pub fn _typed_ids(_: DeviceId, _: SessionId, _: SchemaVersion) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_requires_advertised_available_record() {
        let request = SupportRequest {
            mode: "tap".into(),
            direction: Direction::Control,
            interface: Interface::Sdk,
        };
        let snapshot: CapabilitySnapshot =
            serde_json::from_str(r#"{"device_id":"d","session_id":"s","revision":1,"records":{}}"#)
                .unwrap();
        assert_eq!(
            check_support(&snapshot, &request),
            SupportResult::Unsupported {
                code: "unsupported_capability".into(),
                message: "Runtime does not advertise this mode and direction.".into()
            }
        );
    }

    #[test]
    fn resource_surface_rejects_mutation_before_dispatch() {
        use mgo_core::phase1::{
            identity::{ActorId, FenceEpoch, LeaseId},
            session::LeaseKey,
        };
        let request = ClientRequest::ReleaseLease {
            request: mgo_protocol::phase1::ReleaseLeaseRequest {
                lease: LeaseKey {
                    device_id: DeviceId::new("device-release").unwrap(),
                    session_id: SessionId::new("session-release").unwrap(),
                    lease_id: LeaseId::new("lease-release").unwrap(),
                    actor_id: ActorId::new("actor-release").unwrap(),
                    fence_epoch: FenceEpoch::new(1),
                },
            },
        };
        assert!(is_mutation(&request));
    }

    struct Echo;
    impl CommonClient for Echo {
        fn invoke(
            &self,
            request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<ServerResponse, AdapterError> {
            Ok(serde_json::from_str(&format!(r#"{{"version":{{"major":1,"minor":0}},"request_id":"{}","correlation_id":"{}","body":{{"status":"ok","data":{{"data":"unit"}}}}}}"#, request.request_id, request.correlation_id)).unwrap())
        }
    }

    #[test]
    fn all_interfaces_preserve_common_wire_semantics() {
        let payload: ClientRequest = serde_json::from_str(r#"{"op":"negotiate","params":{"request":{"client_version":{"major":1,"minor":0},"client_window":{"min":{"major":1,"minor":0},"max":{"major":1,"minor":0}}}}}"#).unwrap();
        let request = envelope(
            RequestId::new("r1").unwrap(),
            CorrelationId::new("c1").unwrap(),
            payload,
            ProtocolVersion::CURRENT,
        );
        let expected = McpAdapter(Echo).call_tool(&request).unwrap();
        assert_eq!(McpAdapter(Echo).read_resource(&request).unwrap(), expected);
        assert_eq!(
            CliAdapter(Echo).execute(&request).response.unwrap(),
            expected
        );
        assert_eq!(
            SkillAdapter(Echo)
                .run_step(&request, ProtocolVersion::CURRENT)
                .unwrap(),
            expected
        );
        assert_eq!(ScriptAdapter(Echo).call(&request).unwrap(), expected);
        assert_eq!(SdkClient(Echo).call(&request).unwrap(), expected);
    }
}
