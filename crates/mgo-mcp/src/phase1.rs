//! Additive Phase 1 MCP tool surface.
//!
//! This server is a sibling of the legacy mock server. The legacy server and
//! its twelve tools are untouched; this module exposes the frozen WP1 protocol
//! and the daemon-local phone API through the shared `mgo-harness` mapping
//! layer. It stores no claim, session, lease, fence, idempotency, audit, or
//! human authority state.

use std::{net::SocketAddr, time::Duration};

use mgo_core::phase1::error::ErrorCode;
use mgo_harness::{
    AdapterError, CommonClient, DeliveryDisposition, McpAdapter,
    phase1::{
        self, DEFAULT_PHONE_API_TIMEOUT_MS, Phase1Command, Phase1Error, Phase1Result, TcpTransport,
        UnavailableClient,
    },
};
use serde_json::{Map, Value, json};

use crate::{PROTOCOL_VERSION, SERVER_VERSION};

/// A factory creates one checked transport per call so the caller's explicit
/// timeout is honoured by both WP1 and phone API requests.
pub trait Phase1ClientFactory {
    type Client: CommonClient;

    fn make(&self, timeout: Duration) -> Result<Self::Client, AdapterError>;
}

/// Opt-in, non-production transport factory.
///
/// `MGO_PHONE_API_ADDR` is intentionally separate from the legacy
/// `MGO_DAEMON_ADDR`: the legacy mock daemon cannot parse Phase 1 envelopes or
/// phone API DTOs. The daemon's `--backend phone` ships a loopback-only
/// listener that serves the eight closed phone routes; this factory refuses a
/// non-loopback address so a misconfiguration fails closed before any I/O.
#[derive(Debug, Clone, Default)]
pub struct TcpTransportFactory {
    addr: Option<SocketAddr>,
}

impl TcpTransportFactory {
    pub fn from_env() -> Self {
        let addr = std::env::var("MGO_PHONE_API_ADDR")
            .ok()
            .and_then(|raw| raw.parse::<SocketAddr>().ok())
            .filter(|addr| addr.ip().is_loopback());
        Self { addr }
    }
}

impl Phase1ClientFactory for TcpTransportFactory {
    type Client = McpAdapter<TcpTransport>;

    fn make(&self, timeout: Duration) -> Result<Self::Client, AdapterError> {
        let Some(addr) = self.addr else {
            return Err(AdapterError {
                code: ErrorCode::BackendDisconnected,
                retryable: true,
                delivery: DeliveryDisposition::NotSent,
            });
        };
        Ok(McpAdapter(TcpTransport::new(addr, timeout)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    AwaitingInitialize,
    AwaitingInitialized,
    Ready,
}

/// JSON-RPC 2.0 stdio server for the additive Phase 1 tool set.
pub struct Phase1McpServer<F: Phase1ClientFactory> {
    factory: F,
    lifecycle: Lifecycle,
}

impl<F: Phase1ClientFactory> Phase1McpServer<F> {
    pub fn new(factory: F) -> Self {
        Self {
            factory,
            lifecycle: Lifecycle::AwaitingInitialize,
        }
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => return Some(rpc_error(Value::Null, -32700, "Parse error").to_string()),
        };
        let Some(object) = value.as_object() else {
            return Some(rpc_error(Value::Null, -32600, "Invalid Request").to_string());
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || !object
                .get("method")
                .is_some_and(|method| method.as_str().is_some())
        {
            return object
                .get("id")
                .map(|id| rpc_error(id.clone(), -32600, "Invalid Request").to_string());
        }
        let method = object["method"].as_str().unwrap();
        let Some(id) = object.get("id").cloned() else {
            // A notification never gets a response. `notifications/initialized`
            // advances the lifecycle only after `initialize` has been answered;
            // before that it is ignored rather than allowed to unlock the tools.
            if method == "notifications/initialized"
                && self.lifecycle == Lifecycle::AwaitingInitialized
            {
                self.lifecycle = Lifecycle::Ready;
            }
            return None;
        };
        if !id.is_string() && !id.is_number() && !id.is_null() {
            return Some(rpc_error(Value::Null, -32600, "Invalid Request").to_string());
        }
        let result = match method {
            "initialize" => {
                // The handshake is two-phase: `initialize` is answered, but the
                // tool routes stay gated until the client follows up with
                // `notifications/initialized`.
                self.lifecycle = Lifecycle::AwaitingInitialized;
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "mgo-phase1", "version": SERVER_VERSION}
                }))
            }
            "ping" => Ok(json!({})),
            "shutdown" => Ok(json!({})),
            "tools/list" if self.lifecycle == Lifecycle::Ready => {
                Ok(json!({"tools": phase1_tools()}))
            }
            "tools/call" if self.lifecycle == Lifecycle::Ready => {
                self.call_tool(object.get("params"))
            }
            "tools/list" | "tools/call" => Err((-32002, "Server not initialized".into())),
            _ => Err((-32601, "Method not found".into())),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
            Err((code, message)) => rpc_error(id, code, &message).to_string(),
        })
    }

    fn call_tool(&self, params: Option<&Value>) -> Result<Value, (i32, String)> {
        let params = params.ok_or((-32602, "Missing params".to_string()))?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or((-32602, "Missing tool name".to_string()))?;
        let Some(command) = command_for_tool(name) else {
            return Ok(tool_content(&unknown_tool_failure(name), true));
        };
        let mut arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let metadata = match phase1::take_prefixed_metadata(&mut arguments) {
            Ok(metadata) => metadata,
            Err(error) => {
                return Ok(tool_content(
                    &phase1::standalone_failure(
                        command,
                        None,
                        None,
                        error,
                        Some("invalid tool arguments"),
                        "mcp",
                    ),
                    true,
                ));
            }
        };
        let timeout = metadata
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or_else(|| Duration::from_millis(DEFAULT_PHONE_API_TIMEOUT_MS));
        // Capabilities are local, and Phase 1 serves no WP1 endpoint: those five
        // tools must fail closed with the specific unserved reason and must not
        // be treated as a missing phone transport.
        let result = if command == Phase1Command::Capabilities || command.is_wp1() {
            phase1::execute_surface(
                &UnavailableClient,
                command,
                &arguments,
                metadata,
                timeout,
                "mcp",
            )
        } else {
            match self.factory.make(timeout) {
                Ok(client) => {
                    phase1::execute_surface(&client, command, &arguments, metadata, timeout, "mcp")
                }
                Err(error) => phase1::standalone_failure(
                    command,
                    None,
                    None,
                    error,
                    Some("no phone API transport is configured"),
                    "mcp",
                ),
            }
        };
        Ok(tool_content(&result, result.error.is_some()))
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn tool_content(result: &Phase1Result, is_error: bool) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string(result).unwrap_or_else(|_| "{}".into())
        }],
        "isError": is_error
    })
}

fn unknown_tool_failure(name: &str) -> Phase1Result {
    let request_id = phase1::new_request_id();
    Phase1Result {
        surface: "mcp".into(),
        command: "unknown".into(),
        api_version: "1.0".into(),
        request_id: request_id.as_str().into(),
        correlation_id: request_id.as_str().into(),
        delivery: DeliveryDisposition::NotSent,
        outcome: None,
        error: Some(Phase1Error {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            message: ErrorCode::InvalidRequest.message().into(),
            detail: Some(format!("unknown tool: {name}")),
        }),
        reconciliation_hint: None,
    }
}

fn command_for_tool(name: &str) -> Option<Phase1Command> {
    Some(match name {
        "mgo_phase1_negotiate" => Phase1Command::Negotiate,
        "mgo_phase1_discover" => Phase1Command::Discover,
        "mgo_phase1_session" => Phase1Command::Session,
        "mgo_phase1_observe_ui_tree" => Phase1Command::ObserveUiTree,
        "mgo_phase1_audit_summary" => Phase1Command::AuditSummary,
        "mgo_phase1_claim_open" => Phase1Command::Phone(phase1::PhoneApiRoute::ClaimOpen),
        "mgo_phase1_submit_ai" => Phase1Command::Phone(phase1::PhoneApiRoute::SubmitAi),
        "mgo_phase1_dispatch_next" => Phase1Command::Phone(phase1::PhoneApiRoute::DispatchNext),
        "mgo_phase1_human_takeover" => Phase1Command::Phone(phase1::PhoneApiRoute::HumanTakeover),
        "mgo_phase1_submit_human" => Phase1Command::Phone(phase1::PhoneApiRoute::SubmitHuman),
        "mgo_phase1_release_human_grant" => {
            Phase1Command::Phone(phase1::PhoneApiRoute::ReleaseHumanGrant)
        }
        "mgo_phase1_emergency_fence" => Phase1Command::Phone(phase1::PhoneApiRoute::EmergencyFence),
        "mgo_phase1_recover" => Phase1Command::Phone(phase1::PhoneApiRoute::Recover),
        "mgo_phase1_capabilities" => Phase1Command::Capabilities,
        _ => return None,
    })
}

fn string_property(description: &str) -> Value {
    json!({"type":"string","minLength":1,"maxLength":128,"description":description})
}

fn integer_property(minimum: u64) -> Value {
    json!({"type":"integer","minimum":minimum})
}

fn version_property() -> Value {
    json!({
        "type":"object",
        "description":"WP1 protocol version. This release targets 1.0.",
        "properties":{
            "major":{"type":"integer","minimum":1},
            "minor":{"type":"integer","minimum":0}
        },
        "required":["major","minor"],
        "additionalProperties":false
    })
}

fn api_version_property() -> Value {
    json!({
        "type":"string",
        "enum":["1",mgo_harness::phase1::PHONE_API_VERSION],
        "description":"Daemon-local phone API version; legacy actions also accept 1."
    })
}

fn metadata_properties() -> Vec<(&'static str, Value)> {
    vec![
        (
            "mgo_request_id",
            json!({
                "type":"string","minLength":1,"maxLength":128,
                "pattern":"^[A-Za-z0-9-_.:]+$",
                "description":"Optional caller request identity. Omit to let the surface generate one."
            }),
        ),
        (
            "mgo_correlation_id",
            json!({
                "type":"string","minLength":1,"maxLength":128,
                "pattern":"^[A-Za-z0-9-_.:]+$",
                "description":"Optional correlation identity. Defaults to the request id."
            }),
        ),
        (
            "mgo_timeout_ms",
            json!({
                "type":"integer","minimum":1,"maximum":30000,
                "description":"Transport timeout. Phone API calls are capped at 10000 ms."
            }),
        ),
    ]
}

fn actor_property() -> Value {
    json!({
        "type":"object",
        "description":"AiActorWire. The human phone route never accepts an AI-only actor.",
        "properties":{
            "actor_class":{"type":"string","const":"ai_or_untrusted_same_user"},
            "actor_id":string_property("Opaque actor identity."),
            "harness":{
                "type":"object",
                "properties":{
                    "name":string_property("Harness name."),
                    "run_id":string_property("Harness run id.")
                },
                "required":["name","run_id"],
                "additionalProperties":false
            }
        },
        "required":["actor_class","actor_id"],
        "additionalProperties":false
    })
}

fn authority_scope_property() -> Value {
    json!({
        "type":"object",
        "description":"AuthorityScopeWire. device_id must not be the legacy local identity.",
        "properties":{
            "target_lineage_id":string_property("Target lineage id."),
            "target_id":string_property("Target id."),
            "target_kind":{"type":"string","enum":["desktop_app","connected_phone","phone_app_surface"]},
            "deployment_mode":{"type":"string","enum":["desktop_installation","mobile_embedded"]},
            "control_direction":{"type":"string","enum":["local_desktop","connected_phone","local_phone","connected_computer"]},
            "device_id":{"type":["string","null"],"maxLength":128},
            "app_id":{"type":["string","null"],"maxLength":128},
            "surface_id":{"type":["string","null"],"maxLength":128},
            "origin_peer_id":{"type":["string","null"],"maxLength":128},
            "pairing_id":{"type":["string","null"],"maxLength":128},
            "remote_principal_id":{"type":["string","null"],"maxLength":128},
            "remote_session_generation":{"type":["integer","null"],"minimum":1}
        },
        "required":["target_lineage_id","target_id","target_kind","deployment_mode","control_direction"],
        "additionalProperties":false
    })
}

fn action_property() -> Value {
    json!({
        "type":"object",
        "description":"ActionPayloadWire. Device-level actions only; never desktop coordinates or host input.",
        "oneOf":[
            {"type":"object","required":["action","params"],"properties":{"action":{"const":"tap"},"params":{"type":"object","required":["x","y"],"properties":{"x":integer_property(0),"y":integer_property(0)}},"additionalProperties":false}},
            {"type":"object","required":["action","params"],"properties":{"action":{"const":"swipe"},"params":{"type":"object","required":["x1","y1","x2","y2"],"properties":{"x1":integer_property(0),"y1":integer_property(0),"x2":integer_property(0),"y2":integer_property(0)}},"additionalProperties":false}},
            {"type":"object","required":["action","params"],"properties":{"action":{"const":"input_text"},"params":{"type":"object","required":["text"],"properties":{"text":{"type":"string","maxLength":65536}},"additionalProperties":false},"additionalProperties":false}},
            {"type":"object","required":["action","params"],"properties":{"action":{"const":"press_key"},"params":{"type":"object","required":["key"],"properties":{"key":{"type":"string","maxLength":64}},"additionalProperties":false},"additionalProperties":false}},
            {"type":"object","required":["action","params"],"properties":{"action":{"const":"ui_reference"},"params":{"type":"object","required":["reference","expected_revision"],"properties":{"reference":{"type":"object","required":["device_id","session_id","tree_id","revision","node_id","expires_at_ms"],"properties":{"device_id":string_property("Device id."),"session_id":string_property("Session id."),"tree_id":string_property("Tree id."),"revision":integer_property(1),"node_id":string_property("Node id."),"expires_at_ms":integer_property(1)},"additionalProperties":false},"expected_revision":integer_property(1)},"additionalProperties":false}},"additionalProperties":false}
        ],
        "additionalProperties":false
    })
}

fn predicate_array_property() -> Value {
    json!({
        "type":"array",
        "description":"ActionPreconditionWire[] or ActionPostconditionWire[]; each entry is {predicate: ObservationPredicateWire}.",
        "items":{
            "type":"object",
            "properties":{
                "predicate":{
                    "type":"object",
                    "properties":{
                        "predicate":{"type":"string","enum":["target_available","app_foreground","surface_focused","ui_reference_present","ui_reference_enabled","permission_granted"]},
                        "app_id":{"type":"string"},
                        "surface_id":{"type":"string"},
                        "capability_id":{"type":"string"},
                        "reference":{"type":"object"}
                    },
                    "required":["predicate"],
                    "additionalProperties":false
                }
            },
            "required":["predicate"],
            "additionalProperties":false
        }
    })
}

fn credential_property() -> Value {
    json!({
        "type":"object",
        "description":"HumanTakeoverCredentialWire. Supply a runtime-issued credential only; never fabricate one and never log it.",
        "properties":{
            "credential_id":string_property("Runtime-issued credential id."),
            "issuer":string_property("Credential issuer."),
            "subject_actor_id":string_property("Credential subject actor."),
            "nonce":string_property("Runtime-issued nonce."),
            "device_id":string_property("Device id."),
            "session_id":string_property("Session id."),
            "claim_id":string_property("Claim id."),
            "claim_epoch":integer_property(1),
            "os_user_id":string_property("OS user id from the runtime-issued credential."),
            "os_session_id":string_property("OS session id from the runtime-issued credential."),
            "issued_at_ms":integer_property(1),
            "expires_at_ms":integer_property(1),
            "scope":{
                "type":"object",
                "properties":{"allowed_actions":{"type":"array","items":{"type":"string","enum":["tap","swipe","input_text","press_key","ui_reference","release"]}}},
                "required":["allowed_actions"],
                "additionalProperties":false
            },
            "proof":{
                "type":"object",
                "properties":{
                    "kind":{"type":"string","enum":["broker_signature","os_attestation"]},
                    "key_id":{"type":"string"},
                    "signature":{"type":"string"},
                    "method":{"type":"string"},
                    "attestation":{"type":"string"}
                },
                "required":["kind"],
                "additionalProperties":false
            }
        },
        "required":["credential_id","issuer","subject_actor_id","nonce","device_id","session_id","claim_id","claim_epoch","os_user_id","os_session_id","issued_at_ms","expires_at_ms","scope","proof"],
        "additionalProperties":false
    })
}

fn tool(
    name: &str,
    description: &str,
    mut properties: Map<String, Value>,
    required: Value,
) -> Value {
    for (key, value) in metadata_properties() {
        properties.insert(key.to_string(), value);
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }
    })
}

fn map_of(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    map
}

/// The complete additive Phase 1 tool set. Keep this in sync with
/// [`phase1::SURFACE_TOOLS`] and the CLI command parser.
pub fn phase1_tools() -> Vec<Value> {
    vec![
        tool(
            "mgo_phase1_negotiate",
            "Negotiate the frozen WP1 protocol version and compatibility window.",
            map_of(vec![
                ("version", version_property()),
                ("client_version", version_property()),
                (
                    "client_window",
                    json!({"type":"object","properties":{"min":version_property(),"max":version_property()},"required":["min","max"],"additionalProperties":false}),
                ),
            ]),
            json!(["version", "client_version", "client_window"]),
        ),
        tool(
            "mgo_phase1_discover",
            "Discover targets the caller is authorized to observe.",
            map_of(vec![
                ("version", version_property()),
                (
                    "actor",
                    json!({"type":"object","properties":{"actor_id":string_property("Opaque actor id."),"actor_class":{"type":"string","enum":["human_broker_verified","ai_or_untrusted_same_user"]},"os_user_id":{"type":"string"},"os_session_id":{"type":"string"},"harness":{"type":"object"}},"required":["actor_id","actor_class"],"additionalProperties":false}),
                ),
                ("include_unavailable", json!({"type":"boolean"})),
                ("limit", integer_property(1)),
            ]),
            json!(["version", "actor", "include_unavailable", "limit"]),
        ),
        tool(
            "mgo_phase1_session",
            "Read a session by opaque device id.",
            map_of(vec![
                ("version", version_property()),
                (
                    "device_id",
                    string_property("Opaque device id; local is rejected."),
                ),
            ]),
            json!(["version", "device_id"]),
        ),
        tool(
            "mgo_phase1_observe_ui_tree",
            "Read a bounded UI-tree snapshot. Observation never grants authority.",
            map_of(vec![
                ("version", version_property()),
                (
                    "device_id",
                    string_property("Opaque device id; local is rejected."),
                ),
                ("session_id", string_property("Opaque session id.")),
                (
                    "cache_policy",
                    json!({"type":"object","properties":{"maximum_ttl_ms":integer_property(1),"maximum_snapshots":integer_property(1),"persist_node_text":{"type":"boolean","const":false}},"required":["maximum_ttl_ms","maximum_snapshots","persist_node_text"],"additionalProperties":false}),
                ),
            ]),
            json!(["version", "device_id", "session_id", "cache_policy"]),
        ),
        tool(
            "mgo_phase1_audit_summary",
            "Read the daemon-owned audit summary for an actor and optional operation.",
            map_of(vec![
                ("version", version_property()),
                (
                    "actor",
                    json!({"type":"object","properties":{"actor_id":string_property("Opaque actor id."),"actor_class":{"type":"string","enum":["human_broker_verified","ai_or_untrusted_same_user"]},"os_user_id":{"type":"string"},"os_session_id":{"type":"string"},"harness":{"type":"object"}},"required":["actor_id","actor_class"],"additionalProperties":false}),
                ),
                ("operation_id", string_property("Optional operation id.")),
                ("limit", integer_property(1)),
            ]),
            json!(["version", "actor", "limit"]),
        ),
        tool(
            "mgo_phase1_claim_open",
            "Open a device claim through the daemon phone API. The surface owns no claim state.",
            map_of(vec![
                ("api_version", api_version_property()),
                (
                    "device_id",
                    string_property("Opaque device id; local is rejected."),
                ),
                ("session_id", string_property("Opaque session id.")),
                ("claim_id", string_property("Opaque claim id.")),
                ("actor_id", string_property("Opaque actor id.")),
                ("daemon_instance_id", string_property("Daemon instance id.")),
                ("os_user_id", string_property("OS user id.")),
                ("os_session_id", string_property("OS session id.")),
                ("transport_generation", integer_property(1)),
                ("fence_epoch", integer_property(1)),
                ("session_generation", integer_property(1)),
                ("capability_revision", integer_property(1)),
                (
                    "backend_exclusivity",
                    json!({
                        "type":"object",
                        "description":"EvidenceReferenceWire. The daemon validates the hash and rejects an observation timestamp ahead of its own clock.",
                        "properties":{
                            "evidence_id":string_property("Evidence id."),
                            "kind":{"type":"string","enum":["official_source","mock_contract","named_device","recurring_regression","host_integration","release"]},
                            "source":string_property("Evidence source."),
                            "source_version":string_property("Evidence source version."),
                            "observed_at_ms":integer_property(1),
                            "hash":string_property("Lowercase SHA-256 hex digest of the evidence."),
                            "interpretation":string_property("Evidence interpretation.")
                        },
                        "required":["evidence_id","kind","source","source_version","observed_at_ms","hash","interpretation"],
                        "additionalProperties":false
                    }),
                ),
            ]),
            json!([
                "api_version",
                "device_id",
                "session_id",
                "claim_id",
                "actor_id",
                "daemon_instance_id",
                "os_user_id",
                "os_session_id",
                "transport_generation",
                "fence_epoch",
                "session_generation",
                "capability_revision",
                "backend_exclusivity"
            ]),
        ),
        tool(
            "mgo_phase1_submit_ai",
            "Submit an AI action with an idempotency key. A duplicate terminal result is returned by the daemon; the surface never retries.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("operation_id", string_property("Opaque operation id.")),
                (
                    "device_id",
                    string_property("Opaque device id; local is rejected."),
                ),
                ("authority_scope", authority_scope_property()),
                ("target_id", string_property("Target id.")),
                ("surface_id", string_property("Optional surface id.")),
                ("session_id", string_property("Session id.")),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
                ("fence_epoch", integer_property(1)),
                ("actor", actor_property()),
                ("action", action_property()),
                ("preconditions", predicate_array_property()),
                (
                    "wait_predicate",
                    json!({"type":"object","properties":{"predicate":{"type":"object"},"timeout_ms":integer_property(1),"poll_interval_ms":integer_property(1),"on_timeout":{"type":"string","enum":["fail","cancel_queued","preserve_unknown_if_dispatched"]}},"required":["predicate","timeout_ms","poll_interval_ms","on_timeout"],"additionalProperties":false}),
                ),
                ("postconditions", predicate_array_property()),
                (
                    "held_inputs",
                    json!({"type":"array","items":{"type":"object","properties":{"kind":{"type":"string","enum":["key","button","pointer_button","gesture","temporary_modal","temporary_session"]},"cleanup_timeout_ms":integer_property(1)},"required":["kind","cleanup_timeout_ms"],"additionalProperties":false}}),
                ),
                (
                    "deadline",
                    json!({"type":"object","properties":{"clock_id":string_property("Daemon monotonic clock id."),"millis":integer_property(1)},"required":["clock_id","millis"],"additionalProperties":false}),
                ),
                (
                    "timeout_ms",
                    json!({"type":"integer","minimum":1,"maximum":10000}),
                ),
                (
                    "idempotency_key",
                    string_property(
                        "Stable idempotency key owned by the caller and enforced by the daemon.",
                    ),
                ),
                (
                    "request_id",
                    string_property(
                        "Operation request id; adopted as the surface request id when mgo_request_id is omitted.",
                    ),
                ),
                (
                    "correlation_id",
                    string_property(
                        "Operation correlation id; adopted when mgo_correlation_id is omitted.",
                    ),
                ),
                (
                    "cancellation_token",
                    string_property("Optional cancellation token."),
                ),
            ]),
            json!([
                "api_version",
                "operation_id",
                "device_id",
                "authority_scope",
                "target_id",
                "session_id",
                "claim_id",
                "claim_epoch",
                "fence_epoch",
                "actor",
                "action",
                "preconditions",
                "postconditions",
                "held_inputs",
                "deadline",
                "timeout_ms",
                "idempotency_key",
                "request_id",
                "correlation_id"
            ]),
        ),
        tool(
            "mgo_phase1_dispatch_next",
            "Dispatch the next daemon-admitted operation. This is the only dispatch entry point.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
        tool(
            "mgo_phase1_human_takeover",
            "Request human takeover with a runtime-issued credential. AI action stops immediately. Phase 1: the route is served but cannot succeed — no phone human credential provider exists, so once it reaches credential verification it is refused with broker_unavailable (earlier prerequisite failures are refused with their own codes) and no grant is issued.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("actor", actor_property()),
                ("credential", credential_property()),
            ]),
            json!(["api_version", "actor", "credential"]),
        ),
        tool(
            "mgo_phase1_submit_human",
            "Submit a human action under a runtime-issued grant. The surface creates no grant or counter. Phase 1: the route is served but cannot succeed — no grant can exist in this lane, so it is refused with human_action_not_authorized once a session is present (with no session the code is stale_session).",
            map_of(vec![
                ("api_version", api_version_property()),
                ("operation_id", string_property("Operation id.")),
                (
                    "idempotency_key",
                    string_property("Stable idempotency key."),
                ),
                (
                    "grant_id",
                    string_property("Runtime-issued human grant id."),
                ),
                (
                    "device_id",
                    string_property("Device id; local is rejected."),
                ),
                ("session_id", string_property("Session id.")),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
                ("expected_fence_epoch", integer_property(1)),
                ("action", action_property()),
            ]),
            json!([
                "api_version",
                "operation_id",
                "idempotency_key",
                "grant_id",
                "device_id",
                "session_id",
                "claim_id",
                "claim_epoch",
                "expected_fence_epoch",
                "action"
            ]),
        ),
        tool(
            "mgo_phase1_release_human_grant",
            "Release a runtime-issued human grant. The daemon remains the only grant authority. Phase 1: the route is served but cannot succeed — no grant can exist in this lane, so it is refused with human_action_not_authorized once a session is present (with no session the code is stale_session).",
            map_of(vec![
                ("api_version", api_version_property()),
                ("grant_id", string_property("Runtime-issued grant id.")),
            ]),
            json!(["api_version", "grant_id"]),
        ),
        tool(
            "mgo_phase1_emergency_fence",
            "Advance the daemon-owned emergency fence and stop AI action.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("actor", actor_property()),
                (
                    "device_id",
                    string_property("Device id; local is rejected."),
                ),
                ("session_id", string_property("Session id.")),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
            ]),
            json!([
                "api_version",
                "actor",
                "device_id",
                "session_id",
                "claim_id",
                "claim_epoch"
            ]),
        ),
        tool(
            "mgo_phase1_recover",
            "Recover the daemon runtime at its existing admission boundary.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
        tool(
            "mgo_phase1_capabilities",
            "Report the stable Phase 1 tool set, source-level platform support, and missing production pieces.",
            Map::new(),
            json!([]),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoTransport;

    impl Phase1ClientFactory for NoTransport {
        type Client = McpAdapter<TcpTransport>;

        fn make(&self, _timeout: Duration) -> Result<Self::Client, AdapterError> {
            Err(AdapterError {
                code: ErrorCode::BackendDisconnected,
                retryable: true,
                delivery: DeliveryDisposition::NotSent,
            })
        }
    }

    fn line(server: &mut Phase1McpServer<NoTransport>, value: Value) -> Value {
        serde_json::from_str(&server.handle_line(&value.to_string()).unwrap()).unwrap()
    }

    #[test]
    fn phase1_tool_inventory_is_closed_and_matches_capability_report() {
        let tools = phase1_tools();
        assert_eq!(tools.len(), 14);
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, phase1::SURFACE_TOOLS);
        for tool in tools {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
    }

    #[test]
    fn capabilities_need_no_transport_and_always_have_a_request_id() {
        let mut server = Phase1McpServer::new(NoTransport);
        line(
            &mut server,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        );
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let called = line(
            &mut server,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"mgo_phase1_capabilities","arguments":{}}
            }),
        );
        assert_eq!(called["result"]["isError"], false);
        let text = called["result"]["content"][0]["text"].as_str().unwrap();
        let result: Value = serde_json::from_str(text).unwrap();
        assert!(!result["request_id"].as_str().unwrap().is_empty());
        assert_eq!(result["outcome"]["tools"].as_array().unwrap().len(), 14);
    }

    #[test]
    fn missing_transport_is_not_sent_and_never_reported_as_success() {
        let mut server = Phase1McpServer::new(NoTransport);
        line(
            &mut server,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        );
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let called = line(
            &mut server,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"mgo_phase1_dispatch_next","arguments":{"api_version":"1"}}
            }),
        );
        assert_eq!(called["result"]["isError"], true);
        let text = called["result"]["content"][0]["text"].as_str().unwrap();
        let result: Value = serde_json::from_str(text).unwrap();
        assert_eq!(result["delivery"], "not_sent");
        assert_eq!(result["error"]["code"], "backend_disconnected");
    }

    #[test]
    fn tools_require_the_complete_initialization_handshake() {
        let mut server = Phase1McpServer::new(NoTransport);
        // A notification alone must not unlock the tools.
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let notification_only = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        );
        assert_eq!(notification_only["error"]["code"], -32002);

        // `initialize` alone must not unlock them either.
        let initialized = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":2,"method":"initialize"}),
        );
        assert!(initialized.get("result").is_some());
        let before_notification = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
        );
        assert_eq!(before_notification["error"]["code"], -32002);
        let before_notification_call = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mgo_phase1_capabilities","arguments":{}}}),
        );
        assert_eq!(before_notification_call["error"]["code"], -32002);

        // `initialize` followed by `notifications/initialized` is the
        // documented handshake, and only then do the tools become available.
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let listed = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}),
        );
        assert!(listed.get("result").is_some());
    }
}
