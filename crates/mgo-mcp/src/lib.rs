pub mod desktop;
pub mod phase1;

use mgo_client::{ClientError, DaemonClient};
use mgo_core::Action;
use mgo_protocol::{Request, Response};
use serde_json::{Value, json};

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "mgo-mock";
pub const SERVER_VERSION: &str = "0.1.0";

pub trait RpcClient {
    fn request(&self, request: &Request) -> Result<Response, ClientError>;
}

impl RpcClient for DaemonClient {
    fn request(&self, request: &Request) -> Result<Response, ClientError> {
        DaemonClient::request(self, request)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    AwaitingInitialize,
    AwaitingInitialized,
    Ready,
}

pub struct McpServer<C: RpcClient> {
    client: C,
    lifecycle: Lifecycle,
}

impl<C: RpcClient> McpServer<C> {
    pub fn new(client: C) -> Self {
        Self {
            client,
            lifecycle: Lifecycle::AwaitingInitialize,
        }
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => return Some(error(Value::Null, -32700, "Parse error").to_string()),
        };
        let Some(object) = value.as_object() else {
            return Some(error(Value::Null, -32600, "Invalid Request").to_string());
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || !object
                .get("method")
                .is_some_and(|method| method.as_str().is_some())
        {
            return object
                .get("id")
                .map(|id| error(id.clone(), -32600, "Invalid Request").to_string());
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
            return Some(error(Value::Null, -32600, "Invalid Request").to_string());
        }
        let result = match method {
            "initialize" => {
                // The handshake is two-phase: `initialize` is answered, but the
                // tool routes stay gated until the client follows up with
                // `notifications/initialized`.
                self.lifecycle = Lifecycle::AwaitingInitialized;
                Ok(json!({
                    "protocolVersion":PROTOCOL_VERSION,
                    "capabilities":{"tools":{"listChanged":false}},
                    "serverInfo":{"name":SERVER_NAME,"version":SERVER_VERSION}
                }))
            }
            "ping" => Ok(json!({})),
            "shutdown" => Ok(json!({})),
            "tools/list" if self.lifecycle == Lifecycle::Ready => Ok(json!({"tools":tools()})),
            "tools/call" if self.lifecycle == Lifecycle::Ready => {
                self.call_tool(object.get("params"))
            }
            "tools/list" | "tools/call" => Err((-32002, "Server not initialized".into())),
            _ => Err((-32601, "Method not found".into())),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
            Err((code, message)) => error(id, code, &message).to_string(),
        })
    }

    fn call_tool(&self, params: Option<&Value>) -> Result<Value, (i32, String)> {
        let params = params.ok_or((-32602, "Missing params".to_string()))?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or((-32602, "Missing tool name".to_string()))?;
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let request = request_for_tool(name, &arguments)
            .map_err(|message| (-32602, format!("Invalid tool arguments: {message}")))?;
        let response = self
            .client
            .request(&request)
            .map_err(|error| (-32603, format!("Daemon unavailable: {error}")))?;
        let is_error = !response.ok;
        Ok(json!({
            "content":[{"type":"text","text":serde_json::to_string(&response).unwrap()}],
            "isError":is_error
        }))
    }
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn string_arg<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

fn u64_arg(args: &Value, name: &str) -> Option<u64> {
    args.get(name).and_then(Value::as_u64)
}

fn required_u64(args: &Value, name: &str) -> Result<u64, String> {
    u64_arg(args, name).ok_or_else(|| format!("{name} is required"))
}

fn action_arg(args: &Value) -> Result<Action, String> {
    args.get("action")
        .cloned()
        .ok_or_else(|| "action is required".to_string())
        .and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string()))
}

fn request_for_tool(name: &str, args: &Value) -> Result<Request, String> {
    let device = || string_arg(args, "device_id").unwrap_or("local").to_string();
    match name {
        "mgo_list_devices" => Ok(Request::ListDevices),
        "mgo_get_status" => Ok(Request::GetStatus {
            device_id: device(),
        }),
        "mgo_get_backend" => Ok(Request::GetBackend {
            device_id: device(),
        }),
        "mgo_acquire_lease" => Ok(Request::AcquireLease {
            device_id: device(),
            ttl_ms: u64_arg(args, "ttl_ms").unwrap_or(5_000),
            actor_id: string_arg(args, "actor_id").unwrap_or("mcp").to_string(),
        }),
        "mgo_release_lease" => Ok(Request::ReleaseLease {
            device_id: device(),
            lease_id: required_u64(args, "lease_id")?,
            fence: required_u64(args, "fence")?,
            session_id: required_u64(args, "session_id")?,
        }),
        "mgo_take_over" => Ok(Request::TakeOver {
            device_id: device(),
        }),
        "mgo_release_human" => Ok(Request::ReleaseHuman {
            device_id: device(),
        }),
        "mgo_pause" => Ok(Request::Pause {
            device_id: device(),
        }),
        "mgo_resume" => Ok(Request::Resume {
            device_id: device(),
        }),
        "mgo_reconnect" => Ok(Request::Reconnect {
            device_id: device(),
        }),
        "mgo_execute" => Ok(Request::Execute {
            device_id: device(),
            lease_id: required_u64(args, "lease_id")?,
            fence: required_u64(args, "fence")?,
            session_id: required_u64(args, "session_id")?,
            action: action_arg(args)?,
            timeout_ms: u64_arg(args, "timeout_ms").unwrap_or(2_000),
        }),
        "mgo_human_input" => Ok(Request::HumanInput {
            device_id: device(),
            action: action_arg(args)?,
            timeout_ms: u64_arg(args, "timeout_ms").unwrap_or(2_000),
        }),
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn tool(name: &str, description: &str, properties: Value, required: Value) -> Value {
    json!({
        "name":name,
        "description":description,
        "inputSchema":{"type":"object","properties":properties,"required":required}
    })
}

fn tools() -> Vec<Value> {
    let device = json!({"device_id":{"type":"string","enum":["local"],"default":"local"}});
    let lease = json!({
        "lease_id":{"type":"integer","minimum":1},
        "fence":{"type":"integer","minimum":1},
        "session_id":{"type":"integer","minimum":1}
    });
    let timeout =
        json!({"timeout_ms":{"type":"integer","minimum":1,"maximum":10000,"default":2000}});
    let action = json!({
        "action":{
            "type":"object",
            "description":"Device-level mock action; never desktop coordinates or host input.",
            "oneOf":[
                {"type":"object","required":["action","params"],"properties":{"action":{"const":"tap"},"params":{"type":"object","required":["x","y"],"properties":{"x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0}}}}},
                {"type":"object","required":["action","params"],"properties":{"action":{"const":"swipe"},"params":{"type":"object","required":["x1","y1","x2","y2"],"properties":{"x1":{"type":"integer","minimum":0},"y1":{"type":"integer","minimum":0},"x2":{"type":"integer","minimum":0},"y2":{"type":"integer","minimum":0}}}}},
                {"type":"object","required":["action","params"],"properties":{"action":{"const":"input_text"},"params":{"type":"object","required":["text"],"properties":{"text":{"type":"string","maxLength":65536}}}}},
                {"type":"object","required":["action","params"],"properties":{"action":{"const":"press_key"},"params":{"type":"object","required":["key"],"properties":{"key":{"type":"string","maxLength":64}}}}}
            ]
        }
    });
    vec![
        tool(
            "mgo_list_devices",
            "List the local mock device and explicit backend contract.",
            json!({}),
            json!([]),
        ),
        tool(
            "mgo_get_status",
            "Read Human/AI/Idle/paused state, lease, queue and backend status.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_get_backend",
            "Read Android mock/contract transport capabilities without ADB.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_acquire_lease",
            "Acquire or reuse an AI lease for the mock session.",
            json!({"device_id":device["device_id"].clone(),"ttl_ms":{"type":"integer","minimum":1,"maximum":300000,"default":5000},"actor_id":{"type":"string","default":"mcp"}}),
            json!([]),
        ),
        tool(
            "mgo_release_lease",
            "Release the current AI lease; stale session/fence values are rejected.",
            json!({"device_id":device["device_id"].clone(),"lease_id":lease["lease_id"].clone(),"fence":lease["fence"].clone(),"session_id":lease["session_id"].clone()}),
            json!(["lease_id", "fence", "session_id"]),
        ),
        tool(
            "mgo_take_over",
            "Human takeover: fence AI work and clear queued actions.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_release_human",
            "Release human ownership to Idle.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_pause",
            "Pause the shared session and invalidate AI work.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_resume",
            "Resume a paused session without acquiring control.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_reconnect",
            "Reconnect the mock backend and invalidate old leases.",
            device.clone(),
            json!([]),
        ),
        tool(
            "mgo_execute",
            "Execute one device-level action under an AI lease.",
            json!({"device_id":device["device_id"].clone(),"action":action["action"].clone(),"timeout_ms":timeout["timeout_ms"].clone(),"lease_id":lease["lease_id"].clone(),"fence":lease["fence"].clone(),"session_id":lease["session_id"].clone()}),
            json!(["lease_id", "fence", "session_id", "action"]),
        ),
        tool(
            "mgo_human_input",
            "Human device-level input; fences AI leases before backend execution.",
            json!({"device_id":device["device_id"].clone(),"action":action["action"].clone(),"timeout_ms":timeout["timeout_ms"].clone()}),
            json!(["action"]),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeClient;

    impl RpcClient for FakeClient {
        fn request(&self, request: &Request) -> Result<Response, ClientError> {
            Ok(Response::data(serde_json::to_value(request).unwrap()))
        }
    }

    fn line(server: &mut McpServer<FakeClient>, value: Value) -> Value {
        serde_json::from_str(&server.handle_line(&value.to_string()).unwrap()).unwrap()
    }

    #[test]
    fn initialize_and_tools_list_are_mcp_json_rpc() {
        let mut server = McpServer::new(FakeClient);
        let initialized = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        );
        assert_eq!(initialized["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(initialized["result"]["serverInfo"]["name"], SERVER_NAME);
        // The tool routes stay gated until the client completes the handshake.
        assert!(
            server
                .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
                .is_none()
        );
        let listed = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        );
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
        assert!(tools.iter().any(|tool| tool["name"] == "mgo_human_input"));
        assert!(tools.iter().any(|tool| tool["name"] == "mgo_execute"));
    }

    #[test]
    fn tools_call_maps_arguments_to_daemon_request() {
        let mut server = McpServer::new(FakeClient);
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
                "params":{"name":"mgo_execute","arguments":{
                    "lease_id":1,"fence":2,"session_id":3,
                    "action":{"action":"tap","params":{"x":10,"y":20}}
                }}
            }),
        );
        assert_eq!(called["result"]["isError"], false);
        let text = called["result"]["content"][0]["text"].as_str().unwrap();
        let response: Response = serde_json::from_str(text).unwrap();
        assert!(response.ok);
        assert_eq!(response.data["device_id"], "local");
        assert_eq!(response.data["session_id"], 3);
        assert_eq!(response.data["action"]["params"]["x"], 10);
    }

    #[test]
    fn malformed_and_unknown_messages_have_json_rpc_errors() {
        let mut server = McpServer::new(FakeClient);
        let parse: Value = serde_json::from_str(&server.handle_line("{").unwrap()).unwrap();
        assert_eq!(parse["error"]["code"], -32700);
        let unknown = line(
            &mut server,
            json!({"jsonrpc":"2.0","id":1,"method":"no/such"}),
        );
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn tools_require_the_complete_initialization_handshake() {
        let mut server = McpServer::new(FakeClient);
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
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mgo_list_devices"}}),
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
