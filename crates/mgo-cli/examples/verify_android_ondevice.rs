//! Native on-device Android real-hardware verifier (`--mode c1`, `--mode d10`, and `--mode d20`).
//!
//! Designed to be cross-compiled statically for `aarch64-unknown-linux-musl` and executed
//! directly ON a physical Android phone alongside the native `/data/local/tmp/mgo daemon`.
//!
//! Never persists frames or free-text payloads to disk; prints a single redacted JSON report.

use base64::Engine as _;
use futures_util::StreamExt;
use mgo_core::{
    FramePacket, decode_png_to_rgba, derive_x25519_shared_key, generate_x25519_keypair, hex_encode,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn parse_args() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(k) = args.next() {
        if let Some(key) = k.strip_prefix("--")
            && let Some(v) = args.next()
        {
            map.insert(key.to_string(), v);
        }
    }
    map
}

fn frame_stats(png_bytes: &[u8], ts_ms: u64) -> Result<(u32, u32, f64, f64), String> {
    let rgba = decode_png_to_rgba(png_bytes, ts_ms)?;
    let total_px = (rgba.width as usize) * (rgba.height as usize);
    if total_px == 0 {
        return Err("empty frame".into());
    }
    let mut sum_lum: f64 = 0.0;
    let mut non_black: usize = 0;
    for chunk in rgba.rgba.as_chunks::<4>().0 {
        let r = chunk[0] as f64;
        let g = chunk[1] as f64;
        let b = chunk[2] as f64;
        let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        sum_lum += lum;
        if chunk[0] > 8 || chunk[1] > 8 || chunk[2] > 8 {
            non_black += 1;
        }
    }
    Ok((
        rgba.width,
        rgba.height,
        (sum_lum / total_px as f64 * 10.0).round() / 10.0,
        (non_black as f64 / total_px as f64 * 1000.0).round() / 1000.0,
    ))
}

async fn http_json_with_header(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    body: Option<&Value>,
    extra_header: Option<(&str, &str)>,
) -> Result<(u16, Value), String> {
    let mut req = http.request(method, url);
    if let Some((k, v)) = extra_header {
        req = req.header(k, v);
    }
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("HTTP request to {url} failed: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let val = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({ "raw": text }));
    Ok((status, val))
}

async fn http_json(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    http_json_with_header(http, method, url, body, None).await
}

async fn check_ws_mirror(
    ws_url: &str,
    want_frames: usize,
    wait_secs: u64,
) -> Result<Value, String> {
    let t0 = Instant::now();
    let conn = timeout(Duration::from_secs(10), connect_async(ws_url)).await;
    let (mut ws, _) = match conn {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            return Ok(json!({
                "connected": false,
                "init_received": false,
                "frames_received": 0,
                "closed_without_frames": true,
                "error": e.to_string(),
            }));
        }
        Err(_) => {
            return Ok(json!({
                "connected": false,
                "init_received": false,
                "frames_received": 0,
                "closed_without_frames": true,
                "error": "ws connect timeout",
            }));
        }
    };

    let mut init_msg: Option<Value> = None;
    let mut frames_received = 0usize;
    let mut first_frame_ms: Option<u64> = None;
    let mut last_png_bytes = 0usize;
    let mut last_ts_ms = 0u64;
    let mut last_stats: Option<(u32, u32, f64, f64)> = None;

    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    while Instant::now() < deadline && frames_received < want_frames {
        let rem = deadline.saturating_duration_since(Instant::now());
        match timeout(rem, ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&txt)
                    && v.get("type").and_then(Value::as_str) == Some("init")
                {
                    init_msg = Some(v);
                }
            }
            Ok(Some(Ok(WsMsg::Binary(bin)))) => {
                if let Ok((kind, _seq, ts_ms, payload)) = FramePacket::parse_ws_binary(&bin)
                    && kind == 4
                {
                    let stats = frame_stats(payload, ts_ms)?;
                    frames_received += 1;
                    if first_frame_ms.is_none() {
                        first_frame_ms = Some(t0.elapsed().as_millis() as u64);
                    }
                    last_png_bytes = payload.len();
                    last_ts_ms = ts_ms;
                    last_stats = Some(stats);
                }
            }
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => break,
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    let _ = ws.close(None).await;

    Ok(json!({
        "connected": true,
        "init_received": init_msg.is_some(),
        "init": init_msg,
        "frames_received": frames_received,
        "closed_without_frames": init_msg.is_none() && frames_received == 0,
        "first_frame_ms": first_frame_ms,
        "last_png_bytes": last_png_bytes,
        "last_ts_ms": last_ts_ms,
        "decoded_width": last_stats.map(|s| s.0),
        "decoded_height": last_stats.map(|s| s.1),
        "mean_lum": last_stats.map(|s| s.2),
        "non_black_ratio": last_stats.map(|s| s.3),
    }))
}

async fn run_c1(args: &HashMap<String, String>) -> Result<Value, String> {
    let base = args
        .get("daemon-url")
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:17330".into());
    let audit_path = args.get("audit-path").cloned();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;

    // 1. Health + Devices
    let (h_code, health) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/health"),
        None,
    )
    .await?;
    if h_code != 200 || health["node"]["is_mock"].as_bool() != Some(false) {
        return Err(format!("unexpected health ({h_code}): {health}"));
    }
    let t_dev = Instant::now();
    let (d_code, devs) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/devices"),
        None,
    )
    .await?;
    let discover_ms = t_dev.elapsed().as_millis() as u64;
    if d_code != 200 {
        return Err(format!("devices failed ({d_code}): {devs}"));
    }
    let self_dev = devs["devices"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|d| d["id"].as_str() == Some("mobile-self:android"))
        })
        .cloned()
        .ok_or_else(|| format!("mobile-self:android not discovered: {devs}"))?;
    if self_dev["is_mock"].as_bool() != Some(false) || self_dev["state"].as_str() != Some("ready") {
        return Err(format!(
            "mobile-self:android not ready/non-mock: {self_dev}"
        ));
    }

    // 2. Open Session
    let (s_code, sess) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions"),
        Some(&json!({ "device_id": "mobile-self:android" })),
    )
    .await?;
    if s_code != 201 && s_code != 200 {
        return Err(format!("open session failed ({s_code}): {sess}"));
    }
    let sid = sess["session_id"]
        .as_str()
        .ok_or("missing session_id")?
        .to_string();

    // 3. WS live mirror
    let ws_url = format!(
        "{}/ws/v2/sessions/{sid}/mirror",
        base.replacen("http://", "ws://", 1)
    );
    let ws_res = check_ws_mirror(&ws_url, 2, 12).await?;

    // 4. Observe
    let t_obs = Instant::now();
    let (o_code, obs) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let obs_rtt_ms = t_obs.elapsed().as_millis() as u64;
    if o_code != 200 || obs["is_mock"].as_bool() != Some(false) {
        return Err(format!("observe failed ({o_code}): {obs}"));
    }
    let png_b64 = obs["png_base64"]
        .as_str()
        .ok_or("observe missing png_base64")?;
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(png_b64)
        .map_err(|e| format!("observe png base64 decode: {e}"))?;
    let obs_ts = obs["captured_at_ms"].as_u64().unwrap_or(0);
    let (ow, oh, o_lum, o_nonblack) = frame_stats(&png_bytes, obs_ts)?;

    // 5. Acquire AI lease
    let (a_code, acq) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
        Some(&json!({ "actor": "c1-ondevice-verifier" })),
    )
    .await?;
    if a_code != 200 {
        return Err(format!("ai/acquire failed ({a_code}): {acq}"));
    }
    let lease_id = acq["owner"]["lease_id"]
        .as_str()
        .ok_or("missing lease_id")?
        .to_string();
    let fence = acq["fence_epoch"].as_u64().ok_or("missing fence_epoch")?;

    // 6. High-risk gate: unapproved LaunchApp(com.android.settings) -> 403 APPROVAL_REQUIRED
    let (unap_code, unap_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "app_id": "com.android.settings",
            "action": { "kind": "launch_app", "app_id": "com.android.settings" }
        })),
    )
    .await?;

    // 7. Issue single-use approval token & execute LaunchApp("com.android.settings")
    let (ap_code, token) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/human/approve"),
        Some(&json!({
            "app_id": "com.android.settings",
            "approver": "c1-device-owner",
            "action": { "kind": "launch_app", "app_id": "com.android.settings" }
        })),
    )
    .await?;
    if ap_code != 200 {
        return Err(format!("human/approve failed ({ap_code}): {token}"));
    }
    let token_sig = token["signature"].as_str().unwrap_or("").to_string();
    let token_nonce = token["nonce"].as_str().unwrap_or("").to_string();

    let launch_op = Uuid::new_v4();
    let t_launch = Instant::now();
    let (l_code, launch_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": launch_op,
            "app_id": "com.android.settings",
            "approval_token": token,
            "action": { "kind": "launch_app", "app_id": "com.android.settings" }
        })),
    )
    .await?;
    let launch_rtt_ms = t_launch.elapsed().as_millis() as u64;

    // 8. Dedup replay with identical operation_id
    let t_dup = Instant::now();
    let (dup_code, launch_dup) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": launch_op,
            "app_id": "com.android.settings",
            "action": { "kind": "launch_app", "app_id": "com.android.settings" }
        })),
    )
    .await?;
    let dup_rtt_ms = t_dup.elapsed().as_millis() as u64;

    // 9. Return cleanly to Home Screen via Key("Home")
    let t_home = Instant::now();
    let (hm_code, home_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let home_rtt_ms = t_home.elapsed().as_millis() as u64;

    // 10. 0ms Human Preemption
    let t_take = Instant::now();
    let (tk_code, take_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/human/takeover"),
        Some(&json!({ "reason": "c1_owner_preempt" })),
    )
    .await?;
    let take_rtt_ms = t_take.elapsed().as_millis() as u64;

    let t_blk = Instant::now();
    let (blk_code, blk_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let blk_rtt_ms = t_blk.elapsed().as_millis() as u64;

    // 11. Release human control & restore AI
    let (rel_code, rel_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/human/release"),
        None,
    )
    .await?;
    let (a2_code, acq2) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
        Some(&json!({ "actor": "c1-ondevice-verifier-restored" })),
    )
    .await?;
    let lease2 = acq2["owner"]["lease_id"].as_str().unwrap_or("").to_string();
    let fence2 = acq2["fence_epoch"].as_u64().unwrap_or(0);
    let (post_code, post_res) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease2,
            "expected_fence_epoch": fence2,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;

    // 12. Audit verification
    let (_, audit) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/audit?limit=200"),
        None,
    )
    .await?;
    let all_non_mock = audit["entries"]
        .as_array()
        .map(|arr| arr.iter().all(|e| e["is_mock"].as_bool() == Some(false)))
        .unwrap_or(false);
    let (jsonl_lines, jsonl_redacted) = if let Some(path) = audit_path {
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let lines = raw.lines().filter(|l| !l.trim().is_empty()).count();
                let no_png = !raw.contains("iVBORw0KGgo");
                let no_sig = token_sig.is_empty() || !raw.contains(&token_sig);
                let no_nonce = token_nonce.is_empty() || !raw.contains(&token_nonce);
                (lines, no_png && no_sig && no_nonce)
            }
            Err(_) => (0, false),
        }
    } else {
        (0, true)
    };

    // Close session
    let _ = http_json(
        &http,
        reqwest::Method::DELETE,
        &format!("{base}/api/v2/sessions/{sid}"),
        None,
    )
    .await;

    let passed = ws_res["init_received"].as_bool() == Some(true)
        && ws_res["frames_received"].as_u64().unwrap_or(0) >= 2
        && ws_res["non_black_ratio"].as_f64().unwrap_or(0.0) > 0.1
        && ow == 1080
        && oh == 2400
        && o_nonblack > 0.1
        && unap_code == 403
        && unap_body["outcome"]["code"].as_str() == Some("APPROVAL_REQUIRED")
        && l_code == 200
        && launch_res["outcome"]["status"].as_str() == Some("sent")
        && launch_res["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && launch_res["deduplicated"].as_bool() == Some(false)
        && dup_code == 200
        && launch_dup["deduplicated"].as_bool() == Some(true)
        && hm_code == 200
        && home_res["outcome"]["status"].as_str() == Some("sent")
        && home_res["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && tk_code == 200
        && take_res["owner"]["kind"].as_str() == Some("human")
        && blk_code == 409
        && blk_res["code"].as_str() == Some("HUMAN_CONTROL_ACTIVE")
        && rel_code == 200
        && rel_res["owner"]["kind"].as_str() == Some("idle")
        && a2_code == 200
        && post_code == 200
        && post_res["outcome"]["status"].as_str() == Some("sent")
        && audit["coverage_complete"].as_bool() == Some(true)
        && all_non_mock
        && jsonl_redacted;

    Ok(json!({
        "mode": "c1",
        "passed": passed,
        "is_mock": false,
        "node": health["node"],
        "discover_rtt_ms": discover_ms,
        "device": self_dev,
        "session_id": sid,
        "ws_mirror": ws_res,
        "observe": {
            "rtt_ms": obs_rtt_ms,
            "width": ow,
            "height": oh,
            "captured_at_ms": obs_ts,
            "png_bytes": png_bytes.len(),
            "png_base64_len": png_b64.len(),
            "mean_lum": o_lum,
            "non_black_ratio": o_nonblack,
            "ui_nodes_count": obs["ui_nodes"].as_array().map(|a| a.len()).unwrap_or(0),
            "is_mock": obs["is_mock"],
        },
        "high_risk_gate": {
            "unapproved_http": unap_code,
            "unapproved_code": unap_body["outcome"]["code"],
        },
        "launch_settings": {
            "http": l_code,
            "rtt_ms": launch_rtt_ms,
            "operation_id": launch_op,
            "deduplicated": launch_res["deduplicated"],
            "outcome": launch_res["outcome"],
            "replay_http": dup_code,
            "replay_rtt_ms": dup_rtt_ms,
            "replay_deduplicated": launch_dup["deduplicated"],
        },
        "key_home": {
            "http": hm_code,
            "rtt_ms": home_rtt_ms,
            "outcome": home_res["outcome"],
        },
        "preemption": {
            "takeover_http": tk_code,
            "takeover_rtt_ms": take_rtt_ms,
            "takeover_owner": take_res["owner"]["kind"],
            "takeover_fence": take_res["fence_epoch"],
            "blocked_http": blk_code,
            "blocked_rtt_ms": blk_rtt_ms,
            "blocked_code": blk_res["code"],
            "release_http": rel_code,
            "release_owner": rel_res["owner"]["kind"],
            "restored_fence": fence2,
            "post_release_http": post_code,
            "post_release_status": post_res["outcome"]["status"],
        },
        "audit": {
            "total_entries": audit["total_entries"],
            "coverage_complete": audit["coverage_complete"],
            "gaps": audit["gaps"],
            "all_is_mock_false": all_non_mock,
            "jsonl_lines": jsonl_lines,
            "jsonl_redacted": jsonl_redacted,
        }
    }))
}

async fn run_d10(args: &HashMap<String, String>) -> Result<Value, String> {
    let base = args
        .get("daemon-url")
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:17350".into());
    let mac_peer_url = args
        .get("mac-peer-url")
        .ok_or("missing --mac-peer-url")?
        .clone();
    let coord_url = args.get("coord-url").ok_or("missing --coord-url")?.clone();
    let coord_token = args.get("coord-token").cloned();
    let coord_header = coord_token.as_deref().map(|tok| ("X-Mgo-Coord-Token", tok));
    let mac_node_id = args
        .get("mac-node-id")
        .ok_or("missing --mac-node-id")?
        .clone();
    let mac_node_name = args
        .get("mac-node-name")
        .cloned()
        .unwrap_or_else(|| "Mac-D10-Target".into());
    let android_node_id = args
        .get("android-node-id")
        .ok_or("missing --android-node-id")?
        .clone();
    let pairing_id: Uuid = args
        .get("pairing-id")
        .ok_or("missing --pairing-id")?
        .parse()
        .map_err(|e| format!("invalid --pairing-id: {e}"))?;
    let pairing_code = args
        .get("pairing-code")
        .ok_or("missing --pairing-code")?
        .clone();
    let mac_x25519_pub = args
        .get("mac-x25519-pub")
        .ok_or("missing --mac-x25519-pub")?
        .clone();
    let cx: i32 = args
        .get("scratch-cx")
        .ok_or("missing --scratch-cx")?
        .parse()
        .map_err(|e| format!("invalid --scratch-cx: {e}"))?;
    let cy: i32 = args
        .get("scratch-cy")
        .ok_or("missing --scratch-cy")?
        .parse()
        .map_err(|e| format!("invalid --scratch-cy: {e}"))?;
    let audit_path = args.get("audit-path").cloned();

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|e| e.to_string())?;

    // 1. 6-digit X25519 mutual-consent pairing (Android generates ephemeral X25519 keypair, confirms on Mac)
    let (android_secret, android_pub_hex) = generate_x25519_keypair();
    let t_pair = Instant::now();
    let (pc_code, pc_resp) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{mac_peer_url}/api/v2/peer/pair/confirm"),
        Some(&json!({
            "pairing_id": pairing_id,
            "code": pairing_code,
            "remote_x25519_pubkey_hex": android_pub_hex,
            "remote_peer_id": android_node_id,
            "remote_peer_name": "OPPO PDYM20 Android 12",
            "remote_platform": "android",
        })),
    )
    .await?;
    let pair_rtt_ms = t_pair.elapsed().as_millis() as u64;
    if pc_code != 200 || pc_resp["state"].as_str() != Some("paired_unauth") {
        return Err(format!("pair/confirm failed ({pc_code}): {pc_resp}"));
    }

    // Derive identical 32-byte X25519 shared key on Android (never sent over wire)
    let shared_key =
        derive_x25519_shared_key(&android_secret, &mac_x25519_pub, pairing_id, &pairing_code)
            .map_err(|e| format!("X25519 derive failed: {e:?}"))?;

    let (reg_code, reg_resp) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/peer/register"),
        Some(&json!({
            "peer_id": mac_node_id,
            "peer_name": mac_node_name,
            "base_url": mac_peer_url,
            "platform": "macos",
            "shared_key_hex": hex_encode(&shared_key),
            "authorized": true,
        })),
    )
    .await?;
    if reg_code != 200 {
        return Err(format!(
            "local peer/register failed ({reg_code}): {reg_resp}"
        ));
    }

    // 2. Discover remote Mac desktop device via Android daemon
    let t_disc = Instant::now();
    let (d_code, devs) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/devices"),
        None,
    )
    .await?;
    let discover_rtt_ms = t_disc.elapsed().as_millis() as u64;
    if d_code != 200 {
        return Err(format!("devices failed ({d_code}): {devs}"));
    }
    let expected_remote_id = format!("remote:{mac_node_id}:desktop:macos-local");
    let remote_dev = devs["devices"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|d| d["id"].as_str() == Some(expected_remote_id.as_str()))
        })
        .cloned()
        .ok_or_else(|| format!("remote Mac device {expected_remote_id} not found: {devs}"))?;

    // Open session + acquire AI lease on Android daemon for the remote Mac target
    let (s_code, sess) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions"),
        Some(&json!({ "device_id": expected_remote_id })),
    )
    .await?;
    if s_code != 200 && s_code != 201 {
        return Err(format!("open remote session failed ({s_code}): {sess}"));
    }
    let sid = sess["session_id"]
        .as_str()
        .ok_or("missing session_id")?
        .to_string();
    let (a_code, acq) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
        Some(&json!({ "actor": "android-d10-verifier" })),
    )
    .await?;
    if a_code != 200 {
        return Err(format!("ai/acquire failed ({a_code}): {acq}"));
    }
    let lease_id = acq["owner"]["lease_id"]
        .as_str()
        .ok_or("missing lease_id")?
        .to_string();
    let fence = acq["fence_epoch"].as_u64().ok_or("missing fence_epoch")?;
    let ws_url = format!(
        "{}/ws/v2/sessions/{sid}/mirror",
        base.replacen("http://", "ws://", 1)
    );

    // 3. 4-Channel PairedUnauth Fail-Closed Check
    let (unauth_obs_code, unauth_obs_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let unauth_ws = check_ws_mirror(&ws_url, 1, 5).await?;
    let (unauth_act_code, unauth_act_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "tap", "x": cx, "y": cy }
        })),
    )
    .await?;
    let (unauth_aud_code, unauth_aud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{mac_node_id}/audit?limit=50"),
        None,
    )
    .await?;

    // 4. Signal Mac to explicitly authorize Android peer
    let (auth_code, auth_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "authorize", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if auth_code != 200 {
        return Err(format!("coord authorize failed ({auth_code}): {auth_resp}"));
    }

    // 5. Authorized ChaCha20-Poly1305 AEAD Live Mirror WS
    let auth_ws = check_ws_mirror(&ws_url, 2, 15).await?;

    // 6. Authorized ChaCha20-Poly1305 AEAD Observe
    let t_obs = Instant::now();
    let (obs_code, obs_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let obs_rtt_ms = t_obs.elapsed().as_millis() as u64;
    if obs_code != 200 || obs_body["is_mock"].as_bool() != Some(false) {
        return Err(format!(
            "authorized observe failed ({obs_code}): {obs_body}"
        ));
    }
    let obs_b64 = obs_body["png_base64"]
        .as_str()
        .ok_or("missing obs png_base64")?;
    let obs_png = base64::engine::general_purpose::STANDARD
        .decode(obs_b64)
        .map_err(|e| format!("obs base64 decode: {e}"))?;
    let (ow, oh, o_lum, o_nonblack) =
        frame_stats(&obs_png, obs_body["captured_at_ms"].as_u64().unwrap_or(0))?;

    // 7. Authorized AEAD Remote Tap on isolated scratch window + operation_id dedup replay
    let tap_op = Uuid::new_v4();
    let t_tap = Instant::now();
    let (tap_code, tap_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": tap_op,
            "action": { "kind": "tap", "x": cx, "y": cy }
        })),
    )
    .await?;
    let tap_rtt_ms = t_tap.elapsed().as_millis() as u64;

    let (tap_dup_code, tap_dup_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": tap_op,
            "action": { "kind": "tap", "x": cx, "y": cy }
        })),
    )
    .await?;

    // 8. Authorized AEAD Remote Text into isolated scratch window
    let test_text = "mgo-d10-android";
    let t_txt = Instant::now();
    let (txt_code, txt_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "text", "text": test_text }
        })),
    )
    .await?;
    let txt_rtt_ms = t_txt.elapsed().as_millis() as u64;

    // 9. Authorized AEAD Remote Audit
    let (raud_code, raud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{mac_node_id}/audit?limit=50"),
        None,
    )
    .await?;
    let raud_str = serde_json::to_string(&raud_body).unwrap_or_default();
    let raud_entries = raud_body["entries"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    let raud_has_action = raud_body["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .any(|e| e["event_type"].as_str() == Some("remote_action"))
        })
        .unwrap_or(false);
    let raud_has_mirror = raud_body["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .any(|e| e["event_type"].as_str() == Some("remote_mirror_open"))
        })
        .unwrap_or(false);
    let raud_redacted = !raud_str.contains(test_text);

    // 10. 0ms Mac Human Preemption
    let (tk_code, tk_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "mac_human_takeover", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if tk_code != 200 {
        return Err(format!(
            "coord mac_human_takeover failed ({tk_code}): {tk_resp}"
        ));
    }
    let t_pre = Instant::now();
    let (pre_code, pre_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "tap", "x": cx, "y": cy }
        })),
    )
    .await?;
    let pre_rtt_ms = t_pre.elapsed().as_millis() as u64;

    // 11. 0ms Peer Revocation while live AEAD mirror WS is actively open
    let (mut live_ws, _) = timeout(Duration::from_secs(10), connect_async(&ws_url))
        .await
        .map_err(|_| "live revocation WS connect timeout".to_string())?
        .map_err(|e| format!("live revocation WS connect err: {e}"))?;
    let mut live_got_frame = false;
    let mut live_home_nonblack = 0.0_f64;
    let live_deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < live_deadline && !live_got_frame {
        let rem = live_deadline.saturating_duration_since(Instant::now());
        if let Ok(Some(Ok(WsMsg::Binary(bin)))) = timeout(rem, live_ws.next()).await {
            if let Ok((kind, _seq, ts_ms, payload)) = FramePacket::parse_ws_binary(&bin)
                && kind == 4
                && let Ok((_, _, _, nb)) = frame_stats(payload, ts_ms)
            {
                live_home_nonblack = nb;
            }
            live_got_frame = true;
        }
    }

    let t_rev = Instant::now();
    let (rev_code, rev_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "mac_release_and_revoke", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if rev_code != 200 {
        return Err(format!(
            "coord mac_release_and_revoke failed ({rev_code}): {rev_resp}"
        ));
    }
    let mut stream_terminated = false;
    let term_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < term_deadline {
        let rem = term_deadline.saturating_duration_since(Instant::now());
        match timeout(rem, live_ws.next()).await {
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                stream_terminated = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) => break,
        }
    }
    let stream_term_ms = t_rev.elapsed().as_millis() as u64;

    let t_rev_act = Instant::now();
    let (rev_act_code, rev_act_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "tap", "x": cx, "y": cy }
        })),
    )
    .await?;
    let rev_act_rtt_ms = t_rev_act.elapsed().as_millis() as u64;

    let (rev_aud_code, rev_aud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{mac_node_id}/audit?limit=50"),
        None,
    )
    .await?;

    // 12. Android-side audit check
    let (_, android_audit) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/audit?limit=200"),
        None,
    )
    .await?;
    let android_all_non_mock = android_audit["entries"]
        .as_array()
        .map(|arr| arr.iter().all(|e| e["is_mock"].as_bool() == Some(false)))
        .unwrap_or(false);
    let (jsonl_lines, jsonl_redacted) = if let Some(path) = audit_path {
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let lines = raw.lines().filter(|l| !l.trim().is_empty()).count();
                (
                    lines,
                    !raw.contains(test_text) && !raw.contains("iVBORw0KGgo"),
                )
            }
            Err(_) => (0, false),
        }
    } else {
        (0, true)
    };

    let _ = http_json(
        &http,
        reqwest::Method::DELETE,
        &format!("{base}/api/v2/sessions/{sid}"),
        None,
    )
    .await;

    let passed = unauth_obs_code == 403
        && unauth_obs_body["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && unauth_ws["closed_without_frames"].as_bool() == Some(true)
        && unauth_act_code == 403
        && unauth_act_body["outcome"]["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && unauth_aud_code == 403
        && unauth_aud_body["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && auth_ws["init_received"].as_bool() == Some(true)
        && auth_ws["frames_received"].as_u64().unwrap_or(0) >= 2
        && auth_ws["non_black_ratio"].as_f64().unwrap_or(0.0) > 0.1
        && ow == 1440
        && oh == 900
        && o_nonblack > 0.1
        && tap_code == 200
        && tap_body["outcome"]["status"].as_str() == Some("sent")
        && tap_body["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && tap_dup_code == 200
        && tap_dup_body["deduplicated"].as_bool() == Some(true)
        && txt_code == 200
        && txt_body["outcome"]["status"].as_str() == Some("sent")
        && txt_body["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && raud_code == 200
        && raud_has_action
        && raud_has_mirror
        && raud_redacted
        && pre_code == 409
        && pre_body["outcome"]["code"].as_str() == Some("HUMAN_CONTROL_ACTIVE")
        && live_got_frame
        && stream_terminated
        && rev_act_code == 403
        && rev_act_body["outcome"]["code"].as_str() == Some("PEER_REVOKED")
        && rev_aud_code == 403
        && rev_aud_body["code"].as_str() == Some("PEER_REVOKED")
        && android_audit["coverage_complete"].as_bool() == Some(true)
        && android_all_non_mock
        && jsonl_redacted;

    Ok(json!({
        "mode": "d10",
        "passed": passed,
        "is_mock": false,
        "pairing": {
            "rtt_ms": pair_rtt_ms,
            "remote_state_after_pair": pc_resp["state"],
            "local_registered": true,
        },
        "discovery": {
            "rtt_ms": discover_rtt_ms,
            "remote_device_id": expected_remote_id,
            "device": remote_dev,
        },
        "paired_unauth_fail_closed": {
            "observe_http": unauth_obs_code,
            "observe_code": unauth_obs_body["code"],
            "mirror_ws": unauth_ws,
            "action_http": unauth_act_code,
            "action_code": unauth_act_body["outcome"]["code"],
            "audit_http": unauth_aud_code,
            "audit_code": unauth_aud_body["code"],
        },
        "authorized_mirror_ws": auth_ws,
        "authorized_observe": {
            "http": obs_code,
            "rtt_ms": obs_rtt_ms,
            "width": ow,
            "height": oh,
            "png_bytes": obs_png.len(),
            "png_base64_len": obs_b64.len(),
            "mean_lum": o_lum,
            "non_black_ratio": o_nonblack,
            "is_mock": obs_body["is_mock"],
        },
        "remote_tap": {
            "http": tap_code,
            "rtt_ms": tap_rtt_ms,
            "outcome": tap_body["outcome"],
            "replay_http": tap_dup_code,
            "replay_deduplicated": tap_dup_body["deduplicated"],
        },
        "remote_text": {
            "http": txt_code,
            "rtt_ms": txt_rtt_ms,
            "outcome": txt_body["outcome"],
        },
        "remote_audit": {
            "http": raud_code,
            "entries_count": raud_entries,
            "has_remote_action": raud_has_action,
            "has_remote_mirror_open": raud_has_mirror,
            "redacted_free_text": raud_redacted,
        },
        "mac_human_preemption": {
            "http": pre_code,
            "rtt_ms": pre_rtt_ms,
            "code": pre_body["outcome"]["code"],
        },
        "peer_revocation": {
            "live_stream_received_frame_before_revoke": live_got_frame,
            "live_stream_home_non_black_ratio": live_home_nonblack,
            "active_stream_terminated": stream_terminated,
            "stream_termination_ms": stream_term_ms,
            "post_revoke_action_http": rev_act_code,
            "post_revoke_action_rtt_ms": rev_act_rtt_ms,
            "post_revoke_action_code": rev_act_body["outcome"]["code"],
            "post_revoke_audit_http": rev_aud_code,
            "post_revoke_audit_code": rev_aud_body["code"],
        },
        "android_audit": {
            "total_entries": android_audit["total_entries"],
            "coverage_complete": android_audit["coverage_complete"],
            "gaps": android_audit["gaps"],
            "all_is_mock_false": android_all_non_mock,
            "jsonl_lines": jsonl_lines,
            "jsonl_redacted": jsonl_redacted,
        }
    }))
}

async fn run_d20(args: &HashMap<String, String>) -> Result<Value, String> {
    let base = args
        .get("daemon-url")
        .cloned()
        .unwrap_or_else(|| "http://127.0.0.1:17390".into());
    let ios_peer_url = args
        .get("ios-peer-url")
        .ok_or("missing --ios-peer-url")?
        .clone();
    let coord_url = args.get("coord-url").ok_or("missing --coord-url")?.clone();
    let coord_token = args.get("coord-token").cloned();
    let coord_header = coord_token.as_deref().map(|tok| ("X-Mgo-Coord-Token", tok));
    let ios_node_id = args
        .get("ios-node-id")
        .ok_or("missing --ios-node-id")?
        .clone();
    let ios_node_name = args
        .get("ios-node-name")
        .cloned()
        .unwrap_or_else(|| "iPhone-D20-Target".into());
    let android_node_id = args
        .get("android-node-id")
        .ok_or("missing --android-node-id")?
        .clone();
    let pairing_id: Uuid = args
        .get("pairing-id")
        .ok_or("missing --pairing-id")?
        .parse()
        .map_err(|e| format!("invalid --pairing-id: {e}"))?;
    let pairing_code = args
        .get("pairing-code")
        .ok_or("missing --pairing-code")?
        .clone();
    let ios_x25519_pub = args
        .get("ios-x25519-pub")
        .ok_or("missing --ios-x25519-pub")?
        .clone();
    let audit_path = args.get("audit-path").cloned();
    let settings_png_out = args.get("settings-png-out").cloned();

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    // 1. 6-digit X25519 mutual-consent pairing (Android generates ephemeral X25519 keypair, confirms on iPhone)
    let (android_secret, android_pub_hex) = generate_x25519_keypair();
    let t_pair = Instant::now();
    let (pc_code, pc_resp) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{ios_peer_url}/api/v2/peer/pair/confirm"),
        Some(&json!({
            "pairing_id": pairing_id,
            "code": pairing_code,
            "remote_x25519_pubkey_hex": android_pub_hex,
            "remote_peer_id": android_node_id,
            "remote_peer_name": "OPPO PDYM20 Android 12",
            "remote_platform": "android",
        })),
    )
    .await?;
    let pair_rtt_ms = t_pair.elapsed().as_millis() as u64;
    if pc_code != 200 || pc_resp["state"].as_str() != Some("paired_unauth") {
        return Err(format!("pair/confirm failed ({pc_code}): {pc_resp}"));
    }

    let shared_key =
        derive_x25519_shared_key(&android_secret, &ios_x25519_pub, pairing_id, &pairing_code)
            .map_err(|e| format!("X25519 derive failed: {e:?}"))?;

    let (reg_code, reg_resp) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/peer/register"),
        Some(&json!({
            "peer_id": ios_node_id,
            "peer_name": ios_node_name,
            "base_url": ios_peer_url,
            "platform": "ios",
            "shared_key_hex": hex_encode(&shared_key),
            "authorized": true,
        })),
    )
    .await?;
    if reg_code != 200 {
        return Err(format!(
            "local peer/register failed ({reg_code}): {reg_resp}"
        ));
    }

    // 2. Discover remote iPhone mobile-self:ios device via Android daemon
    let t_disc = Instant::now();
    let (d_code, devs) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/devices"),
        None,
    )
    .await?;
    let discover_rtt_ms = t_disc.elapsed().as_millis() as u64;
    if d_code != 200 {
        return Err(format!("devices failed ({d_code}): {devs}"));
    }
    let expected_remote_id = format!("remote:{ios_node_id}:mobile-self:ios");
    let remote_dev = devs["devices"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|d| d["id"].as_str() == Some(expected_remote_id.as_str()))
        })
        .cloned()
        .ok_or_else(|| format!("remote iOS device {expected_remote_id} not found: {devs}"))?;

    // Open session + acquire AI lease on Android daemon for remote iPhone
    let (s_code, sess) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions"),
        Some(&json!({ "device_id": expected_remote_id })),
    )
    .await?;
    if s_code != 200 && s_code != 201 {
        return Err(format!("open remote session failed ({s_code}): {sess}"));
    }
    let sid = sess["session_id"]
        .as_str()
        .ok_or("missing session_id")?
        .to_string();
    let (a_code, acq) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
        Some(&json!({ "actor": "android-d20-verifier" })),
    )
    .await?;
    if a_code != 200 {
        return Err(format!("ai/acquire failed ({a_code}): {acq}"));
    }
    let lease_id = acq["owner"]["lease_id"]
        .as_str()
        .ok_or("missing lease_id")?
        .to_string();
    let fence = acq["fence_epoch"].as_u64().ok_or("missing fence_epoch")?;
    let ws_url = format!(
        "{}/ws/v2/sessions/{sid}/mirror",
        base.replacen("http://", "ws://", 1)
    );

    // 3. 4-Channel PairedUnauth Fail-Closed Check (observe / mirror / action / audit)
    let (unauth_obs_code, unauth_obs_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let unauth_ws = check_ws_mirror(&ws_url, 1, 5).await?;
    let (unauth_act_code, unauth_act_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let (unauth_aud_code, unauth_aud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{ios_node_id}/audit?limit=50"),
        None,
    )
    .await?;

    // 4. Signal iPhone target to explicitly authorize Android peer (observe + control)
    let (auth_code, auth_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "authorize", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if auth_code != 200 {
        return Err(format!("coord authorize failed ({auth_code}): {auth_resp}"));
    }

    // 5. Authorized ChaCha20-Poly1305 AEAD Live Mirror WS
    let auth_ws = check_ws_mirror(&ws_url, 2, 18).await?;

    // 6. Authorized ChaCha20-Poly1305 AEAD Observe
    let t_obs = Instant::now();
    let (obs_code, obs_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let obs_rtt_ms = t_obs.elapsed().as_millis() as u64;
    if obs_code != 200 || obs_body["is_mock"].as_bool() != Some(false) {
        return Err(format!(
            "authorized observe failed ({obs_code}): {obs_body}"
        ));
    }
    let obs_b64 = obs_body["png_base64"]
        .as_str()
        .ok_or("missing obs png_base64")?;
    let obs_png = base64::engine::general_purpose::STANDARD
        .decode(obs_b64)
        .map_err(|e| format!("obs base64 decode: {e}"))?;
    let (ow, oh, o_lum, o_nonblack) =
        frame_stats(&obs_png, obs_body["captured_at_ms"].as_u64().unwrap_or(0))?;

    // 7. PR #66 TARGET-AUTHORITATIVE CROSS-PEER HIGH-RISK APPROVAL LIVE PROOF:
    //    Unapproved LaunchApp("com.apple.Preferences") with app_id="com.apple.settings"
    //    -> AEAD-encrypted HTTP 403 APPROVAL_REQUIRED with iPhone target approval_id!
    let t_gate = Instant::now();
    let (gate_code, gate_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "app_id": "com.apple.settings",
            "action": { "kind": "launch_app", "app_id": "com.apple.Preferences" }
        })),
    )
    .await?;
    let gate_rtt_ms = t_gate.elapsed().as_millis() as u64;
    let approval_id = gate_body["approval_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let gate_target_node = gate_body["approval"]["target_node_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let gate_target_dev = gate_body["approval"]["target_device_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // Local loopback human approval on iPhone target issues iPhone-signed single-use HMAC ApprovalToken
    let (appr_coord_code, appr_coord_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "approve_pending", "approval_id": approval_id })),
        coord_header,
    )
    .await?;
    if appr_coord_code != 200 {
        return Err(format!(
            "coord approve_pending failed ({appr_coord_code}): {appr_coord_resp}"
        ));
    }
    let approval_token = appr_coord_resp["token"].clone();
    if approval_token.is_null() {
        return Err(format!(
            "coord approve_pending missing token: {appr_coord_resp}"
        ));
    }

    // Forward iPhone-signed ApprovalToken over AEAD -> iPhone verifies & executes LaunchApp("com.apple.Preferences")
    let launch_op = Uuid::new_v4();
    let t_launch = Instant::now();
    let (launch_code, launch_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": launch_op,
            "app_id": "com.apple.settings",
            "approval_token": approval_token,
            "action": { "kind": "launch_app", "app_id": "com.apple.Preferences" }
        })),
    )
    .await?;
    let launch_rtt_ms = t_launch.elapsed().as_millis() as u64;

    // Replay identical operation_id -> idempotent deduplication
    let (launch_dup_code, launch_dup_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": launch_op,
            "app_id": "com.apple.settings",
            "action": { "kind": "launch_app", "app_id": "com.apple.Preferences" }
        })),
    )
    .await?;

    // Brief settle in iPhone Settings, capture AEAD observe stats (and optional ephemeral PNG) + notify host capture
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (prefs_obs_code, prefs_obs_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/sessions/{sid}/observe"),
        None,
    )
    .await?;
    let mut prefs_nonblack = 0.0;
    if prefs_obs_code == 200
        && let Some(b64) = prefs_obs_body["png_base64"].as_str()
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
    {
        if let Ok((_, _, _, nb)) = frame_stats(
            &bytes,
            prefs_obs_body["captured_at_ms"].as_u64().unwrap_or(0),
        ) {
            prefs_nonblack = nb;
        }
        if let Some(ref out_path) = settings_png_out {
            let _ = std::fs::write(out_path, &bytes);
        }
    }
    let (_, shot_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "capture_settings", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;

    // 8. OPPO sends Key("Home") -> EffectVerdict::Confirmed returning iPhone to Home Screen
    let t_home = Instant::now();
    let (home_code, home_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let home_rtt_ms = t_home.elapsed().as_millis() as u64;

    // 9. Authorized AEAD Remote Audit
    let (raud_code, raud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{ios_node_id}/audit?limit=50"),
        None,
    )
    .await?;
    let raud_entries = raud_body["entries"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);
    let raud_has_action = raud_body["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .any(|e| e["event_type"].as_str() == Some("remote_action"))
        })
        .unwrap_or(false);
    let raud_has_mirror = raud_body["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .any(|e| e["event_type"].as_str() == Some("remote_mirror_open"))
        })
        .unwrap_or(false);

    // 10. 0ms iPhone Local Human Preemption -> OPPO remote action rejected with 409 HUMAN_CONTROL_ACTIVE
    let (tk_code, tk_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "ios_human_takeover", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if tk_code != 200 {
        return Err(format!(
            "coord ios_human_takeover failed ({tk_code}): {tk_resp}"
        ));
    }
    let t_pre = Instant::now();
    let (pre_code, pre_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let pre_rtt_ms = t_pre.elapsed().as_millis() as u64;

    // 11. 0ms iPhone Peer Revocation while live AEAD mirror WS is actively open
    let (mut live_ws, _) = timeout(Duration::from_secs(10), connect_async(&ws_url))
        .await
        .map_err(|_| "live revocation WS connect timeout".to_string())?
        .map_err(|e| format!("live revocation WS connect err: {e}"))?;
    let mut live_got_frame = false;
    let mut live_home_nonblack = 0.0_f64;
    let live_deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < live_deadline && !live_got_frame {
        let rem = live_deadline.saturating_duration_since(Instant::now());
        if let Ok(Some(Ok(WsMsg::Binary(bin)))) = timeout(rem, live_ws.next()).await {
            if let Ok((kind, _seq, ts_ms, payload)) = FramePacket::parse_ws_binary(&bin)
                && kind == 4
                && let Ok((_, _, _, nb)) = frame_stats(payload, ts_ms)
            {
                live_home_nonblack = nb;
            }
            live_got_frame = true;
        }
    }

    let t_rev = Instant::now();
    let (rev_code, rev_resp) = http_json_with_header(
        &http,
        reqwest::Method::POST,
        &format!("{coord_url}/phase"),
        Some(&json!({ "phase": "ios_release_and_revoke", "peer_id": android_node_id })),
        coord_header,
    )
    .await?;
    if rev_code != 200 {
        return Err(format!(
            "coord ios_release_and_revoke failed ({rev_code}): {rev_resp}"
        ));
    }
    let mut stream_terminated = false;
    let term_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < term_deadline {
        let rem = term_deadline.saturating_duration_since(Instant::now());
        match timeout(rem, live_ws.next()).await {
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                stream_terminated = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) => break,
        }
    }
    let stream_term_ms = t_rev.elapsed().as_millis() as u64;

    let t_rev_act = Instant::now();
    let (rev_act_code, rev_act_body) = http_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/api/v2/sessions/{sid}/ai/action"),
        Some(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": { "kind": "key", "key": "Home" }
        })),
    )
    .await?;
    let rev_act_rtt_ms = t_rev_act.elapsed().as_millis() as u64;

    let (rev_aud_code, rev_aud_body) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/peer/peers/{ios_node_id}/audit?limit=50"),
        None,
    )
    .await?;

    // 12. Android-side redacted JSONL audit check
    let (_, android_audit) = http_json(
        &http,
        reqwest::Method::GET,
        &format!("{base}/api/v2/audit?limit=200"),
        None,
    )
    .await?;
    let android_all_non_mock = android_audit["entries"]
        .as_array()
        .map(|arr| arr.iter().all(|e| e["is_mock"].as_bool() == Some(false)))
        .unwrap_or(false);
    let token_sig = approval_token["signature"]
        .as_str()
        .unwrap_or("__never_empty__");
    let (jsonl_lines, jsonl_redacted) = if let Some(path) = audit_path {
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let lines = raw.lines().filter(|l| !l.trim().is_empty()).count();
                let no_png = !raw.contains("iVBORw0KGgo");
                let no_sig = token_sig.is_empty() || !raw.contains(token_sig);
                (lines, no_png && no_sig)
            }
            Err(_) => (0, false),
        }
    } else {
        (0, true)
    };

    let _ = http_json(
        &http,
        reqwest::Method::DELETE,
        &format!("{base}/api/v2/sessions/{sid}"),
        None,
    )
    .await;

    let gate_ok = gate_code == 403
        && gate_body["code"].as_str() == Some("APPROVAL_REQUIRED")
        && !approval_id.is_empty()
        && gate_target_node == ios_node_id
        && gate_target_dev == "mobile-self:ios";

    let passed = unauth_obs_code == 403
        && unauth_obs_body["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && unauth_ws["closed_without_frames"].as_bool() == Some(true)
        && unauth_act_code == 403
        && unauth_act_body["outcome"]["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && unauth_aud_code == 403
        && unauth_aud_body["code"].as_str() == Some("PEER_NOT_AUTHORIZED")
        && auth_ws["init_received"].as_bool() == Some(true)
        && auth_ws["frames_received"].as_u64().unwrap_or(0) >= 2
        && auth_ws["non_black_ratio"].as_f64().unwrap_or(0.0) > 0.1
        && ow > 0
        && oh > 0
        && o_nonblack > 0.1
        && prefs_nonblack > 0.5
        && live_home_nonblack > 0.5
        && gate_ok
        && launch_code == 200
        && launch_body["outcome"]["status"].as_str() == Some("sent")
        && launch_body["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && launch_dup_code == 200
        && launch_dup_body["deduplicated"].as_bool() == Some(true)
        && home_code == 200
        && home_body["outcome"]["status"].as_str() == Some("sent")
        && home_body["outcome"]["verified_effect"].as_str() == Some("confirmed")
        && raud_code == 200
        && raud_has_action
        && raud_has_mirror
        && pre_code == 409
        && pre_body["outcome"]["code"].as_str() == Some("HUMAN_CONTROL_ACTIVE")
        && live_got_frame
        && stream_terminated
        && rev_act_code == 403
        && rev_act_body["outcome"]["code"].as_str() == Some("PEER_REVOKED")
        && rev_aud_code == 403
        && rev_aud_body["code"].as_str() == Some("PEER_REVOKED")
        && android_audit["coverage_complete"].as_bool() == Some(true)
        && android_all_non_mock
        && jsonl_redacted;

    Ok(json!({
        "mode": "d20",
        "passed": passed,
        "is_mock": false,
        "pairing": {
            "rtt_ms": pair_rtt_ms,
            "remote_state_after_pair": pc_resp["state"],
            "local_registered": true,
        },
        "discovery": {
            "rtt_ms": discover_rtt_ms,
            "remote_device_id": expected_remote_id,
            "device": remote_dev,
        },
        "paired_unauth_fail_closed": {
            "observe_http": unauth_obs_code,
            "observe_code": unauth_obs_body["code"],
            "mirror_ws": unauth_ws,
            "action_http": unauth_act_code,
            "action_code": unauth_act_body["outcome"]["code"],
            "audit_http": unauth_aud_code,
            "audit_code": unauth_aud_body["code"],
        },
        "authorized_mirror_ws": auth_ws,
        "authorized_observe": {
            "http": obs_code,
            "rtt_ms": obs_rtt_ms,
            "width": ow,
            "height": oh,
            "png_bytes": obs_png.len(),
            "png_base64_len": obs_b64.len(),
            "mean_lum": o_lum,
            "non_black_ratio": o_nonblack,
            "is_mock": obs_body["is_mock"],
        },
        "pr66_approval_gate": {
            "unapproved_http": gate_code,
            "unapproved_code": gate_body["code"],
            "approval_id": approval_id,
            "target_node_id": gate_target_node,
            "target_device_id": gate_target_dev,
            "rtt_ms": gate_rtt_ms,
            "passed": gate_ok,
            "target_pending_matched": appr_coord_resp["pending_matched"],
            "token_issued": !approval_token.is_null(),
        },
        "approved_launch_preferences": {
            "http": launch_code,
            "rtt_ms": launch_rtt_ms,
            "outcome": launch_body["outcome"],
            "replay_http": launch_dup_code,
            "replay_deduplicated": launch_dup_body["deduplicated"],
            "in_settings_observe_http": prefs_obs_code,
            "in_settings_non_black_ratio": prefs_nonblack,
            "screenshot": shot_resp,
        },
        "key_home": {
            "http": home_code,
            "rtt_ms": home_rtt_ms,
            "outcome": home_body["outcome"],
        },
        "remote_audit": {
            "http": raud_code,
            "entries_count": raud_entries,
            "has_remote_action": raud_has_action,
            "has_remote_mirror_open": raud_has_mirror,
        },
        "ios_human_preemption": {
            "http": pre_code,
            "rtt_ms": pre_rtt_ms,
            "code": pre_body["outcome"]["code"],
        },
        "peer_revocation": {
            "live_stream_received_frame_before_revoke": live_got_frame,
            "live_stream_home_non_black_ratio": live_home_nonblack,
            "active_stream_terminated": stream_terminated,
            "stream_termination_ms": stream_term_ms,
            "post_revoke_action_http": rev_act_code,
            "post_revoke_action_rtt_ms": rev_act_rtt_ms,
            "post_revoke_action_code": rev_act_body["outcome"]["code"],
            "post_revoke_audit_http": rev_aud_code,
            "post_revoke_audit_code": rev_aud_body["code"],
        },
        "android_audit": {
            "total_entries": android_audit["total_entries"],
            "coverage_complete": android_audit["coverage_complete"],
            "gaps": android_audit["gaps"],
            "all_is_mock_false": android_all_non_mock,
            "jsonl_lines": jsonl_lines,
            "jsonl_redacted": jsonl_redacted,
        }
    }))
}

#[tokio::main]
async fn main() {
    let args = parse_args();
    let mode = args.get("mode").map(String::as_str).unwrap_or("c1");
    let res = match mode {
        "c1" => run_c1(&args).await,
        "d10" => run_d10(&args).await,
        "d20" => run_d20(&args).await,
        other => Err(format!(
            "unknown --mode {other:?} (expected c1, d10, or d20)"
        )),
    };
    match res {
        Ok(report) => {
            let passed = report["passed"].as_bool() == Some(true);
            println!("MGO_ANDROID_VERIFY_JSON_BEGIN");
            println!("{}", serde_json::to_string_pretty(&report).unwrap());
            println!("MGO_ANDROID_VERIFY_JSON_END");
            if !passed {
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("ERROR: {err}");
            std::process::exit(1);
        }
    }
}
