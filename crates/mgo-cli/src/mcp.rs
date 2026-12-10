use mgo_core::{Action, ControlOwner, SessionView};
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
        if raw.trim().is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(e) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(json!({ "code": -32700, "message": format!("parse error: {e}") })),
                };
                writeln!(stdout, "{}", serde_json::to_string(&resp).unwrap())
                    .map_err(|e| e.to_string())?;
                stdout.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };

        let Some(id) = req.id else {
            // Notification (e.g. notifications/initialized) -> no response
            continue;
        };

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
                match dispatch_tool(&http, &base, name, args).await {
                    Ok(val) => JsonRpcResponse {
                        jsonrpc: "2.0",
                        id,
                        result: Some(json!({
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_default() }]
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
                error: Some(
                    json!({ "code": -32601, "message": format!("unknown method: {other}") }),
                ),
            },
        };

        writeln!(stdout, "{}", serde_json::to_string(&resp).unwrap()).map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "mgo_devices",
            "description": "List discovered local, attached, and paired remote devices",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "mgo_observe",
            "description": "Read-only screenshot + UI tree observation for a session",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" } },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_action",
            "description": "Execute a fenced, idempotent AI action on a session",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "lease_id": { "type": "string" },
                    "expected_fence_epoch": { "type": "integer" },
                    "operation_id": { "type": "string" },
                    "action": { "type": "object" },
                    "app_id": { "type": "string" },
                    "approval_token": { "type": "object" }
                },
                "required": ["session_id", "action"]
            }
        }),
        json!({
            "name": "mgo_launch_app",
            "description": "Launch an app by generic app_id/package/bundle identifier",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "app_id": { "type": "string" }
                },
                "required": ["session_id", "app_id"]
            }
        }),
        json!({
            "name": "mgo_takeover",
            "description": "0ms immediate human takeover preempting AI control",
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
            "name": "mgo_release",
            "description": "Release human control back to Idle",
            "inputSchema": {
                "type": "object",
                "properties": { "session_id": { "type": "string" } },
                "required": ["session_id"]
            }
        }),
        json!({
            "name": "mgo_audit",
            "description": "Query redacted audit trail and coverage/gap status",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        }),
        json!({
            "name": "mgo_peers",
            "description": "List paired and authorized remote peer nodes",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

async fn dispatch_tool(
    http: &reqwest::Client,
    base: &str,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    match name {
        "mgo_devices" => http
            .get(format!("{base}/api/v2/devices"))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json::<Value>()
            .await
            .map_err(|e| e.to_string()),
        "mgo_observe" => {
            let sid = req_str(&args, "session_id")?;
            http.get(format!("{base}/api/v2/sessions/{sid}/observe"))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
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
            });
            if let Some(app_id) = args.get("app_id") {
                body["app_id"] = app_id.clone();
            }
            if let Some(tok) = args.get("approval_token") {
                body["approval_token"] = tok.clone();
            }
            http.post(format!("{base}/api/v2/sessions/{sid}/ai/action"))
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
        }
        "mgo_launch_app" => {
            let sid = req_str(&args, "session_id")?;
            let app_id = req_str(&args, "app_id")?;
            let (lease_id, fence) = resolve_lease(http, base, sid, &args).await?;
            let body = json!({
                "lease_id": lease_id,
                "expected_fence_epoch": fence,
                "operation_id": Uuid::new_v4(),
                "action": Action::LaunchApp { app_id: app_id.to_string() },
                "app_id": app_id,
            });
            http.post(format!("{base}/api/v2/sessions/{sid}/ai/action"))
                .json(&body)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
        }
        "mgo_takeover" => {
            let sid = req_str(&args, "session_id")?;
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("mcp_takeover");
            http.post(format!("{base}/api/v2/sessions/{sid}/human/takeover"))
                .json(&json!({ "reason": reason }))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
        }
        "mgo_release" => {
            let sid = req_str(&args, "session_id")?;
            http.post(format!("{base}/api/v2/sessions/{sid}/human/release"))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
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
            http.get(url)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json::<Value>()
                .await
                .map_err(|e| e.to_string())
        }
        "mgo_peers" => http
            .get(format!("{base}/api/v2/peer/peers"))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json::<Value>()
            .await
            .map_err(|e| e.to_string()),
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
    let acquired: SessionView = http
        .post(format!("{base}/api/v2/sessions/{sid}/ai/acquire"))
        .json(&json!({ "actor": "mgo-mcp" }))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| format!("ai/acquire rejected: {e}"))?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    match acquired.owner {
        ControlOwner::Ai { lease_id, .. } => Ok((lease_id, acquired.fence_epoch)),
        _ => Err("failed to obtain AI lease".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_all_expected_mcp_tools() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()))
            .collect();
        for expected in [
            "mgo_devices",
            "mgo_observe",
            "mgo_action",
            "mgo_launch_app",
            "mgo_takeover",
            "mgo_release",
            "mgo_audit",
            "mgo_peers",
        ] {
            assert!(names.contains(&expected), "missing MCP tool {expected}");
        }
    }
}
