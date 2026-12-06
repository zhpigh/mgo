//! Additive desktop-direction MCP tool surface (Direction A).
//!
//! This is a sibling of the Phase 1 phone server, selected by `--desktop`. It
//! exposes the twelve `mgo_desktop_*` tools through the shared `mgo-harness`
//! desktop mapping. The phone `--phase1` server and the legacy mock server are
//! untouched, and this server stores no claim, session, lease, fence,
//! idempotency, audit, or human authority state.

use std::{net::SocketAddr, time::Duration};

use mgo_core::phase1::error::ErrorCode;
use mgo_harness::{
    AdapterError, CommonClient, DeliveryDisposition, McpAdapter,
    desktop::{
        self, DesktopApiRoute, DesktopTcpTransport, MAX_DESKTOP_API_TIMEOUT_MS,
        SURFACE_DESKTOP_TOOLS,
    },
    phase1::{self, Phase1Result},
};
use serde_json::{Map, Value, json};

use crate::{PROTOCOL_VERSION, SERVER_VERSION};

/// A factory creates one desktop transport per call so the caller's explicit
/// timeout is honoured.
pub trait DesktopClientFactory {
    type Client: CommonClient;

    fn make(&self, timeout: Duration) -> Result<Self::Client, AdapterError>;
}

/// Opt-in desktop transport factory. `MGO_DESKTOP_API_ADDR` is separate from
/// `MGO_PHONE_API_ADDR`; there is no fallback between the two.
#[derive(Debug, Clone, Default)]
pub struct DesktopTcpTransportFactory {
    addr: Option<SocketAddr>,
}

impl DesktopTcpTransportFactory {
    pub fn from_env() -> Self {
        let addr = std::env::var("MGO_DESKTOP_API_ADDR")
            .ok()
            .and_then(|raw| raw.parse::<SocketAddr>().ok())
            .filter(|addr| addr.ip().is_loopback());
        Self { addr }
    }
}

impl DesktopClientFactory for DesktopTcpTransportFactory {
    type Client = McpAdapter<DesktopTcpTransport>;

    fn make(&self, timeout: Duration) -> Result<Self::Client, AdapterError> {
        let Some(addr) = self.addr else {
            return Err(AdapterError {
                code: ErrorCode::BackendDisconnected,
                retryable: true,
                delivery: DeliveryDisposition::NotSent,
            });
        };
        Ok(McpAdapter(DesktopTcpTransport::new(addr, timeout)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    AwaitingInitialize,
    AwaitingInitialized,
    Ready,
}

/// JSON-RPC 2.0 stdio server for the desktop tool set.
pub struct DesktopMcpServer<F: DesktopClientFactory> {
    factory: F,
    lifecycle: Lifecycle,
}

impl<F: DesktopClientFactory> DesktopMcpServer<F> {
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
                self.lifecycle = Lifecycle::AwaitingInitialized;
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "mgo-desktop", "version": SERVER_VERSION}
                }))
            }
            "ping" => Ok(json!({})),
            "shutdown" => Ok(json!({})),
            "tools/list" if self.lifecycle == Lifecycle::Ready => {
                Ok(json!({"tools": desktop_tools()}))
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
        let Some(route) = DesktopApiRoute::from_tool(name) else {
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
                    &desktop::standalone_desktop_failure(
                        route,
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
            .unwrap_or_else(|| Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS));
        let result = match self.factory.make(timeout) {
            Ok(client) => desktop::execute_desktop_surface(
                &client, route, &arguments, metadata, timeout, "mcp",
            ),
            Err(error) => desktop::standalone_desktop_failure(
                route,
                None,
                None,
                error,
                Some("no desktop API transport is configured"),
                "mcp",
            ),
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
        api_version: desktop::DESKTOP_API_VERSION.into(),
        request_id: request_id.as_str().into(),
        correlation_id: request_id.as_str().into(),
        delivery: DeliveryDisposition::NotSent,
        outcome: None,
        error: Some(phase1::Phase1Error {
            code: ErrorCode::InvalidRequest,
            retryable: false,
            message: ErrorCode::InvalidRequest.message().into(),
            detail: Some(format!("unknown desktop tool: {name}")),
        }),
        reconciliation_hint: None,
    }
}

fn string_property(description: &str) -> Value {
    json!({"type":"string","minLength":1,"maxLength":128,"description":description})
}

fn integer_property(minimum: u64) -> Value {
    json!({"type":"integer","minimum":minimum})
}

fn api_version_property() -> Value {
    json!({
        "type":"string",
        "const":"1",
        "description":"Daemon-local desktop API version. Must be 1."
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
                "type":"integer","minimum":1,"maximum":MAX_DESKTOP_API_TIMEOUT_MS,
                "description":"Transport timeout. Desktop API calls are capped at 10000 ms."
            }),
        ),
    ]
}

fn scope_property() -> Value {
    json!({
        "type":"object",
        "description":"Desktop-only authority scope: lineage, target and local app. No device_id and no direction selector.",
        "properties":{
            "target_lineage_id":string_property("Stable target lineage id."),
            "target_id":string_property("Logical desktop target id."),
            "app_id":string_property("Local application id.")
        },
        "required":["target_lineage_id","target_id","app_id"],
        "additionalProperties":false
    })
}

fn binding_property() -> Value {
    json!({
        "type":"object",
        "description":"DesktopBackendBindingWire. The daemon stamps no caller clock here.",
        "properties":{
            "authority_scope":scope_property(),
            "session_id":string_property("Desktop session id."),
            "daemon_boot_id":string_property("Daemon boot id."),
            "daemon_instance_id":string_property("Daemon instance id."),
            "backend_instance_id":string_property("Backend instance id."),
            "transport_generation":integer_property(1)
        },
        "required":["authority_scope","session_id","daemon_boot_id","daemon_instance_id","backend_instance_id","transport_generation"],
        "additionalProperties":false
    })
}

fn evidence_property() -> Value {
    json!({
        "type":"object",
        "description":"EvidenceReferenceWire. It is caller-supplied evidence and never elevates the host capability matrix.",
        "properties":{
            "evidence_id":string_property("Evidence id."),
            "kind":{"type":"string","enum":["official_source","mock_contract","named_device","recurring_regression","host_integration","release"]},
            "source":string_property("Evidence source."),
            "source_version":string_property("Evidence source version."),
            "observed_at_ms":integer_property(1),
            "hash":{"type":"string","pattern":"^[0-9a-f]{64}$","description":"Lowercase SHA-256 hex."},
            "interpretation":{"type":"string","minLength":1,"maxLength":4096}
        },
        "required":["evidence_id","kind","source","source_version","observed_at_ms","hash","interpretation"],
        "additionalProperties":false
    })
}

fn allowed_actions_property() -> Value {
    json!({
        "type":"array",
        "items":{"type":"string","enum":["observe","act","cancel","transfer","human_takeover","emergency_fence"]},
        "minItems":1
    })
}

fn action_property() -> Value {
    json!({
        "type":"object",
        "description":"DesktopActionWire. These are desktop screen coordinates, which are correct only on the desktop direction and are never sent to the phone direction.",
        "oneOf":[
            {"type":"object","required":["action","x","y"],"properties":{"action":{"const":"tap"},"x":integer_property(0),"y":integer_property(0)},"additionalProperties":false},
            {"type":"object","required":["action","x1","y1","x2","y2"],"properties":{"action":{"const":"swipe"},"x1":integer_property(0),"y1":integer_property(0),"x2":integer_property(0),"y2":integer_property(0)},"additionalProperties":false},
            {"type":"object","required":["action","text"],"properties":{"action":{"const":"input_text"},"text":{"type":"string","maxLength":65536}},"additionalProperties":false},
            {"type":"object","required":["action","key"],"properties":{"action":{"const":"press_key"},"key":{"type":"string","maxLength":64}},"additionalProperties":false},
            {"type":"object","required":["action"],"properties":{"action":{"const":"ui_reference"},"reference":{"type":"object"},"expected_revision":integer_property(1)},"additionalProperties":false}
        ],
        "additionalProperties":false
    })
}

fn lease_operation_property() -> Value {
    json!({
        "type":"object",
        "description":"Lease operation. The daemon owns lease state.",
        "oneOf":[
            {"type":"object","required":["operation","lease_id","ttl_ms","allowed_actions"],"properties":{"operation":{"const":"issue"},"lease_id":string_property("Lease id."),"ttl_ms":integer_property(1),"allowed_actions":allowed_actions_property()},"additionalProperties":false},
            {"type":"object","required":["operation","lease_id","ttl_ms"],"properties":{"operation":{"const":"renew"},"lease_id":string_property("Lease id."),"ttl_ms":integer_property(1)},"additionalProperties":false},
            {"type":"object","required":["operation","lease_id"],"properties":{"operation":{"const":"release"},"lease_id":string_property("Lease id.")},"additionalProperties":false}
        ],
        "additionalProperties":false
    })
}

fn trigger_property() -> Value {
    json!({
        "type":"string",
        "enum":["claim_lost","lease_expired","human_takeover","emergency_fence","physical_intervention","session_recovery","backend_failure","transport_changed","permission_lost","shutdown"],
        "description":"Only emergency_fence is accepted. Every other trigger is refused with its own stable reason."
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

/// The complete desktop tool set. Keep this in sync with
/// [`desktop::SURFACE_DESKTOP_TOOLS`] and the CLI command parser.
pub fn desktop_tools() -> Vec<Value> {
    let _ = SURFACE_DESKTOP_TOOLS;
    vec![
        tool(
            "mgo_desktop_capabilities",
            "Read the bound desktop host's capability matrix, store durability, and Phase 1 limitations. Human takeover over this API is always false.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
        tool(
            "mgo_desktop_status",
            "Read the desktop authority status and a compact host summary.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
        tool(
            "mgo_desktop_audit_summary",
            "Read redacted desktop authority audit records and API refusals for an actor and optional operation.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("actor_id", string_property("Opaque actor id.")),
                ("operation_id", string_property("Optional operation id.")),
                ("limit", integer_property(1)),
            ]),
            json!(["api_version", "actor_id", "limit"]),
        ),
        tool(
            "mgo_desktop_connect",
            "Open a desktop claim through the one DesktopAuthorityRuntime. The surface owns no claim state.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("claim_id", string_property("Claim id.")),
                ("actor_id", string_property("Opaque actor id.")),
                ("allowed_actions", allowed_actions_property()),
                (
                    "capability_evidence_hash",
                    json!({"type":"string","pattern":"^[0-9a-f]{64}$","description":"Lowercase SHA-256 hex."}),
                ),
                ("backend_exclusivity", evidence_property()),
                ("requested_claim_ttl_ms", integer_property(1)),
            ]),
            json!([
                "api_version",
                "binding",
                "claim_id",
                "actor_id",
                "allowed_actions",
                "capability_evidence_hash",
                "backend_exclusivity",
                "requested_claim_ttl_ms"
            ]),
        ),
        tool(
            "mgo_desktop_activate",
            "Activate the desktop claim/session through the shared runtime.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
                ("fence_epoch", integer_property(1)),
            ]),
            json!([
                "api_version",
                "binding",
                "claim_id",
                "claim_epoch",
                "fence_epoch"
            ]),
        ),
        tool(
            "mgo_desktop_lease",
            "Issue, renew or release a desktop lease through the shared runtime.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
                ("fence_epoch", integer_property(1)),
                ("operation", lease_operation_property()),
            ]),
            json!([
                "api_version",
                "binding",
                "claim_id",
                "claim_epoch",
                "fence_epoch",
                "operation"
            ]),
        ),
        tool(
            "mgo_desktop_submit",
            "Submit and dispatch one desktop action through the shared runtime. Desktop screen coordinates are correct here; the daemon derives the envelope and hashes and owns the idempotency key scope.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("session_generation", integer_property(1)),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
                ("fence_epoch", integer_property(1)),
                (
                    "actor",
                    json!({"type":"object","properties":{"actor_id":string_property("Opaque actor id."),"harness":{"type":"object","properties":{"name":string_property("Harness name."),"run_id":string_property("Harness run id.")},"required":["name","run_id"],"additionalProperties":false}},"required":["actor_id"],"additionalProperties":false}),
                ),
                ("action", action_property()),
                ("operation_id", string_property("UUID-shaped operation id.")),
                (
                    "idempotency_key",
                    string_property("Stable caller-owned idempotency key."),
                ),
            ]),
            json!([
                "api_version",
                "binding",
                "session_generation",
                "claim_id",
                "claim_epoch",
                "fence_epoch",
                "actor",
                "action",
                "operation_id",
                "idempotency_key"
            ]),
        ),
        tool(
            "mgo_desktop_heartbeat",
            "Renew the desktop claim through the shared runtime.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("claim_id", string_property("Claim id.")),
                ("claim_epoch", integer_property(1)),
            ]),
            json!(["api_version", "binding", "claim_id", "claim_epoch"]),
        ),
        tool(
            "mgo_desktop_fence",
            "Fence the desktop session. Only trigger=emergency_fence is accepted; every other trigger is refused explicitly.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
                ("expected_fence_epoch", integer_property(1)),
                ("next_fence_epoch", integer_property(1)),
                ("trigger", trigger_property()),
            ]),
            json!([
                "api_version",
                "binding",
                "expected_fence_epoch",
                "next_fence_epoch",
                "trigger"
            ]),
        ),
        tool(
            "mgo_desktop_human_takeover",
            "Always refused. Phase 1 has no desktop human credential and this API does not grant human identity. The call returns human_action_not_authorized with reason desktop_human_takeover_not_available.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
        tool(
            "mgo_desktop_release",
            "Release the desktop session and fence its queued work through the shared runtime.",
            map_of(vec![
                ("api_version", api_version_property()),
                ("binding", binding_property()),
            ]),
            json!(["api_version", "binding"]),
        ),
        tool(
            "mgo_desktop_recover",
            "Ask the daemon to recover the desktop authority after a restart. This is a daemon authority transition, not a local reset.",
            map_of(vec![("api_version", api_version_property())]),
            json!(["api_version"]),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use mgo_protocol::phase1::{ClientRequest, ProtocolEnvelope};

    use super::*;

    type Calls = Arc<Mutex<Vec<(DesktopApiRoute, Vec<u8>)>>>;

    struct RefusingClient {
        calls: Calls,
    }

    impl CommonClient for RefusingClient {
        fn invoke(
            &self,
            _request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<mgo_protocol::phase1::ServerResponse, AdapterError> {
            Err(AdapterError {
                code: ErrorCode::UnsupportedCapability,
                retryable: false,
                delivery: DeliveryDisposition::NotSent,
            })
        }

        fn invoke_desktop_route(
            &self,
            route: DesktopApiRoute,
            request: &[u8],
            _timeout: Duration,
        ) -> Result<Vec<u8>, AdapterError> {
            self.calls.lock().unwrap().push((route, request.to_vec()));
            Ok(serde_json::to_vec(&json!({
                "api_version": desktop::DESKTOP_API_VERSION,
                "error": {
                    "code": "human_action_not_authorized",
                    "retryable": false,
                    "message": "This surface does not grant human identity.",
                    "reason": "desktop_human_takeover_not_available"
                }
            }))
            .unwrap())
        }
    }

    struct RefusingFactory {
        calls: Calls,
    }

    impl DesktopClientFactory for RefusingFactory {
        type Client = RefusingClient;

        fn make(&self, _timeout: Duration) -> Result<Self::Client, AdapterError> {
            Ok(RefusingClient {
                calls: self.calls.clone(),
            })
        }
    }

    fn ready<F: DesktopClientFactory>(server: &mut DesktopMcpServer<F>) {
        let initialize = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            .unwrap();
        let initialize: Value = serde_json::from_str(&initialize).unwrap();
        assert_eq!(initialize["result"]["serverInfo"]["name"], "mgo-desktop");
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
    }

    fn call<F: DesktopClientFactory>(
        server: &mut DesktopMcpServer<F>,
        name: &str,
        args: Value,
    ) -> (Value, bool) {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        let reply = server.handle_line(&request.to_string()).unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let content = &reply["result"];
        let text: Value =
            serde_json::from_str(content["content"][0]["text"].as_str().unwrap()).unwrap();
        (text, content["isError"].as_bool().unwrap())
    }

    #[test]
    fn tools_list_requires_initialize_and_returns_the_twelve_desktop_tools() {
        let mut server = DesktopMcpServer::new(DesktopTcpTransportFactory::default());
        let early = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .unwrap();
        let early: Value = serde_json::from_str(&early).unwrap();
        assert_eq!(early["error"]["code"], -32002);
        ready(&mut server);
        let listed = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .unwrap();
        let listed: Value = serde_json::from_str(&listed).unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        for name in SURFACE_DESKTOP_TOOLS {
            assert!(names.contains(&name), "{name} missing");
        }
        for tool in tools {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert!(tool["name"].as_str().unwrap().starts_with("mgo_desktop_"));
        }
        let submit = tools
            .iter()
            .find(|tool| tool["name"] == "mgo_desktop_submit")
            .unwrap();
        assert!(
            submit["description"]
                .as_str()
                .unwrap()
                .contains("screen coordinates are correct here")
        );
        let fence = tools
            .iter()
            .find(|tool| tool["name"] == "mgo_desktop_fence")
            .unwrap();
        assert!(
            fence["inputSchema"]["properties"]["trigger"]["description"]
                .as_str()
                .unwrap()
                .contains("Only emergency_fence")
        );
        let takeover = tools
            .iter()
            .find(|tool| tool["name"] == "mgo_desktop_human_takeover")
            .unwrap();
        assert!(
            takeover["description"]
                .as_str()
                .unwrap()
                .contains("Always refused")
        );
    }

    #[test]
    fn no_configured_transport_fails_closed_without_claiming_success() {
        let mut server = DesktopMcpServer::new(DesktopTcpTransportFactory::default());
        ready(&mut server);
        let (result, is_error) = call(
            &mut server,
            "mgo_desktop_capabilities",
            json!({"api_version": "1"}),
        );
        assert!(is_error);
        assert!(result["outcome"].is_null());
        assert_eq!(result["delivery"], "not_sent");
        assert_eq!(result["error"]["code"], "backend_disconnected");
        assert_eq!(
            result["error"]["detail"],
            "no desktop API transport is configured"
        );
    }

    #[test]
    fn human_takeover_is_refused_explicitly_and_not_retried() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut server = DesktopMcpServer::new(RefusingFactory {
            calls: calls.clone(),
        });
        ready(&mut server);
        let (result, is_error) = call(
            &mut server,
            "mgo_desktop_human_takeover",
            json!({"api_version": "1"}),
        );
        assert!(is_error);
        assert_eq!(result["error"]["code"], "human_action_not_authorized");
        assert_eq!(result["error"]["retryable"], false);
        assert_eq!(
            result["error"]["detail"],
            "desktop_human_takeover_not_available"
        );
        assert_eq!(result["delivery"], "response_received");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn phone_tools_and_phone_fields_are_not_accepted_here() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut server = DesktopMcpServer::new(RefusingFactory {
            calls: calls.clone(),
        });
        ready(&mut server);
        let (phone, phone_error) = call(
            &mut server,
            "mgo_phase1_claim_open",
            json!({"api_version": "1"}),
        );
        assert!(phone_error);
        assert_eq!(phone["error"]["code"], "invalid_request");
        assert_eq!(phone["delivery"], "not_sent");
        assert!(calls.lock().unwrap().is_empty());

        let (leaked, leaked_error) = call(
            &mut server,
            "mgo_desktop_connect",
            json!({
                "api_version": "1",
                "binding": {
                    "authority_scope": {
                        "target_lineage_id": "lineage-1",
                        "target_id": "target-1",
                        "app_id": "app-1"
                    },
                    "device_id": "phone-device-1"
                }
            }),
        );
        assert!(leaked_error);
        assert_eq!(leaked["error"]["code"], "invalid_request");
        assert_eq!(leaked["delivery"], "not_sent");
        assert!(calls.lock().unwrap().is_empty());
    }
}
