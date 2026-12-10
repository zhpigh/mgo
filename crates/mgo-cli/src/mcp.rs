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
                Ok(val) => JsonRpcResponse {
                    jsonrpc: "2.0",
                    id,
                    result: Some(json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }],
                        "structuredContent": val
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
            "description": "Read-only screenshot (PNG base64) + UI tree snapshot; safe even while human holds control",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" } },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_ai_acquire",
            "description": "Acquire an AI control lease; fails closed with HUMAN_CONTROL_ACTIVE if human holds control",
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
            "name": "mgo_action",
            "description": "Execute a fenced, idempotent AI action (tap/swipe/key/text/launch_app/home/back); returns Sent, NotSent, or permanently sealed OutcomeUnknown",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "lease_id": { "type": "string" },
                    "expected_fence_epoch": { "type": "integer" },
                    "operation_id": { "type": "string" },
                    "action": { "type": "object" },
                    "app_id": { "type": "string" },
                    "approval_token": { "type": "object" },
                    "simulate_unknown_outcome": { "type": "boolean" }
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

async fn dispatch_tool(
    http: &reqwest::Client,
    base: &str,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    match name {
        "mgo_devices" => get_value(http, &format!("{base}/api/v2/devices")).await,
        "mgo_open_session" => {
            let device_id = req_str(&args, "device_id")?;
            post_value(
                http,
                &format!("{base}/api/v2/sessions"),
                Some(&json!({ "device_id": device_id })),
            )
            .await
        }
        "mgo_session_status" => {
            let sid = req_str(&args, "session_id")?;
            get_value(http, &format!("{base}/api/v2/sessions/{sid}")).await
        }
        "mgo_observe" => {
            let sid = req_str(&args, "session_id")?;
            get_value(http, &format!("{base}/api/v2/sessions/{sid}/observe")).await
        }
        "mgo_ai_acquire" => {
            let sid = req_str(&args, "session_id")?;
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
        }
        "mgo_action" => {
            let sid = req_str(&args, "session_id")?;
            let (lease_id, fence) = resolve_lease(http, base, sid, &args).await?;
            let op_id = args
                .get("operation_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
                .unwrap_or_else(Uuid::new_v4);
            let mut body = json!({
                "lease_id": lease_id,
                "expected_fence_epoch": fence,
                "operation_id": op_id,
                "action": args.get("action").cloned().unwrap_or(Value::Null),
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
        }
        "mgo_launch_app" => {
            let sid = req_str(&args, "session_id")?;
            let app_id = req_str(&args, "app_id")?;
            let (lease_id, fence) = resolve_lease(http, base, sid, &args).await?;
            let op_id = args
                .get("operation_id")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
                .unwrap_or_else(Uuid::new_v4);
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
        }
        "mgo_human_takeover" => {
            let sid = req_str(&args, "session_id")?;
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
        }
        "mgo_human_release" => {
            let sid = req_str(&args, "session_id")?;
            post_value(
                http,
                &format!("{base}/api/v2/sessions/{sid}/human/release"),
                None,
            )
            .await
        }
        "mgo_peer_list" => get_value(http, &format!("{base}/api/v2/peer/peers")).await,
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
                }
                "confirm" => {
                    let pairing_id = req_str(&args, "pairing_id")?;
                    let code = req_str(&args, "code")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/pair/confirm"),
                        Some(&json!({ "pairing_id": pairing_id, "code": code })),
                    )
                    .await
                }
                "authorize" => {
                    let peer_id = req_str(&args, "peer_id")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/authorize"),
                        Some(&json!({ "peer_id": peer_id, "scopes": ["observe", "control"] })),
                    )
                    .await
                }
                "revoke" => {
                    let peer_id = req_str(&args, "peer_id")?;
                    post_value(
                        http,
                        &format!("{base}/api/v2/peer/revoke"),
                        Some(&json!({ "peer_id": peer_id })),
                    )
                    .await
                }
                other => Err(format!("unsupported mgo_peer_pair operation: {other}")),
            }
        }
        "mgo_audit" => {
            let mut url = format!("{base}/api/v2/audit");
            let mut qs = Vec::new();
            if let Some(sid) = args.get("session_id").and_then(|v| v.as_str()) {
                qs.push(format!("session_id={sid}"));
            }
            if let Some(lim) = args.get("limit").and_then(|v| v.as_u64()) {
                qs.push(format!("limit={lim}"));
            }
            if !qs.is_empty() {
                url.push('?');
                url.push_str(&qs.join("&"));
            }
            get_value(http, &url).await
        }
        "mgo_metrics" => get_value(http, &format!("{base}/api/v2/metrics")).await,
        "mgo_doctor" => {
            let report = crate::doctor::run_doctor(base).await;
            serde_json::to_value(report).map_err(|e| e.to_string())
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing required parameter: {key}"))
}

async fn resolve_lease(
    http: &reqwest::Client,
    base: &str,
    sid: &str,
    args: &Value,
) -> Result<(Uuid, u64), String> {
    if let (Some(lease), Some(fence)) = (
        args.get("lease_id")
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok()),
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
    fn exposes_all_14_unified_mcp_tools() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
            .collect();
        for expected in [
            "mgo_devices",
            "mgo_open_session",
            "mgo_session_status",
            "mgo_observe",
            "mgo_ai_acquire",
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
        assert_eq!(names.len(), 14);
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
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 14);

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
            assert!(obs["result"]["structuredContent"]["png_base64"].is_string());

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
}
