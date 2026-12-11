use mgo_core::{Action, ControlOwner, Platform, SessionView};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
}

struct ToolCallOutput {
    content: Vec<Value>,
    structured_content: Value,
}

impl ToolCallOutput {
    fn text_json(val: Value) -> Self {
        let text = serde_json::to_string_pretty(&val).unwrap_or_default();
        Self {
            content: vec![json!({ "type": "text", "text": text })],
            structured_content: val,
        }
    }

    fn compact_text_json(val: Value) -> Self {
        let text = serde_json::to_string(&val).unwrap_or_default();
        Self {
            content: vec![json!({ "type": "text", "text": text })],
            structured_content: val,
        }
    }
}

pub async fn run_mcp_server(daemon_url: String) -> Result<(), String> {
    let base = daemon_url.trim_end_matches('/').to_string();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let raw = line.map_err(|e| e.to_string())?;
        if let Some(reply) = handle_jsonrpc_line(&http, &base, &raw).await {
            writeln!(stdout, "{reply}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Processes one JSON-RPC 2.0 line and returns `Some(json_response)` (or `None` for notifications).
pub async fn handle_jsonrpc_line(http: &reqwest::Client, base: &str, raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let req: JsonRpcRequest = match serde_json::from_str(raw) {
        Ok(r) => r,
        Err(e) => {
            let resp = JsonRpcResponse {
                jsonrpc: "2.0",
                id: Value::Null,
                result: None,
                error: Some(json!({ "code": -32700, "message": format!("parse error: {e}") })),
            };
            return Some(serde_json::to_string(&resp).unwrap());
        }
    };

    let id = req.id?;

    let resp = match req.method.as_str() {
        "initialize" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "mgo-mcp", "version": env!("CARGO_PKG_VERSION") }
            })),
            error: None,
        },
        "tools/list" => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(json!({ "tools": tool_definitions() })),
            error: None,
        },
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match dispatch_tool(http, base, name, args).await {
                Ok(out) => JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({
                        "content": out.content,
                        "structuredContent": out.structured_content
                    })),
                    error: None,
                },
                Err(msg) => JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }]
                    })),
                    error: None,
                },
            }
        }
        other => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(json!({ "code": -32601, "message": format!("unknown method: {other}") })),
        },
    };

    Some(serde_json::to_string(&resp).unwrap())
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "mgo_devices",
            "description": "List all discovered targets across all 4 directions (local desktop, attached phone, local mobile, paired remote peer)",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "mgo_open_session",
            "description": "Open a fenced control/observation session for any discovered device_id",
            "inputSchema": {
                "type": "object",
                "properties": { "device_id": { "type": "string" } },
                "required": ["device_id"]
            }
        }),
        json!({
            "name": "mgo_close_session",
            "description": "Close an open control/observation session (DELETE /api/v2/sessions/{session_id}) and immediately release any associated stream or AI lease",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "UUID of the session to close"
                    }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_session_status",
            "description": "Inspect current session owner (idle/ai/human) and monotonic fence_epoch",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" } },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_observe",
            "description": "Read-only screenshot (returned as a native MCP image/png content block) + compact JSON metadata & UI tree; safe even while human holds control",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "UUID of the open session"
                    },
                    "include_screenshot": {
                        "type": "boolean",
                        "description": "Include native image/png MCP content block (default: true; set false for metadata + UI tree only)"
                    }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_ui_tree",
            "description": "Fast read-only structured UI accessibility tree inspection without returning a screenshot image block (preserves LLM vision context)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "UUID of the open session"
                    }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_ai_acquire",
            "description": "Acquire an AI control lease; fails closed with HUMAN_CONTROL_ACTIVE if human holds control or LEASE_REQUIRED if another AI session holds the device",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "actor": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_ai_release",
            "description": "Release an active AI control lease back to Idle (calls POST /api/v2/sessions/{session_id}/ai/release when supported by daemon, or reports/closes cleanly without disturbing human control)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "UUID of the session holding the AI lease"
                    },
                    "close_on_unsupported": {
                        "type": "boolean",
                        "description": "If daemon does not expose /ai/release yet, close the session via DELETE to release the device immediately (default: false)"
                    }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_action",
            "description": "Execute a fenced, idempotent AI action (tap, swipe, key, text, launch_app, home, back, wait, clipboard_read); returns Sent, NotSent, or permanently sealed OutcomeUnknown",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "UUID of the open session"
                    },
                    "lease_id": {
                        "type": "string",
                        "description": "Optional active AI lease UUID (auto-acquired if omitted)"
                    },
                    "expected_fence_epoch": {
                        "type": "integer",
                        "description": "Optional monotonic fence_epoch matching the active lease (auto-acquired if omitted)"
                    },
                    "operation_id": {
                        "type": "string",
                        "description": "Optional idempotency UUID for deduplicated retries (auto-generated if omitted)"
                    },
                    "action": {
                        "description": "Tagged action object specifying the control operation to perform",
                        "oneOf": [
                            {
                                "type": "object",
                                "title": "Tap",
                                "description": "Tap or click at device display coordinates (x, y)",
                                "properties": {
                                    "kind": { "type": "string", "const": "tap" },
                                    "x": { "type": "integer", "description": "Horizontal pixel coordinate" },
                                    "y": { "type": "integer", "description": "Vertical pixel coordinate" }
                                },
                                "required": ["kind", "x", "y"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Swipe",
                                "description": "Swipe or drag gesture from (x1, y1) to (x2, y2) over duration_ms",
                                "properties": {
                                    "kind": { "type": "string", "const": "swipe" },
                                    "x1": { "type": "integer", "description": "Start horizontal pixel coordinate" },
                                    "y1": { "type": "integer", "description": "Start vertical pixel coordinate" },
                                    "x2": { "type": "integer", "description": "End horizontal pixel coordinate" },
                                    "y2": { "type": "integer", "description": "End vertical pixel coordinate" },
                                    "duration_ms": { "type": "integer", "minimum": 1, "description": "Gesture duration in milliseconds (e.g. 250)" }
                                },
                                "required": ["kind", "x1", "y1", "x2", "y2", "duration_ms"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Key",
                                "description": "Press a named navigation, system, or keyboard key (e.g. Back, Home, AppSwitch, Overview, Enter, Escape, Tab, Backspace, Space, VolumeUp, VolumeDown, Power)",
                                "properties": {
                                    "kind": { "type": "string", "const": "key" },
                                    "key": {
                                        "type": "string",
                                        "description": "Key name such as Back, Home, AppSwitch, Overview, Enter, Escape, Tab, Backspace, Space, VolumeUp, VolumeDown, Power"
                                    }
                                },
                                "required": ["kind", "key"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Text",
                                "description": "Type UTF-8 text into the currently focused input field",
                                "properties": {
                                    "kind": { "type": "string", "const": "text" },
                                    "text": { "type": "string", "description": "UTF-8 text to input" }
                                },
                                "required": ["kind", "text"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "LaunchApp",
                                "description": "Launch an app by Android package name or Apple/HarmonyOS bundle ID",
                                "properties": {
                                    "kind": { "type": "string", "const": "launch_app" },
                                    "app_id": { "type": "string", "description": "Package or bundle identifier (e.g. com.android.settings)" }
                                },
                                "required": ["kind", "app_id"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Home",
                                "description": "Navigate directly to the device home screen",
                                "properties": {
                                    "kind": { "type": "string", "const": "home" }
                                },
                                "required": ["kind"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Back",
                                "description": "Trigger device back navigation",
                                "properties": {
                                    "kind": { "type": "string", "const": "back" }
                                },
                                "required": ["kind"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "Wait",
                                "description": "Pause execution for duration_ms milliseconds (clamped to 0..=10000ms) while letting UI animations settle",
                                "properties": {
                                    "kind": { "type": "string", "const": "wait" },
                                    "duration_ms": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Delay in milliseconds" }
                                },
                                "required": ["kind", "duration_ms"],
                                "additionalProperties": false
                            },
                            {
                                "type": "object",
                                "title": "ClipboardRead",
                                "description": "Read device clipboard text when supported by the daemon and target backend",
                                "properties": {
                                    "kind": { "type": "string", "const": "clipboard_read" }
                                },
                                "required": ["kind"],
                                "additionalProperties": false
                            }
                        ]
                    },
                    "app_id": {
                        "type": "string",
                        "description": "Optional target app package/bundle ID for high-risk policy evaluation"
                    },
                    "approval_token": {
                        "type": "object",
                        "description": "Optional human-issued HMAC approval token for high-risk actions"
                    },
                    "simulate_unknown_outcome": {
                        "type": "boolean",
                        "description": "Test-only flag simulating a transport drop after dispatch (seals OutcomeUnknown)"
                    }
                },
                "required": ["session_id", "action"]
            }
        }),
        json!({
            "name": "mgo_launch_app",
            "description": "Launch an app by generic package/bundle app_id on any target device",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "app_id": { "type": "string" },
                    "lease_id": { "type": "string" },
                    "expected_fence_epoch": { "type": "integer" },
                    "operation_id": { "type": "string" },
                    "approval_token": { "type": "object" }
                },
                "required": ["session_id", "app_id"]
            }
        }),
        json!({
            "name": "mgo_human_takeover",
            "description": "0ms immediate human takeover preempting any AI lease and bumping fence_epoch",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_human_release",
            "description": "Release human control back to Idle (only when explicitly requested by the human)",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" } },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_peer_list",
            "description": "List paired and authorized remote MgoNode peers",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "mgo_peer_pair",
            "description": "Manage remote MgoNode peer pairing lifecycle (init/confirm/authorize/revoke; pairing != authorization)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "operation": { "type": "string", "enum": ["init", "confirm", "authorize", "revoke"] },
                    "peer_id": { "type": "string" },
                    "peer_name": { "type": "string" },
                    "base_url": { "type": "string" },
                    "pairing_id": { "type": "string" },
                    "code": { "type": "string" }
                },
                "required": ["operation"]
            }
        }),
        json!({
            "name": "mgo_audit",
            "description": "Query redacted audit trail and gap/coverage accounting",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        }),
        json!({
            "name": "mgo_metrics",
            "description": "Query real-time redacted daemon telemetry from GET /api/v2/metrics (uptime, active sessions, frames sent/dropped, WS p50/p95 ms, pending approvals, audit bytes; zero secrets/tokens)",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "mgo_doctor",
            "description": "Run bounded read-only cross-platform environment readiness diagnostics (host, android, ios, harmonyos, runtime) with structured checks and fix hints",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

async fn get_value(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    let resp = http.get(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
}

async fn delete_value(http: &reqwest::Client, url: &str) -> Result<Value, String> {
    let resp = http.delete(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
}

async fn post_value(
    http: &reqwest::Client,
    url: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let req = http.post(url);
    let req = match body {
        Some(b) => req.json(b),
        None => req,
    };
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {text}"));
    }
    serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())
}

fn build_observe_metadata(
    sid: Uuid,
    mut raw_obs: Value,
    session_meta: Option<Value>,
) -> (Option<String>, Value) {
    let png_base64 = raw_obs
        .as_object_mut()
        .and_then(|obj| obj.remove("png_base64"))
        .and_then(|v| v.as_str().map(ToString::to_string))
        .filter(|s| !s.is_empty());

    let has_screenshot = png_base64.is_some();
    if let Some(obj) = raw_obs.as_object_mut() {
        obj.insert("session_id".to_string(), json!(sid.to_string()));
        obj.insert("has_screenshot".to_string(), json!(has_screenshot));
        if let Some(sess) = session_meta {
            if let Some(fence) = sess.get("fence_epoch") {
                obj.insert("fence_epoch".to_string(), fence.clone());
            }
            if let Some(owner) = sess.get("owner") {
                obj.insert("owner".to_string(), owner.clone());
            }
        }
    }
    (png_base64, raw_obs)
}

async fn dispatch_tool(
    http: &reqwest::Client,
    base: &str,
    name: &str,
    args: Value,
) -> Result<ToolCallOutput, String> {
    match name {
        "mgo_devices" => get_value(http, &format!("{base}/api/v2/devices"))
            .await
            .map(ToolCallOutput::text_json),
        "mgo_open_session" => {
            let device_id = req_str(&args, "device_id")?;
            post_value(
                http,
                &format!("{base}/api/v2/sessions"),
                Some(&json!({ "device_id": device_id })),
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_close_session" => {
            let sid = req_uuid(&args, "session_id")?;
            delete_value(http, &format!("{base}/api/v2/sessions/{sid}"))
                .await
                .map(ToolCallOutput::text_json)
        }
        "mgo_session_status" => {
            let sid = req_uuid(&args, "session_id")?;
            get_value(http, &format!("{base}/api/v2/sessions/{sid}"))
                .await
                .map(ToolCallOutput::text_json)
        }
        "mgo_observe" => {
            let sid = req_uuid(&args, "session_id")?;
            let include_screenshot = args
                .get("include_screenshot")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let obs_url = format!("{base}/api/v2/sessions/{sid}/observe");
            let sess_url = format!("{base}/api/v2/sessions/{sid}");
            let (obs_res, sess_res) =
                tokio::join!(get_value(http, &obs_url), get_value(http, &sess_url));
            let raw_obs = obs_res?;
            let (png_base64, mut meta) = build_observe_metadata(sid, raw_obs, sess_res.ok());
            let mut content = Vec::with_capacity(2);
            if include_screenshot {
                if let Some(b64) = png_base64 {
                    content.push(json!({
                        "type": "image",
                        "data": b64,
                        "mimeType": "image/png"
                    }));
                }
            } else if let Some(obj) = meta.as_object_mut() {
                obj.insert("has_screenshot".to_string(), json!(false));
            }
            content.push(json!({
                "type": "text",
                "text": serde_json::to_string(&meta).unwrap_or_default()
            }));
            Ok(ToolCallOutput {
                content,
                structured_content: meta,
            })
        }
        "mgo_ui_tree" => {
            let sid = req_uuid(&args, "session_id")?;
            let obs_url = format!("{base}/api/v2/sessions/{sid}/observe");
            let sess_url = format!("{base}/api/v2/sessions/{sid}");
            let (obs_res, sess_res) =
                tokio::join!(get_value(http, &obs_url), get_value(http, &sess_url));
            let raw_obs = obs_res?;
            let (_, mut meta) = build_observe_metadata(sid, raw_obs, sess_res.ok());
            if let Some(obj) = meta.as_object_mut() {
                obj.remove("has_screenshot");
                let node_count = obj
                    .get("ui_nodes")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                obj.insert("ui_node_count".to_string(), json!(node_count));
            }
            Ok(ToolCallOutput::compact_text_json(meta))
        }
        "mgo_ai_acquire" => {
            let sid = req_uuid(&args, "session_id")?;
            let actor = args
                .get("actor")
                .and_then(|v| v.as_str())
                .unwrap_or("mgo-mcp");
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
                Some(&json!({ "actor": actor })),
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_ai_release" => {
            let sid = req_uuid(&args, "session_id")?;
            let close_on_unsupported = args
                .get("close_on_unsupported")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let url = format!("{base}/api/v2/sessions/{sid}/ai/release");
            let resp = http.post(&url).send().await.map_err(|e| e.to_string())?;
            let status = resp.status();
            let text = resp.text().await.map_err(|e| e.to_string())?;
            if status.is_success() {
                let val = serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?;
                return Ok(ToolCallOutput::text_json(val));
            }
            if status == reqwest::StatusCode::NOT_FOUND
                || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
            {
                let view = get_value(http, &format!("{base}/api/v2/sessions/{sid}")).await?;
                let owner_kind = view
                    .get("owner")
                    .and_then(|o| o.get("kind"))
                    .and_then(|k| k.as_str());
                match owner_kind {
                    Some("human") => {
                        return Err(
                            "HUMAN_CONTROL_ACTIVE: cannot release AI lease while human holds control"
                                .to_string(),
                        );
                    }
                    Some("idle") => {
                        return Ok(ToolCallOutput::text_json(json!({
                            "released": true,
                            "method": "already_idle",
                            "session": view,
                        })));
                    }
                    Some("ai") => {
                        if close_on_unsupported {
                            let closed =
                                delete_value(http, &format!("{base}/api/v2/sessions/{sid}"))
                                    .await?;
                            return Ok(ToolCallOutput::text_json(json!({
                                "released": true,
                                "method": "session_closed",
                                "daemon_supports_ai_release": false,
                                "session": closed,
                            })));
                        }
                        return Ok(ToolCallOutput::text_json(json!({
                            "released": false,
                            "daemon_supports_ai_release": false,
                            "session": view,
                            "hint": "Daemon does not expose POST /api/v2/sessions/{id}/ai/release; pass close_on_unsupported=true or call mgo_close_session to release immediately, or wait for AI lease TTL expiration."
                        })));
                    }
                    other => {
                        return Err(format!(
                            "fail-closed: unrecognized session owner kind ({other:?}); refusing to release or close potentially human-controlled session"
                        ));
                    }
                }
            }
            Err(format!("HTTP {status}: {text}"))
        }
        "mgo_action" => {
            let sid = req_uuid(&args, "session_id")?;
            let action = args.get("action").cloned().unwrap_or(Value::Null);
            let action_kind = action.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if action_kind == "wait" {
                let _ = get_value(http, &format!("{base}/api/v2/sessions/{sid}")).await?;
                let raw_ms = action
                    .get("duration_ms")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "wait action requires integer duration_ms".to_string())?;
                let clamped_ms = raw_ms.min(10_000);
                if clamped_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(clamped_ms)).await;
                }
                return Ok(ToolCallOutput::text_json(json!({
                    "session_id": sid.to_string(),
                    "action": "wait",
                    "duration_ms": clamped_ms,
                    "status": "ok"
                })));
            }
            if action_kind == "clipboard_read" {
                let url = format!("{base}/api/v2/sessions/{sid}/clipboard");
                let resp = http.get(&url).send().await.map_err(|e| e.to_string())?;
                let status = resp.status();
                let text = resp.text().await.map_err(|e| e.to_string())?;
                if status.is_success() {
                    let val = serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?;
                    return Ok(ToolCallOutput::text_json(val));
                }
                if status == reqwest::StatusCode::NOT_FOUND
                    || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
                {
                    return Err(
                        "clipboard_read is not exposed by this daemon version (GET /api/v2/sessions/{id}/clipboard unavailable)".to_string(),
                    );
                }
                return Err(format!("HTTP {status}: {text}"));
            }
            let op_id = opt_uuid(&args, "operation_id")?.unwrap_or_else(Uuid::new_v4);
            let (lease_id, fence) = resolve_lease(http, base, sid, &args).await?;
            let mut body = json!({
                "lease_id": lease_id,
                "expected_fence_epoch": fence,
                "operation_id": op_id,
                "action": action,
                "simulate_unknown_outcome": args.get("simulate_unknown_outcome").and_then(|v| v.as_bool()).unwrap_or(false),
            });
            if let Some(app_id) = args.get("app_id") {
                body["app_id"] = app_id.clone();
            }
            if let Some(tok) = args.get("approval_token") {
                body["approval_token"] = tok.clone();
            }
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/ai/action"),
                Some(&body),
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_launch_app" => {
            let sid = req_uuid(&args, "session_id")?;
            let app_id = req_str(&args, "app_id")?;
            let op_id = opt_uuid(&args, "operation_id")?.unwrap_or_else(Uuid::new_v4);
            let (lease_id, fence) = resolve_lease(http, base, sid, &args).await?;
            let mut body = json!({
                "lease_id": lease_id,
                "expected_fence_epoch": fence,
                "operation_id": op_id,
                "action": Action::LaunchApp { app_id: app_id.to_string() },
                "app_id": app_id,
            });
            if let Some(tok) = args.get("approval_token") {
                body["approval_token"] = tok.clone();
            }
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/ai/action"),
                Some(&body),
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_human_takeover" => {
            let sid = req_uuid(&args, "session_id")?;
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("mcp_takeover");
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/human/takeover"),
                Some(&json!({ "reason": reason })),
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_human_release" => {
            let sid = req_uuid(&args, "session_id")?;
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/human/release"),
                None,
            )
            .await
            .map(ToolCallOutput::text_json)
        }
        "mgo_peer_list" => get_value(http, &format!("{base}/api/v2/peer/peers"))
            .await
            .map(ToolCallOutput::text_json),
        "mgo_peer_pair" => {
            let op = req_str(&args, "operation")?;
            match op {
                "init" => {
                    let peer_name = req_str(&args, "peer_name")?;
                    let base_url = req_str(&args, "base_url")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/pair/init"),
                        Some(&json!({
                            "peer_id": args.get("peer_id").and_then(|v| v.as_str()),
                            "peer_name": peer_name,
                            "base_url": base_url,
                            "platform": Platform::current_host(),
                        })),
                    )
                    .await
                    .map(ToolCallOutput::text_json)
                }
                "confirm" => {
                    let pairing_id = req_uuid(&args, "pairing_id")?;
                    let code = req_str(&args, "code")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/pair/confirm"),
                        Some(&json!({ "pairing_id": pairing_id, "code": code })),
                    )
                    .await
                    .map(ToolCallOutput::text_json)
                }
                "authorize" => {
                    let peer_id = req_str(&args, "peer_id")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/authorize"),
                        Some(&json!({ "peer_id": peer_id, "scopes": ["observe", "control"] })),
                    )
                    .await
                    .map(ToolCallOutput::text_json)
                }
                "revoke" => {
                    let peer_id = req_str(&args, "peer_id")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/revoke"),
                        Some(&json!({ "peer_id": peer_id })),
                    )
                    .await
                    .map(ToolCallOutput::text_json)
                }
                other => Err(format!("unsupported mgo_peer_pair operation: {other}")),
            }
        }
        "mgo_audit" => {
            let mut url = format!("{base}/api/v2/audit");
            let mut qs = Vec::new();
            if let Some(sid) = opt_uuid(&args, "session_id")? {
                qs.push(format!("session_id={sid}"));
            }
            if let Some(lim) = args.get("limit").and_then(|v| v.as_u64()) {
                qs.push(format!("limit={lim}"));
            }
            if !qs.is_empty() {
                url.push('?');
                url.push_str(&qs.join("&"));
            }
            get_value(http, &url).await.map(ToolCallOutput::text_json)
        }
        "mgo_metrics" => get_value(http, &format!("{base}/api/v2/metrics"))
            .await
            .map(ToolCallOutput::text_json),
        "mgo_doctor" => {
            let report = crate::doctor::run_doctor(base).await;
            serde_json::to_value(report)
                .map(ToolCallOutput::text_json)
                .map_err(|e| e.to_string())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing required parameter: {key}"))
}

fn parse_strict_uuid(key: &str, raw: &str) -> Result<Uuid, String> {
    if raw.is_empty() || raw.len() > 36 || !raw.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(format!("invalid {key}: must be a canonical UUID"));
    }
    Uuid::parse_str(raw).map_err(|_| format!("invalid {key}: must be a canonical UUID"))
}

fn req_uuid(args: &Value, key: &str) -> Result<Uuid, String> {
    let raw = req_str(args, key)?;
    parse_strict_uuid(key, raw)
}

fn opt_uuid(args: &Value, key: &str) -> Result<Option<Uuid>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| format!("invalid {key}: expected UUID string"))?;
            parse_strict_uuid(key, raw).map(Some)
        }
    }
}

async fn resolve_lease(
    http: &reqwest::Client,
    base: &str,
    sid: Uuid,
    args: &Value,
) -> Result<(Uuid, u64), String> {
    let explicit_lease = opt_uuid(args, "lease_id")?;
    if let (Some(lease), Some(fence)) = (
        explicit_lease,
        args.get("expected_fence_epoch").and_then(|v| v.as_u64()),
    ) {
        return Ok((lease, fence));
    }
    let resp = http
        .post(format!("{base}/api/v2/sessions/{sid}/ai/acquire"))
        .json(&json!({ "actor": "mgo-mcp" }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("ai/acquire rejected: {body}"));
    }
    let acquired: SessionView = resp.json().await.map_err(|e| e.to_string())?;
    match acquired.owner {
        ControlOwner::Ai { lease_id, .. } => Ok((lease_id, acquired.fence_epoch)),
        _ => Err("failed to obtain AI lease".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_daemon::{DaemonConfig, start_daemon};
    use std::net::SocketAddr;

    async fn call_rpc(http: &reqwest::Client, base: &str, payload: Value) -> Value {
        let out = handle_jsonrpc_line(http, base, &payload.to_string())
            .await
            .expect("json-rpc response");
        serde_json::from_str(&out).expect("valid json")
    }

    #[test]
    fn exposes_all_17_unified_mcp_tools_with_complete_action_schema() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
            .collect();
        for expected in [
            "mgo_devices",
            "mgo_open_session",
            "mgo_close_session",
            "mgo_session_status",
            "mgo_observe",
            "mgo_ui_tree",
            "mgo_ai_acquire",
            "mgo_ai_release",
            "mgo_action",
            "mgo_launch_app",
            "mgo_human_takeover",
            "mgo_human_release",
            "mgo_peer_list",
            "mgo_peer_pair",
            "mgo_audit",
            "mgo_metrics",
            "mgo_doctor",
        ] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
        assert_eq!(names.len(), 17);

        // Verify mgo_action exposes complete documented oneOf JSON Schema (not bare object)
        let action_tool = tools
            .iter()
            .find(|t| t["name"] == "mgo_action")
            .expect("mgo_action present");
        let one_of = action_tool["inputSchema"]["properties"]["action"]["oneOf"]
            .as_array()
            .expect("mgo_action action.oneOf must be an array");
        let kinds: Vec<&str> = one_of
            .iter()
            .filter_map(|v| v["properties"]["kind"]["const"].as_str())
            .collect();
        for expected_kind in [
            "tap",
            "swipe",
            "key",
            "text",
            "launch_app",
            "home",
            "back",
            "wait",
            "clipboard_read",
        ] {
            assert!(
                kinds.contains(&expected_kind),
                "mgo_action schema missing action kind {expected_kind}"
            );
        }
        let key_schema = one_of
            .iter()
            .find(|v| v["properties"]["kind"]["const"] == "key")
            .expect("key schema");
        let key_desc = key_schema["properties"]["key"]["description"]
            .as_str()
            .unwrap_or("");
        for key_name in ["Back", "Home", "AppSwitch", "Overview", "Enter"] {
            assert!(
                key_desc.contains(key_name),
                "key schema description should document {key_name}"
            );
        }
    }

    #[tokio::test]
    async fn mcp_drives_phone_desktop_and_paired_remote_targets_end_to_end() {
        let primary = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-mcp-primary".into()),
            node_name: "mcp-primary".into(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .unwrap();
        let remote = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-mcp-remote".into()),
            node_name: "mcp-remote".into(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .unwrap();

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = primary.base_url();
        let rbase = remote.base_url();

        // 1. initialize + tools/list
        let init = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .await;
        assert_eq!(init["result"]["serverInfo"]["name"], "mgo-mcp");
        let list = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        )
        .await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 17);

        // 2. Pair + authorize remote node via mgo_peer_pair on remote & register on primary
        let ch = call_rpc(&http, &rbase, json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"mgo_peer_pair","arguments":{"operation":"init","peer_id":"node-mcp-primary","peer_name":"mcp-primary","base_url":base}}
        })).await;
        let ch_data = &ch["result"]["structuredContent"];
        let _ = call_rpc(&http, &rbase, json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"mgo_peer_pair","arguments":{"operation":"confirm","pairing_id":ch_data["pairing_id"],"code":ch_data["pairing_code"]}}
        })).await;
        let _ = call_rpc(&http, &rbase, json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{"name":"mgo_peer_pair","arguments":{"operation":"authorize","peer_id":"node-mcp-primary"}}
        })).await;
        let _ = http
            .post(format!("{base}/api/v2/peer/register"))
            .json(&json!({
                "peer_id": "node-mcp-remote",
                "peer_name": "mcp-remote",
                "base_url": rbase,
                "platform": Platform::current_host(),
                "shared_key_hex": ch_data["shared_key_hex"],
                "authorized": true
            }))
            .send()
            .await
            .unwrap();

        // 3. mgo_devices discovers phone, desktop, AND paired remote through the exact same tool!
        let devs = call_rpc(&http, &base, json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"mgo_devices","arguments":{}}})).await;
        let dev_ids: Vec<&str> = devs["result"]["structuredContent"]["devices"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["id"].as_str())
            .collect();
        for target in [
            "mock-android-01",
            "mock-desktop-01",
            "remote:node-mcp-remote:mock-android-01",
        ] {
            assert!(dev_ids.contains(&target), "missing {target} in {dev_ids:?}");
            let opened = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":10,"method":"tools/call",
                    "params":{"name":"mgo_open_session","arguments":{"device_id":target}}
                }),
            )
            .await;
            let sid = opened["result"]["structuredContent"]["session_id"]
                .as_str()
                .unwrap();

            let obs = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":11,"method":"tools/call",
                    "params":{"name":"mgo_observe","arguments":{"session_id":sid}}
                }),
            )
            .await;
            let obs_content = obs["result"]["content"].as_array().unwrap();
            assert_eq!(
                obs_content.len(),
                2,
                "mgo_observe with screenshot must return multipart [image, text]"
            );
            assert_eq!(obs_content[0]["type"], "image");
            assert_eq!(obs_content[0]["mimeType"], "image/png");
            assert!(
                obs_content[0]["data"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
                "image content block must contain base64 PNG data"
            );
            assert_eq!(obs_content[1]["type"], "text");
            let meta_text = obs_content[1]["text"].as_str().unwrap();
            assert!(
                !meta_text.contains("png_base64"),
                "mgo_observe text block must NEVER dump png_base64"
            );
            let meta_parsed: Value = serde_json::from_str(meta_text).unwrap();
            assert_eq!(meta_parsed["session_id"], sid);
            assert_eq!(meta_parsed["has_screenshot"], true);
            assert!(meta_parsed["width"].is_u64());
            assert!(meta_parsed["height"].is_u64());
            assert!(meta_parsed["fence_epoch"].is_u64());
            assert!(meta_parsed["owner"].is_object());
            assert!(
                obs["result"]["structuredContent"]
                    .get("png_base64")
                    .is_none(),
                "structuredContent must strip png_base64 to protect LLM context"
            );

            let acq = call_rpc(&http, &base, json!({
                "jsonrpc":"2.0","id":12,"method":"tools/call",
                "params":{"name":"mgo_ai_acquire","arguments":{"session_id":sid,"actor":"mcp-test"}}
            })).await;
            let lease_id = acq["result"]["structuredContent"]["owner"]["lease_id"]
                .as_str()
                .unwrap();
            let fence = acq["result"]["structuredContent"]["fence_epoch"]
                .as_u64()
                .unwrap();

            let act = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":13,"method":"tools/call",
                    "params":{"name":"mgo_action","arguments":{
                        "session_id":sid,"lease_id":lease_id,"expected_fence_epoch":fence,
                        "action":{"kind":"tap","x":120,"y":160}
                    }}
                }),
            )
            .await;
            assert_eq!(
                act["result"]["structuredContent"]["outcome"]["status"],
                "sent"
            );
            assert_eq!(
                act["result"]["structuredContent"]["outcome"]["verified_effect"],
                "confirmed"
            );

            // Human takeover -> AI blocked -> release -> audit verified
            let _ = call_rpc(&http, &base, json!({
                "jsonrpc":"2.0","id":14,"method":"tools/call",
                "params":{"name":"mgo_human_takeover","arguments":{"session_id":sid,"reason":"test"}}
            })).await;
            let status = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":15,"method":"tools/call",
                    "params":{"name":"mgo_session_status","arguments":{"session_id":sid}}
                }),
            )
            .await;
            assert_eq!(
                status["result"]["structuredContent"]["owner"]["kind"],
                "human"
            );
            let err_acq = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":155,"method":"tools/call",
                    "params":{"name":"mgo_ai_acquire","arguments":{"session_id":sid,"actor":"blocked"}}
                }),
            )
            .await;
            assert_eq!(err_acq["result"]["isError"], true);
            let _ = call_rpc(
                &http,
                &base,
                json!({
                    "jsonrpc":"2.0","id":16,"method":"tools/call",
                    "params":{"name":"mgo_human_release","arguments":{"session_id":sid}}
                }),
            )
            .await;
        }

        let peers = call_rpc(&http, &base, json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"mgo_peer_list","arguments":{}}})).await;
        assert_eq!(
            peers["result"]["structuredContent"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let audit = call_rpc(&http, &base, json!({"jsonrpc":"2.0","id":21,"method":"tools/call","params":{"name":"mgo_audit","arguments":{"limit":20}}})).await;
        assert_eq!(
            audit["result"]["structuredContent"]["coverage_complete"],
            true
        );

        // 4. mgo_metrics returns live redacted telemetry (zero secrets/tokens)
        let metrics = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":22,"method":"tools/call","params":{"name":"mgo_metrics","arguments":{}}}),
        )
        .await;
        assert!(metrics["result"].get("isError").is_none());
        let metrics_sc = &metrics["result"]["structuredContent"];
        assert!(metrics_sc["uptime_ms"].is_u64());
        assert_eq!(metrics_sc["is_mock"], true);
        assert!(metrics_sc["active_sessions"].as_u64().unwrap() >= 3);
        assert!(metrics_sc["pending_approvals"].is_u64());
        assert!(metrics_sc["audit"]["current_file_bytes"].is_u64());
        assert!(metrics_sc["audit"]["total_entries"].as_u64().unwrap() > 0);
        let sess_metrics = metrics_sc["sessions"].as_array().unwrap();
        assert!(sess_metrics.len() >= 3);
        assert!(sess_metrics[0]["frames_sent"].is_u64());
        assert!(sess_metrics[0]["frames_dropped"].is_u64());
        assert!(sess_metrics[0]["ws_latency_p50_ms"].is_u64());
        assert!(sess_metrics[0]["ws_latency_p95_ms"].is_u64());
        if let Some(secret_hex) = ch_data["shared_key_hex"].as_str() {
            let serialized_metrics = metrics.to_string();
            assert!(
                !serialized_metrics.contains(secret_hex),
                "mgo_metrics must never leak peer shared_key_hex"
            );
        }

        // 5. mgo_doctor returns bounded cross-platform readiness checks & fix hints
        let doc = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":23,"method":"tools/call","params":{"name":"mgo_doctor","arguments":{}}}),
        )
        .await;
        assert!(doc["result"].get("isError").is_none());
        let doc_sc = &doc["result"]["structuredContent"];
        assert!(doc_sc["host"]["os"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(doc_sc["runtime"]["daemon_reachable"], true);
        assert_eq!(doc_sc["runtime"]["daemon_url"], base);
        let checks = doc_sc["checks"].as_array().unwrap();
        assert!(!checks.is_empty());
        assert!(checks.iter().all(|c| {
            c["component"].is_string()
                && c["status"].is_string()
                && c["summary"].is_string()
                && c.get("fix_hint").is_some()
        }));

        remote.shutdown().await;
        primary.shutdown().await;
    }

    #[tokio::test]
    async fn mcp_metrics_propagates_non_2xx_as_is_error_and_doctor_reports_unreachable_daemon() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // Spin up a minimal loopback HTTP server that always responds 503 to /api/v2/metrics
        let err_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_addr = err_listener.local_addr().unwrap();
        let err_server = tokio::spawn(async move {
            if let Ok((mut sock, _)) = err_listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 31\r\nConnection: close\r\n\r\n{\"error\":\"metrics unavailable\"}";
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let err_base = format!("http://{err_addr}");
        let res = call_rpc(
            &http,
            &err_base,
            json!({"jsonrpc":"2.0","id":99,"method":"tools/call","params":{"name":"mgo_metrics","arguments":{}}}),
        )
        .await;
        assert_eq!(res["result"]["isError"], true);
        assert!(
            res["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("503")
        );
        let _ = err_server.await;

        // Allocate and drop an ephemeral port so loopback connect fails fast for mgo_doctor
        let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);
        let dead_base = format!("http://{dead_addr}");
        let doc = call_rpc(
            &http,
            &dead_base,
            json!({"jsonrpc":"2.0","id":100,"method":"tools/call","params":{"name":"mgo_doctor","arguments":{}}}),
        )
        .await;
        assert!(doc["result"].get("isError").is_none());
        let doc_sc = &doc["result"]["structuredContent"];
        assert_eq!(doc_sc["runtime"]["daemon_reachable"], false);
        let daemon_check = doc_sc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["component"] == "runtime.daemon")
            .expect("runtime.daemon check present");
        assert!(
            daemon_check["fix_hint"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }

    #[tokio::test]
    async fn direction_c_mobile_self_exposed_via_daemon_and_mcp_with_preemption_and_audit() {
        use base64::Engine as _;
        use mgo_backends::{MobileBridgeRequest, MobileBridgeResponse, MobileSelfBackend};
        use mgo_core::{
            CompositeBackend, ControlBackend, ErrorCode, PeerRegistry, RgbaFrame, UiNode,
            encode_rgba_to_png, now_ms,
        };
        use mgo_daemon::{AppState, start_daemon_with_state};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        fn synth_png(seed: u8) -> Vec<u8> {
            let (w, h) = (180u32, 320u32);
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    rgba[i] = seed.wrapping_add((x * 2) as u8);
                    rgba[i + 1] = seed.wrapping_add(y as u8);
                    rgba[i + 2] = 200;
                    rgba[i + 3] = 255;
                }
            }
            encode_rgba_to_png(&RgbaFrame {
                width: w,
                height: h,
                captured_at_ms: now_ms(),
                rgba,
            })
            .unwrap()
        }

        // Spawn loopback Android on-device bridge + HarmonyOS on-device bridge (iOS left absent to verify fail-closed).
        let android_human = Arc::new(AtomicBool::new(false));
        let android_actions = Arc::new(AtomicU32::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let android_addr = listener.local_addr().unwrap();
        let ah = Arc::clone(&android_human);
        let aa = Arc::clone(&android_actions);
        let bridge_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let ah = Arc::clone(&ah);
                let aa = Arc::clone(&aa);
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut br = BufReader::new(r);
                    let mut line = String::new();
                    if br.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: MobileBridgeRequest = match serde_json::from_str(&line) {
                        Ok(v) => v,
                        Err(_) => return,
                    };
                    let resp = match req {
                        MobileBridgeRequest::Health => MobileBridgeResponse {
                            ok: true,
                            bridge: Some("android-accessibility-service".into()),
                            version: Some("2.0".into()),
                            width: Some(180),
                            height: Some(320),
                            human_active: Some(ah.load(Ordering::SeqCst)),
                            ..Default::default()
                        },
                        MobileBridgeRequest::Screenshot => {
                            let png = synth_png((aa.load(Ordering::SeqCst) * 60) as u8);
                            MobileBridgeResponse {
                                ok: true,
                                width: Some(180),
                                height: Some(320),
                                captured_at_ms: Some(now_ms()),
                                png_base64: Some(
                                    base64::engine::general_purpose::STANDARD.encode(png),
                                ),
                                ..Default::default()
                            }
                        }
                        MobileBridgeRequest::UiTree => MobileBridgeResponse {
                            ok: true,
                            nodes: Some(vec![UiNode {
                                id: "android_self_ok".into(),
                                text: "Open".into(),
                                class_name: "android.widget.Button".into(),
                                bounds: [4, 4, 28, 28],
                                clickable: true,
                            }]),
                            ..Default::default()
                        },
                        MobileBridgeRequest::Action { .. } => {
                            if ah.load(Ordering::SeqCst) {
                                MobileBridgeResponse {
                                    ok: false,
                                    code: Some(ErrorCode::HumanControlActive),
                                    error: Some("human touch active".into()),
                                    ..Default::default()
                                }
                            } else {
                                aa.fetch_add(1, Ordering::SeqCst);
                                MobileBridgeResponse {
                                    ok: true,
                                    detail: Some("executed".into()),
                                    ..Default::default()
                                }
                            }
                        }
                        MobileBridgeRequest::HumanInput { .. } => {
                            ah.store(true, Ordering::SeqCst);
                            MobileBridgeResponse {
                                ok: true,
                                detail: Some("preempted".into()),
                                ..Default::default()
                            }
                        }
                    };
                    let mut bytes = serde_json::to_vec(&resp).unwrap();
                    bytes.push(b'\n');
                    let _ = w.write_all(&bytes).await;
                });
            }
        });

        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: false,
            mock_devices: 0,
            node_id: Some("node-mobile-self-c".into()),
            node_name: "mobile-self-phone".into(),
            ..Default::default()
        };
        let peers = Arc::new(PeerRegistry::new());
        let mobile_self = MobileSelfBackend::with_endpoints(
            "node-mobile-self-c",
            Some(android_addr),
            Some("http://127.0.0.1:1".into()), // absent iOS runner -> fail-closed
            Some(SocketAddr::from(([127, 0, 0, 1], 1))), // absent HarmonyOS bridge -> fail-closed
        );
        let composite = Arc::new(CompositeBackend::new(vec![
            Arc::new(mobile_self) as Arc<dyn ControlBackend>
        ]));
        let state =
            AppState::from_config_with_parts(&cfg, "node-mobile-self-c".into(), peers, composite);
        let daemon = start_daemon_with_state(cfg, state).await.unwrap();
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. MCP `mgo_devices` discovers all 3 Direction C devices (Android Ready; iOS & HarmonyOS strictly Unavailable)
        let devs = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"mgo_devices","arguments":{}}}),
        )
        .await;
        let arr = devs["result"]["structuredContent"]["devices"]
            .as_array()
            .unwrap();
        assert_eq!(arr.len(), 3);
        let android_dev = arr
            .iter()
            .find(|d| d["id"] == "mobile-self:android")
            .unwrap();
        assert_eq!(android_dev["state"], "ready");
        assert_eq!(android_dev["target_kind"], "local_mobile");
        let ios_dev = arr.iter().find(|d| d["id"] == "mobile-self:ios").unwrap();
        assert_eq!(ios_dev["state"], "unavailable");
        let harmony_dev = arr
            .iter()
            .find(|d| d["id"] == "mobile-self:harmonyos")
            .unwrap();
        assert_eq!(harmony_dev["state"], "unavailable");

        // 2. Drive `mobile-self:android` through MCP open_session -> observe -> acquire -> action -> Confirmed
        let opened = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mgo_open_session","arguments":{"device_id":"mobile-self:android"}}}),
        )
        .await;
        let sid = opened["result"]["structuredContent"]["session_id"]
            .as_str()
            .unwrap()
            .to_string();

        let obs = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"mgo_observe","arguments":{"session_id":sid}}}),
        )
        .await;
        assert_eq!(obs["result"]["structuredContent"]["width"], 180);
        assert_eq!(
            obs["result"]["structuredContent"]["ui_nodes"][0]["id"],
            "android_self_ok"
        );

        let acq = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mgo_ai_acquire","arguments":{"session_id":sid,"actor":"on-device-ai"}}}),
        )
        .await;
        let lease_id = acq["result"]["structuredContent"]["owner"]["lease_id"]
            .as_str()
            .unwrap()
            .to_string();
        let epoch = acq["result"]["structuredContent"]["fence_epoch"]
            .as_u64()
            .unwrap();

        let act = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"mgo_action","arguments":{
                    "session_id":sid,
                    "lease_id":lease_id,
                    "expected_fence_epoch":epoch,
                    "action":{"kind":"tap","x":12,"y":12}
                }}
            }),
        )
        .await;
        assert_eq!(
            act["result"]["structuredContent"]["outcome"]["status"],
            "sent"
        );
        assert_eq!(
            act["result"]["structuredContent"]["outcome"]["verified_effect"],
            "confirmed"
        );

        // 3. High-risk payment action blocked by approval gate (`APPROVAL_REQUIRED`)
        let blocked = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"mgo_action","arguments":{
                    "session_id":sid,
                    "lease_id":lease_id,
                    "expected_fence_epoch":epoch,
                    "app_id":"com.example.wallet",
                    "action":{"kind":"text","text":"transfer 100"}
                }}
            }),
        )
        .await;
        assert_eq!(blocked["result"]["isError"], true);

        // 4. 0ms human takeover blocks AI + redacted audit complete
        let _ = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"mgo_human_takeover","arguments":{"session_id":sid,"reason":"phone_owner"}}}),
        )
        .await;
        let blocked_ai = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"mgo_ai_acquire","arguments":{"session_id":sid,"actor":"on-device-ai"}}}),
        )
        .await;
        assert_eq!(blocked_ai["result"]["isError"], true);

        let audit = call_rpc(
            &http,
            &base,
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mgo_audit","arguments":{"session_id":sid,"limit":20}}}),
        )
        .await;
        assert_eq!(
            audit["result"]["structuredContent"]["coverage_complete"],
            true
        );

        daemon.shutdown().await;
        bridge_task.abort();
    }

    #[tokio::test]
    async fn mgo_observe_handles_text_only_snapshot_without_png_base64() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sid = Uuid::new_v4().to_string();
        let sid_srv = sid.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                        .await
                        .unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.contains("/observe") {
                        json!({
                            "device_id": "mock-headless-01",
                            "captured_at_ms": 123456,
                            "width": 360,
                            "height": 640,
                            "ui_nodes": [{"id": "btn_1", "text": "OK", "class_name": "Button", "bounds": [0,0,10,10], "clickable": true}],
                            "is_mock": true
                        })
                        .to_string()
                    } else {
                        json!({
                            "session_id": sid_srv,
                            "device_id": "mock-headless-01",
                            "is_mock": true,
                            "owner": { "kind": "idle" },
                            "fence_epoch": 1,
                            "created_at_ms": 1000,
                            "last_activity_ms": 1000
                        })
                        .to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        let obs = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"mgo_observe","arguments":{"session_id":sid}}
            }),
        )
        .await;
        let _ = srv.await;

        assert!(obs["result"].get("isError").is_none());
        let content = obs["result"]["content"].as_array().unwrap();
        assert_eq!(
            content.len(),
            1,
            "text-only snapshot must return 1 text block"
        );
        assert_eq!(content[0]["type"], "text");
        assert_eq!(obs["result"]["structuredContent"]["has_screenshot"], false);
        assert_eq!(obs["result"]["structuredContent"]["session_id"], sid);
        assert_eq!(obs["result"]["structuredContent"]["fence_epoch"], 1);
    }

    #[tokio::test]
    async fn mgo_ui_tree_ai_release_wait_and_close_session_work_end_to_end() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 1,
            node_id: Some("node-mcp-ergonomics".into()),
            node_name: "mcp-ergonomics".into(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = daemon.base_url();

        let opened = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"mgo_open_session","arguments":{"device_id":"mock-android-01"}}
            }),
        )
        .await;
        let sid = opened["result"]["structuredContent"]["session_id"]
            .as_str()
            .unwrap()
            .to_string();

        // 1. mgo_ui_tree returns structured UI tree without any image content block or png_base64
        let tree = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"mgo_ui_tree","arguments":{"session_id":sid}}
            }),
        )
        .await;
        assert!(tree["result"].get("isError").is_none());
        let tree_content = tree["result"]["content"].as_array().unwrap();
        assert_eq!(tree_content.len(), 1);
        assert_eq!(tree_content[0]["type"], "text");
        assert!(
            !tree_content[0]["text"]
                .as_str()
                .unwrap()
                .contains("png_base64")
        );
        assert!(tree["result"]["structuredContent"]["ui_nodes"].is_array());
        assert!(tree["result"]["structuredContent"]["ui_node_count"].is_u64());
        assert_eq!(tree["result"]["structuredContent"]["session_id"], sid);

        // 2. mgo_action wait variant succeeds cleanly
        let wait_res = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"mgo_action","arguments":{"session_id":sid,"action":{"kind":"wait","duration_ms":5}}}
            }),
        )
        .await;
        assert!(wait_res["result"].get("isError").is_none());
        assert_eq!(wait_res["result"]["structuredContent"]["action"], "wait");
        assert_eq!(wait_res["result"]["structuredContent"]["duration_ms"], 5);

        // 3. mgo_ai_release gracefully reports when daemon lacks /ai/release route,
        //    and fails closed if human holds control
        let _ = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"mgo_ai_acquire","arguments":{"session_id":sid,"actor":"claude"}}
            }),
        )
        .await;
        let rel_report = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"mgo_ai_release","arguments":{"session_id":sid}}
            }),
        )
        .await;
        assert!(rel_report["result"].get("isError").is_none());
        assert_eq!(
            rel_report["result"]["structuredContent"]["daemon_supports_ai_release"],
            false
        );

        // Human takeover -> mgo_ai_release MUST fail closed (never close/disturb human)
        let _ = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"mgo_human_takeover","arguments":{"session_id":sid,"reason":"owner"}}
            }),
        )
        .await;
        let rel_human = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":7,"method":"tools/call",
                "params":{"name":"mgo_ai_release","arguments":{"session_id":sid,"close_on_unsupported":true}}
            }),
        )
        .await;
        assert_eq!(rel_human["result"]["isError"], true);
        let _ = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":8,"method":"tools/call",
                "params":{"name":"mgo_human_release","arguments":{"session_id":sid}}
            }),
        )
        .await;

        // 4. mgo_close_session closes the session via DELETE /api/v2/sessions/{id}
        let closed = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":9,"method":"tools/call",
                "params":{"name":"mgo_close_session","arguments":{"session_id":sid}}
            }),
        )
        .await;
        assert!(closed["result"].get("isError").is_none());
        assert_eq!(closed["result"]["structuredContent"]["session_id"], sid);
        let after_close = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc":"2.0","id":10,"method":"tools/call",
                "params":{"name":"mgo_session_status","arguments":{"session_id":sid}}
            }),
        )
        .await;
        assert_eq!(after_close["result"]["isError"], true);

        // 5. Verify mgo_ai_release calls POST /api/v2/sessions/{id}/ai/release directly when daemon supports it
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let fake_sid = Uuid::new_v4().to_string();
        let fake_sid_srv = fake_sid.clone();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                let body = json!({
                    "session_id": fake_sid_srv,
                    "device_id": "mock-android-01",
                    "is_mock": true,
                    "owner": { "kind": "idle" },
                    "fence_epoch": 3,
                    "created_at_ms": 1000,
                    "last_activity_ms": 2000
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });
        let rel_supported = call_rpc(
            &http,
            &format!("http://{addr}"),
            json!({
                "jsonrpc":"2.0","id":11,"method":"tools/call",
                "params":{"name":"mgo_ai_release","arguments":{"session_id":fake_sid}}
            }),
        )
        .await;
        let _ = srv.await;
        assert!(rel_supported["result"].get("isError").is_none());
        assert_eq!(
            rel_supported["result"]["structuredContent"]["owner"]["kind"],
            "idle"
        );
        assert_eq!(
            rel_supported["result"]["structuredContent"]["fence_epoch"],
            3
        );

        daemon.shutdown().await;
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_non_uuid_ids_before_any_http_request() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let srv = tokio::spawn(async move {
            while let Ok((_sock, _)) = listener.accept().await {
                hits_srv.fetch_add(1, Ordering::SeqCst);
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        let valid_uuid = Uuid::new_v4().to_string();

        let bad_sids = [
            format!("../approvals/{valid_uuid}/approve#"),
            format!("{valid_uuid}/human/release#"),
            format!("../approvals/pending/{valid_uuid}"),
            format!("{valid_uuid}?limit=1"),
            format!("{valid_uuid} "),
            format!("urn:uuid:{valid_uuid}"),
            "not-a-uuid".to_string(),
            "".to_string(),
        ];

        for bad in &bad_sids {
            for (tool, args) in [
                ("mgo_ai_release", json!({"session_id": bad})),
                ("mgo_close_session", json!({"session_id": bad})),
                ("mgo_session_status", json!({"session_id": bad})),
                ("mgo_observe", json!({"session_id": bad})),
                ("mgo_ui_tree", json!({"session_id": bad})),
                ("mgo_ai_acquire", json!({"session_id": bad})),
                (
                    "mgo_action",
                    json!({"session_id": bad, "action": {"kind": "home"}}),
                ),
                (
                    "mgo_launch_app",
                    json!({"session_id": bad, "app_id": "com.android.settings"}),
                ),
                ("mgo_human_takeover", json!({"session_id": bad})),
                ("mgo_human_release", json!({"session_id": bad})),
                ("mgo_audit", json!({"session_id": bad})),
            ] {
                let res = call_rpc(
                    &http,
                    &base,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": tool, "arguments": args }
                    }),
                )
                .await;
                assert_eq!(
                    res["result"]["isError"], true,
                    "tool {tool} MUST reject malicious/non-UUID session_id={bad:?}"
                );
            }
        }

        // Also reject malformed optional operation_id, lease_id, and pairing_id before HTTP!
        let bad_op = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "mgo_action",
                    "arguments": {
                        "session_id": valid_uuid,
                        "operation_id": "../bad-op",
                        "action": { "kind": "home" }
                    }
                }
            }),
        )
        .await;
        assert_eq!(bad_op["result"]["isError"], true);

        let bad_lease = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "mgo_action",
                    "arguments": {
                        "session_id": valid_uuid,
                        "lease_id": "not-a-uuid",
                        "expected_fence_epoch": 2,
                        "action": { "kind": "home" }
                    }
                }
            }),
        )
        .await;
        assert_eq!(bad_lease["result"]["isError"], true);

        let bad_pair = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "mgo_peer_pair",
                    "arguments": {
                        "operation": "confirm",
                        "pairing_id": "../evil",
                        "code": "123456"
                    }
                }
            }),
        )
        .await;
        assert_eq!(bad_pair["result"]["isError"], true);

        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "ZERO HTTP requests may reach daemon when UUID validation fails"
        );
        srv.abort();
    }

    #[tokio::test]
    async fn mgo_ai_release_fails_closed_on_unknown_owner_kind() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let delete_hits = Arc::new(AtomicUsize::new(0));
        let delete_hits_srv = Arc::clone(&delete_hits);
        let sid = Uuid::new_v4().to_string();
        let sid_srv = sid.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..4 {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf)
                        .await
                        .unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("DELETE ") {
                        delete_hits_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    let (status, body) = if req.contains("/ai/release") {
                        ("404 Not Found", r#"{"error":"not found"}"#.to_string())
                    } else {
                        // Return unrecognized owner kind (neither "ai", "idle", nor "human")
                        (
                            "200 OK",
                            json!({
                                "session_id": sid_srv,
                                "device_id": "mock-android-01",
                                "is_mock": true,
                                "owner": { "kind": "unknown" },
                                "fence_epoch": 2
                            })
                            .to_string(),
                        )
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        });

        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        // Even with close_on_unsupported=true, unknown owner_kind MUST fail closed and NEVER DELETE!
        let res = call_rpc(
            &http,
            &base,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "mgo_ai_release",
                    "arguments": { "session_id": sid, "close_on_unsupported": true }
                }
            }),
        )
        .await;
        assert_eq!(res["result"]["isError"], true);
        assert!(
            res["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("fail-closed")
        );
        assert_eq!(
            delete_hits.load(Ordering::SeqCst),
            0,
            "mgo_ai_release must NEVER send DELETE when owner kind is unrecognized"
        );
        srv.abort();
    }
}
