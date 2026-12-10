use crate::macos_scratch::ScratchWindowHandle;
use futures_util::{SinkExt, StreamExt};
use mgo_core::{
    Action, ActionOutcome, ApprovalToken, AuditReport, ConnectionState, ControlOwner,
    EffectVerdict, ErrorCode, FramePacket, LatencyTracker, ObserveSnapshot, PeerChallenge,
    PeerPublicView, PeerTrustState, Platform, SessionView, TargetKind, compute_approval_digest,
    now_ms,
};
use mgo_daemon::{AiActionResponse, DaemonConfig, DevicesResponse, start_daemon};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::net::SocketAddr;
use tokio::time::{Duration, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct CheckResult {
    pub id: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct VerifyReport {
    pub is_mock: bool,
    pub target_device_id: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub ws_frames_received: usize,
    pub ws_active_p95_ms: u64,
    pub audit_entries: usize,
    pub audit_coverage_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scratch_summary: Option<Value>,
    pub checks: Vec<CheckResult>,
}

async fn get_json<T: DeserializeOwned>(http: &reqwest::Client, url: &str) -> Result<T, String> {
    http.get(url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json::<T>()
        .await
        .map_err(|e| e.to_string())
}

async fn post_json<T: DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    body: &Value,
) -> Result<T, String> {
    http.post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json::<T>()
        .await
        .map_err(|e| e.to_string())
}

async fn post_empty<T: DeserializeOwned>(http: &reqwest::Client, url: &str) -> Result<T, String> {
    http.post(url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json::<T>()
        .await
        .map_err(|e| e.to_string())
}

fn extract_lease(s: &SessionView) -> Result<Uuid, String> {
    match s.owner {
        ControlOwner::Ai { lease_id, .. } => Ok(lease_id),
        _ => Err("expected AI owner after acquire".into()),
    }
}

pub async fn run_verify(
    mock: bool,
    serial: Option<String>,
    device: Option<String>,
    real_macos_scratch: bool,
) -> Result<VerifyReport, String> {
    let is_macos_scratch = !mock
        && (real_macos_scratch
            || matches!(
                device.as_deref(),
                Some("macos-local" | "desktop:macos-local")
            ));
    if is_macos_scratch {
        return run_real_macos_scratch_verify().await;
    }
    if !mock && serial.is_none() && device.is_none() {
        return Err(
            "pass --mock for synthetic verification, --device macos-local (or --real-macos-scratch) for isolated macOS real-host verification, or --serial <id> for an authorized device"
                .into(),
        );
    }

    let started = now_ms();
    let daemon = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock,
        mock_devices: 2,
        node_id: Some("node-verify-primary".into()),
        node_name: "verify-primary".into(),
        audit_path: None,
    })
    .await?;
    let base = daemon.base_url();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let mut checks = Vec::new();

    // 1. Device discovery & session open (truthful is_mock)
    let dev_resp: DevicesResponse = get_json(&http, &format!("{base}/api/v2/devices")).await?;
    let target_dev = if mock {
        dev_resp
            .devices
            .iter()
            .find(|d| d.id == "mock-android-01")
            .cloned()
            .ok_or_else(|| "mock-android-01 not discovered".to_string())?
    } else {
        let wanted = device.as_deref().or(serial.as_deref()).unwrap_or("");
        let android_prefixed = format!("android:{wanted}");
        let desktop_prefixed = format!("desktop:{wanted}");
        dev_resp
            .devices
            .iter()
            .find(|d| d.id == wanted || d.id == android_prefixed || d.id == desktop_prefixed)
            .cloned()
            .ok_or_else(|| format!("device {wanted} not discovered"))?
    };

    let session: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions"),
        &json!({ "device_id": target_dev.id }),
    )
    .await?;
    let sid = session.session_id;
    checks.push(CheckResult {
        id: "1_discover_and_session".into(),
        passed: target_dev.is_mock == mock && session.is_mock == mock && session.fence_epoch == 1,
        detail: format!(
            "device={} is_mock={} session={sid} fence={}",
            target_dev.id, session.is_mock, session.fence_epoch
        ),
    });

    // 2. Live mirror WebSocket receives frames + measures active-load P95 latency
    let ws_url = format!("ws://{}/ws/v2/sessions/{sid}/mirror", daemon.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| format!("ws connect failed: {e}"))?;
    let (mut saw_init, mut ws_frames_received, mut tracker) =
        (false, 0usize, LatencyTracker::new(64));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while ws_frames_received < 3 && tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(800), ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) if txt.contains("\"type\":\"init\"") => saw_init = true,
            Ok(Some(Ok(WsMsg::Binary(bin)))) => {
                if let Ok((_, _, ts_ms, payload)) = FramePacket::parse_ws_binary(&bin)
                    && !payload.is_empty()
                {
                    ws_frames_received += 1;
                    tracker.record(now_ms().saturating_sub(ts_ms));
                }
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    let ws_active_p95_ms = tracker.stats().p95_ms;
    checks.push(CheckResult {
        id: "2_live_mirror_ws".into(),
        passed: saw_init && ws_frames_received >= 2,
        detail: format!("init={saw_init} frames={ws_frames_received} p95_ms={ws_active_p95_ms}"),
    });

    // 3. AI acquire + Tap -> Confirmed + duplicate operation_id dedup
    let acquired: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions/{sid}/ai/acquire"),
        &json!({ "actor": "verify-ai" }),
    )
    .await?;
    let lease_id = extract_lease(&acquired)?;
    let fence = acquired.fence_epoch;
    let act_url = format!("{base}/api/v2/sessions/{sid}/ai/action");

    let tap_body = json!({
        "lease_id": lease_id, "expected_fence_epoch": fence,
        "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 180, y: 240 },
    });
    let tap_res: AiActionResponse = post_json(&http, &act_url, &tap_body).await?;
    let tap_dup: AiActionResponse = post_json(&http, &act_url, &tap_body).await?;
    let tap_confirmed = matches!(
        tap_res.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    ) && !tap_res.deduplicated;
    checks.push(CheckResult {
        id: "3_ai_tap_effect_and_idempotency".into(),
        passed: tap_confirmed && tap_dup.deduplicated && tap_dup.outcome == tap_res.outcome,
        detail: format!(
            "confirmed={tap_confirmed} deduplicated={}",
            tap_dup.deduplicated
        ),
    });

    // 4. High-risk action rejected (APPROVAL_REQUIRED) without token, succeeds with content-bound token
    let hr_action = Action::Text {
        text: "confirm_payment 42".into(),
    };
    let hr_rej: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({ "lease_id": lease_id, "expected_fence_epoch": fence, "operation_id": Uuid::new_v4(), "action": hr_action }),
    )
    .await?;
    let rejected = matches!(
        hr_rej.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::ApprovalRequired,
            ..
        }
    );
    let hr_ok: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id, "expected_fence_epoch": fence, "operation_id": Uuid::new_v4(),
            "action": hr_action,
            "approval_token": ApprovalToken {
                digest: compute_approval_digest(None, &hr_action),
                approver: "verify-owner".into(),
                issued_at_ms: now_ms(),
            }
        }),
    )
    .await?;
    let accepted = matches!(hr_ok.outcome, ActionOutcome::Sent { .. });
    checks.push(CheckResult {
        id: "4_high_risk_content_bound_approval".into(),
        passed: rejected && accepted,
        detail: format!("rejected_without_token={rejected} accepted_with_token={accepted}"),
    });

    // 5. OutcomeUnknown returned & permanently sealed
    let unk_op = Uuid::new_v4();
    let unk1: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({ "lease_id": lease_id, "expected_fence_epoch": fence, "operation_id": unk_op, "action": Action::Tap { x: 100, y: 200 }, "simulate_unknown_outcome": true }),
    )
    .await?;
    let unk2: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({ "lease_id": lease_id, "expected_fence_epoch": fence, "operation_id": unk_op, "action": Action::Tap { x: 100, y: 200 }, "simulate_unknown_outcome": false }),
    )
    .await?;
    let unk_ok = matches!(unk1.outcome, ActionOutcome::OutcomeUnknown { .. })
        && matches!(unk2.outcome, ActionOutcome::OutcomeUnknown { .. })
        && unk2.deduplicated;
    checks.push(CheckResult {
        id: "5_outcome_unknown_sealed".into(),
        passed: unk_ok,
        detail: format!(
            "first_unknown={} retry_sealed_dedup={}",
            matches!(unk1.outcome, ActionOutcome::OutcomeUnknown { .. }),
            unk2.deduplicated
        ),
    });

    // 6. WS human pointer input -> 0ms preemption, fence bumps, AI rejected HUMAN_CONTROL_ACTIVE, release -> Idle
    ws.send(WsMsg::Text(
        json!({ "type": "pointer_down", "x": 90, "y": 150 })
            .to_string()
            .into(),
    ))
    .await
    .map_err(|e| format!("ws send failed: {e}"))?;
    let mut preempted_msg = false;
    let state_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < state_deadline {
        match timeout(Duration::from_millis(500), ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) if txt.contains("\"type\":\"state\"") => {
                preempted_msg = true;
                break;
            }
            Ok(Some(Ok(WsMsg::Binary(_)))) => continue,
            _ => break,
        }
    }
    let after: SessionView = get_json(&http, &format!("{base}/api/v2/sessions/{sid}")).await?;
    let blocked: Value = post_json(
        &http,
        &act_url,
        &json!({ "lease_id": lease_id, "expected_fence_epoch": after.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 120, y: 120 } }),
    )
    .await?;
    let blocked_human =
        blocked.get("code").and_then(|v| v.as_str()) == Some("HUMAN_CONTROL_ACTIVE");
    let released: SessionView = post_empty(
        &http,
        &format!("{base}/api/v2/sessions/{sid}/human/release"),
    )
    .await?;
    let preempt_ok = preempted_msg
        && matches!(after.owner, ControlOwner::Human { .. })
        && after.fence_epoch > fence
        && blocked_human
        && released.owner == ControlOwner::Idle;
    checks.push(CheckResult {
        id: "6_ws_human_0ms_preemption_and_release".into(),
        passed: preempt_ok,
        detail: format!(
            "fence {fence}->{}->{} blocked_human={blocked_human} released_idle={}",
            after.fence_epoch,
            released.fence_epoch,
            released.owner == ControlOwner::Idle
        ),
    });
    let _ = ws.close(None).await;

    // 7. Audit trail & coverage accounting
    let audit: AuditReport =
        get_json(&http, &format!("{base}/api/v2/audit?session_id={sid}")).await?;
    checks.push(CheckResult {
        id: "7_audit_journal_and_coverage".into(),
        passed: audit.coverage_complete && audit.total_entries >= 6,
        detail: format!(
            "entries={} coverage_complete={}",
            audit.total_entries, audit.coverage_complete
        ),
    });

    // 8. Unified multi-direction check (Direction A Local Desktop + Direction D Dual-Daemon Peer)
    if mock {
        let desk_ok = verify_desktop_and_remote_peer(&http, &base).await?;
        checks.push(desk_ok);
    }

    daemon.shutdown().await;
    Ok(VerifyReport {
        is_mock: mock,
        target_device_id: target_dev.id,
        passed: checks.iter().all(|c| c.passed),
        duration_ms: now_ms().saturating_sub(started),
        ws_frames_received,
        ws_active_p95_ms,
        audit_entries: audit.total_entries,
        audit_coverage_complete: audit.coverage_complete,
        scratch_summary: None,
        checks,
    })
}

async fn run_real_macos_scratch_verify() -> Result<VerifyReport, String> {
    let started = now_ms();
    let daemon = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: false,
        mock_devices: 0,
        node_id: Some("node-verify-macos-a1".into()),
        node_name: "verify-macos-a1".into(),
        audit_path: None,
    })
    .await?;

    let scratch = match ScratchWindowHandle::spawn().await {
        Ok(h) => h,
        Err(e) => {
            daemon.shutdown().await;
            return Err(e);
        }
    };

    let result = run_real_macos_scratch_checks(&daemon, &scratch, started).await;
    scratch.close().await;
    daemon.shutdown().await;
    result
}

async fn run_real_macos_scratch_checks(
    daemon: &mgo_daemon::RunningDaemon,
    scratch: &ScratchWindowHandle,
    started: u64,
) -> Result<VerifyReport, String> {
    let base = daemon.base_url();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let mut checks = Vec::new();

    let [cx, cy] = scratch.center;
    if !scratch.contains_point(cx, cy) {
        return Err(format!(
            "scratch center [{cx}, {cy}] outside safe rect {:?}",
            scratch.cg_rect
        ));
    }

    // 1. Discover desktop:macos-local (is_mock=false, state=Ready) & open S1/S2
    let dev_resp: DevicesResponse = get_json(&http, &format!("{base}/api/v2/devices")).await?;
    let target_dev = dev_resp
        .devices
        .iter()
        .find(|d| d.id == "desktop:macos-local")
        .cloned()
        .ok_or_else(|| "desktop:macos-local not discovered".to_string())?;

    let s1: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions"),
        &json!({ "device_id": target_dev.id }),
    )
    .await?;
    let s2: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions"),
        &json!({ "device_id": target_dev.id }),
    )
    .await?;
    let discover_ok = !target_dev.is_mock
        && target_dev.state == ConnectionState::Ready
        && target_dev.width > 0
        && target_dev.height > 0
        && !s1.is_mock
        && !s2.is_mock
        && s1.fence_epoch == 1;
    checks.push(CheckResult {
        id: "1_discover_and_session".into(),
        passed: discover_ok,
        detail: format!(
            "device={} state={:?} size={}x{} is_mock={} s1={} s2={}",
            target_dev.id,
            target_dev.state,
            target_dev.width,
            target_dev.height,
            target_dev.is_mock,
            s1.session_id,
            s2.session_id
        ),
    });

    // 2. Real observe snapshot + Live mirror WebSocket PNG frames with genuine timestamps
    let obs: ObserveSnapshot = get_json(
        &http,
        &format!("{base}/api/v2/sessions/{}/observe", s1.session_id),
    )
    .await?;
    let obs_now = now_ms();
    let obs_ok = !obs.is_mock
        && obs.width > 0
        && obs.height > 0
        && obs.png_base64.as_ref().is_some_and(|b| !b.is_empty())
        && obs.captured_at_ms > 0
        && obs.captured_at_ms <= obs_now
        && obs_now.saturating_sub(obs.captured_at_ms) < 5_000;

    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, s1.session_id
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| format!("ws connect failed: {e}"))?;
    let (mut saw_init, mut ws_frames_received, mut tracker) =
        (false, 0usize, LatencyTracker::new(64));
    let mut last_ws_ts: u64 = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while ws_frames_received < 3 && tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(2_000), ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) if txt.contains("\"type\":\"init\"") => saw_init = true,
            Ok(Some(Ok(WsMsg::Binary(bin)))) => {
                if let Ok((kind, _, ts_ms, payload)) = FramePacket::parse_ws_binary(&bin)
                    && kind == 4
                    && !payload.is_empty()
                    && ts_ms > 0
                {
                    ws_frames_received += 1;
                    last_ws_ts = ts_ms;
                    tracker.record(now_ms().saturating_sub(ts_ms));
                }
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }
    let ws_active_p95_ms = tracker.stats().p95_ms;
    let _ = ws.close(None).await;
    checks.push(CheckResult {
        id: "2_observe_and_live_mirror_ws".into(),
        passed: obs_ok && saw_init && ws_frames_received >= 2,
        detail: format!(
            "observe={}x{} captured_at_ms={} ws_init={saw_init} ws_frames={ws_frames_received} ws_p95_ms={ws_active_p95_ms} last_ts={last_ws_ts}",
            obs.width, obs.height, obs.captured_at_ms
        ),
    });

    // 3. AI acquire on S2 + Tap + Text("mgo-a1-ok") strictly inside scratch window
    let acq2: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions/{}/ai/acquire", s2.session_id),
        &json!({ "actor": "verify-macos-ai" }),
    )
    .await?;
    let lease_id = extract_lease(&acq2)?;
    let fence = acq2.fence_epoch;
    let act_url = format!("{base}/api/v2/sessions/{}/ai/action", s2.session_id);

    let tap_body = json!({
        "lease_id": lease_id,
        "expected_fence_epoch": fence,
        "operation_id": Uuid::new_v4(),
        "action": Action::Tap { x: cx, y: cy },
    });
    let tap_res: AiActionResponse = post_json(&http, &act_url, &tap_body).await?;
    let tap_dup: AiActionResponse = post_json(&http, &act_url, &tap_body).await?;
    let native_click = scratch.wait_for_mouse_down(1, Duration::from_secs(2)).await;
    let tap_confirmed = matches!(
        tap_res.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    ) && !tap_res.deduplicated;

    let text_res: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": Action::Text { text: "mgo-a1-ok".into() },
        }),
    )
    .await?;
    let native_text = scratch
        .wait_for_text_substring("mgo-a1-ok", Duration::from_secs(2))
        .await;
    let text_confirmed = matches!(
        text_res.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    );

    checks.push(CheckResult {
        id: "3_ai_tap_text_effect_and_idempotency".into(),
        passed: tap_confirmed
            && tap_dup.deduplicated
            && tap_dup.outcome == tap_res.outcome
            && native_click
            && text_confirmed
            && native_text,
        detail: format!(
            "tap_confirmed={tap_confirmed} tap_dedup={} native_click={native_click} text_confirmed={text_confirmed} native_text={native_text}",
            tap_dup.deduplicated
        ),
    });

    // 4. High-risk content-bound approval gate (rejected without token; accepted with token into scratch)
    let hr_action = Action::Text {
        text: " confirm_payment 42".into(),
    };
    let hr_rej: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": hr_action
        }),
    )
    .await?;
    let rejected = matches!(
        hr_rej.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::ApprovalRequired,
            ..
        }
    );
    let hr_ok: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": hr_action,
            "approval_token": ApprovalToken {
                digest: compute_approval_digest(None, &hr_action),
                approver: "verify-macos-owner".into(),
                issued_at_ms: now_ms(),
            }
        }),
    )
    .await?;
    let accepted = matches!(hr_ok.outcome, ActionOutcome::Sent { .. });
    checks.push(CheckResult {
        id: "4_high_risk_content_bound_approval".into(),
        passed: rejected && accepted,
        detail: format!("rejected_without_token={rejected} accepted_with_token={accepted}"),
    });

    // 5. OutcomeUnknown returned & permanently sealed without side effects
    let unk_op = Uuid::new_v4();
    let unk1: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": unk_op,
            "action": Action::Tap { x: cx, y: cy },
            "simulate_unknown_outcome": true
        }),
    )
    .await?;
    let unk2: AiActionResponse = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": unk_op,
            "action": Action::Tap { x: cx, y: cy },
            "simulate_unknown_outcome": false
        }),
    )
    .await?;
    let unk_ok = matches!(unk1.outcome, ActionOutcome::OutcomeUnknown { .. })
        && matches!(unk2.outcome, ActionOutcome::OutcomeUnknown { .. })
        && unk2.deduplicated;
    checks.push(CheckResult {
        id: "5_outcome_unknown_sealed".into(),
        passed: unk_ok,
        detail: format!(
            "first_unknown={} retry_sealed_dedup={}",
            matches!(unk1.outcome, ActionOutcome::OutcomeUnknown { .. }),
            unk2.deduplicated
        ),
    });

    // 6. Cross-session 0ms human preemption: human/input on S1 preempts AI on S2 immediately
    let hx = cx + 20;
    let hy = cy;
    if !scratch.contains_point(hx, hy) {
        return Err("human preemption point outside scratch rect".into());
    }
    let after_human: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions/{}/human/input", s1.session_id),
        &json!({ "type": "pointer_down", "x": hx, "y": hy }),
    )
    .await?;
    let _: SessionView = post_json(
        &http,
        &format!("{base}/api/v2/sessions/{}/human/input", s1.session_id),
        &json!({ "type": "pointer_up", "x": hx, "y": hy }),
    )
    .await?;
    let native_human_click = scratch.wait_for_mouse_down(2, Duration::from_secs(2)).await;
    let s2_after: SessionView =
        get_json(&http, &format!("{base}/api/v2/sessions/{}", s2.session_id)).await?;
    let blocked: Value = post_json(
        &http,
        &act_url,
        &json!({
            "lease_id": lease_id,
            "expected_fence_epoch": fence,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: cx, y: cy }
        }),
    )
    .await?;
    let blocked_human =
        blocked.get("code").and_then(|v| v.as_str()) == Some("HUMAN_CONTROL_ACTIVE");
    let released: SessionView = post_empty(
        &http,
        &format!("{base}/api/v2/sessions/{}/human/release", s1.session_id),
    )
    .await?;
    let s2_released: SessionView =
        get_json(&http, &format!("{base}/api/v2/sessions/{}", s2.session_id)).await?;
    let preempt_ok = matches!(after_human.owner, ControlOwner::Human { .. })
        && matches!(s2_after.owner, ControlOwner::Human { .. })
        && after_human.fence_epoch > s1.fence_epoch
        && s2_after.fence_epoch > fence
        && native_human_click
        && blocked_human
        && released.owner == ControlOwner::Idle
        && s2_released.owner == ControlOwner::Idle;
    checks.push(CheckResult {
        id: "6_cross_session_0ms_human_preemption_and_release".into(),
        passed: preempt_ok,
        detail: format!(
            "s1_fence {}->{}->{} s2_fence {fence}->{}->{} native_human_click={native_human_click} blocked_human={blocked_human} released_idle={}",
            s1.fence_epoch,
            after_human.fence_epoch,
            released.fence_epoch,
            s2_after.fence_epoch,
            s2_released.fence_epoch,
            released.owner == ControlOwner::Idle && s2_released.owner == ControlOwner::Idle
        ),
    });

    // 7. Audit trail completeness + redaction check (no raw free-text in audit)
    let audit: AuditReport = get_json(&http, &format!("{base}/api/v2/audit?limit=100")).await?;
    let audit_serialized = serde_json::to_string(&audit).unwrap_or_default();
    let redacted =
        !audit_serialized.contains("mgo-a1-ok") && !audit_serialized.contains("confirm_payment");
    let all_real = audit.entries.iter().all(|e| !e.is_mock);
    checks.push(CheckResult {
        id: "7_audit_journal_and_coverage".into(),
        passed: audit.coverage_complete && audit.total_entries >= 8 && redacted && all_real,
        detail: format!(
            "entries={} coverage_complete={} redacted={redacted} all_is_mock_false={all_real}",
            audit.total_entries, audit.coverage_complete
        ),
    });

    // Close sessions cleanly
    let _ = http
        .delete(format!("{base}/api/v2/sessions/{}", s1.session_id))
        .send()
        .await;
    let _ = http
        .delete(format!("{base}/api/v2/sessions/{}", s2.session_id))
        .send()
        .await;

    let scratch_events = scratch.events_snapshot().await;
    let click_events = scratch_events
        .iter()
        .filter(|e| e.get("event").and_then(Value::as_str) == Some("mouse_down"))
        .count();
    let key_events = scratch_events
        .iter()
        .filter(|e| e.get("event").and_then(Value::as_str) == Some("key_down"))
        .count();
    let final_text = scratch_events
        .iter()
        .rev()
        .find_map(|e| e.get("accumulated_text").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();

    Ok(VerifyReport {
        is_mock: false,
        target_device_id: target_dev.id,
        passed: checks.iter().all(|c| c.passed),
        duration_ms: now_ms().saturating_sub(started),
        ws_frames_received,
        ws_active_p95_ms,
        audit_entries: audit.total_entries,
        audit_coverage_complete: audit.coverage_complete,
        scratch_summary: Some(json!({
            "cg_rect": scratch.cg_rect,
            "center": scratch.center,
            "pid": scratch.pid,
            "mouse_down_count": click_events,
            "key_down_count": key_events,
            "received_text": final_text,
        })),
        checks,
    })
}

async fn verify_desktop_and_remote_peer(
    http: &reqwest::Client,
    base: &str,
) -> Result<CheckResult, String> {
    // 8a. Direction A: Local Desktop (mock-desktop-01)
    let ds: SessionView = post_json(
        http,
        &format!("{base}/api/v2/sessions"),
        &json!({ "device_id": "mock-desktop-01" }),
    )
    .await?;
    let da: SessionView = post_json(
        http,
        &format!("{base}/api/v2/sessions/{}/ai/acquire", ds.session_id),
        &json!({ "actor": "verify-desktop-ai" }),
    )
    .await?;
    let desk_act: AiActionResponse = post_json(
        http,
        &format!("{base}/api/v2/sessions/{}/ai/action", ds.session_id),
        &json!({ "lease_id": extract_lease(&da)?, "expected_fence_epoch": da.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 200, y: 120 } }),
    )
    .await?;
    let desk_ok = matches!(
        desk_act.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    );

    // 8b. Direction D: Dual-daemon pairing -> pairing != auth -> remote action -> remote human 0ms preemption -> revoke
    let remote = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 2,
        node_id: Some("node-verify-remote".into()),
        node_name: "verify-remote".into(),
        audit_path: None,
    })
    .await?;
    let rbase = remote.base_url();

    let ch: PeerChallenge = post_json(
        http,
        &format!("{rbase}/api/v2/peer/pair/init"),
        &json!({ "peer_id": "node-verify-primary", "peer_name": "verify-primary", "base_url": base, "platform": Platform::current_host() }),
    )
    .await?;
    let confirmed: PeerPublicView = post_json(
        http,
        &format!("{rbase}/api/v2/peer/pair/confirm"),
        &json!({ "pairing_id": ch.pairing_id, "code": ch.pairing_code }),
    )
    .await?;
    let paired_unauth = confirmed.state == PeerTrustState::PairedUnauth;

    let _: PeerPublicView = post_json(
        http,
        &format!("{base}/api/v2/peer/register"),
        &json!({ "peer_id": "node-verify-remote", "peer_name": "verify-remote", "base_url": rbase, "platform": Platform::current_host(), "shared_key_hex": ch.shared_key_hex, "authorized": true }),
    )
    .await?;

    let all: DevicesResponse = get_json(http, &format!("{base}/api/v2/devices")).await?;
    let rdev = all
        .devices
        .into_iter()
        .find(|d| {
            d.target_kind == TargetKind::PairedRemote
                && d.id == "remote:node-verify-remote:mock-android-01"
        })
        .ok_or_else(|| "remote device not discovered via RemotePeerBackend".to_string())?;

    let rs: SessionView = post_json(
        http,
        &format!("{base}/api/v2/sessions"),
        &json!({ "device_id": rdev.id }),
    )
    .await?;
    let ra: SessionView = post_json(
        http,
        &format!("{base}/api/v2/sessions/{}/ai/acquire", rs.session_id),
        &json!({ "actor": "verify-remote-ai" }),
    )
    .await?;
    let rlease = extract_lease(&ra)?;
    let ract_url = format!("{base}/api/v2/sessions/{}/ai/action", rs.session_id);

    // Before authorize -> PEER_NOT_AUTHORIZED
    let unauth: AiActionResponse = post_json(http, &ract_url, &json!({ "lease_id": rlease, "expected_fence_epoch": ra.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 140, y: 200 } })).await?;
    let unauth_blocked = matches!(
        unauth.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::PeerNotAuthorized,
            ..
        }
    );

    // Explicit authorize -> Confirmed remote action
    let _: PeerPublicView = post_json(
        http,
        &format!("{rbase}/api/v2/peer/authorize"),
        &json!({ "peer_id": "node-verify-primary", "scopes": ["observe", "control"] }),
    )
    .await?;
    let ok_act: AiActionResponse = post_json(http, &ract_url, &json!({ "lease_id": rlease, "expected_fence_epoch": ra.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 160, y: 220 } })).await?;
    let remote_ok = matches!(
        ok_act.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    );

    // Remote local human takeover -> HUMAN_CONTROL_ACTIVE blocks remote AI in 0ms
    let rloc: SessionView = post_json(
        http,
        &format!("{rbase}/api/v2/sessions"),
        &json!({ "device_id": "mock-android-01" }),
    )
    .await?;
    let _: SessionView = post_json(
        http,
        &format!("{rbase}/api/v2/sessions/{}/human/takeover", rloc.session_id),
        &json!({ "reason": "remote_owner" }),
    )
    .await?;
    let preempt: AiActionResponse = post_json(http, &ract_url, &json!({ "lease_id": rlease, "expected_fence_epoch": ra.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 170, y: 230 } })).await?;
    let remote_human_0ms = matches!(
        preempt.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::HumanControlActive,
            ..
        }
    );

    // Release human + revoke peer -> PEER_REVOKED drops remote control immediately
    let _: SessionView = post_empty(
        http,
        &format!("{rbase}/api/v2/sessions/{}/human/release", rloc.session_id),
    )
    .await?;
    let _: PeerPublicView = post_json(
        http,
        &format!("{rbase}/api/v2/peer/revoke"),
        &json!({ "peer_id": "node-verify-primary" }),
    )
    .await?;
    let rev: AiActionResponse = post_json(http, &ract_url, &json!({ "lease_id": rlease, "expected_fence_epoch": ra.fence_epoch, "operation_id": Uuid::new_v4(), "action": Action::Tap { x: 180, y: 240 } })).await?;
    let revoke_kills = matches!(
        rev.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::PeerRevoked,
            ..
        }
    );

    remote.shutdown().await;
    Ok(CheckResult {
        id: "8_unified_multi_direction_desktop_and_remote_peer".into(),
        passed: desk_ok
            && paired_unauth
            && unauth_blocked
            && remote_ok
            && remote_human_0ms
            && revoke_kills,
        detail: format!(
            "desktop_A={desk_ok} pair!=auth={paired_unauth}/{unauth_blocked} remote_D_ok={remote_ok} remote_human_0ms={remote_human_0ms} revoke_kills={revoke_kills}"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cross_session_human_preemption_blocks_same_device_ai_only() {
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-cross-sess".into()),
            node_name: "cross-sess".into(),
            audit_path: None,
        })
        .await
        .unwrap();
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        // Mirror UI opens S1 and AI opens S2 on mock-android-01; AI opens S3 on mock-desktop-01.
        let s1: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions"),
            &json!({ "device_id": "mock-android-01" }),
        )
        .await
        .unwrap();
        let s2: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions"),
            &json!({ "device_id": "mock-android-01" }),
        )
        .await
        .unwrap();
        let s3: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions"),
            &json!({ "device_id": "mock-desktop-01" }),
        )
        .await
        .unwrap();

        let acq2: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions/{}/ai/acquire", s2.session_id),
            &json!({ "actor": "ai-phone" }),
        )
        .await
        .unwrap();
        let acq3: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions/{}/ai/acquire", s3.session_id),
            &json!({ "actor": "ai-desktop" }),
        )
        .await
        .unwrap();

        // Human input on Mirror UI session S1 preempts S2 in 0ms!
        let _: SessionView = post_json(
            &http,
            &format!("{base}/api/v2/sessions/{}/human/input", s1.session_id),
            &json!({ "type": "pointer_down", "x": 80, "y": 140 }),
        )
        .await
        .unwrap();

        // S2 AI action on same device MUST be rejected with HUMAN_CONTROL_ACTIVE
        let blocked: Value = post_json(
            &http,
            &format!("{base}/api/v2/sessions/{}/ai/action", s2.session_id),
            &json!({
                "lease_id": extract_lease(&acq2).unwrap(),
                "expected_fence_epoch": acq2.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Tap { x: 100, y: 120 }
            }),
        )
        .await
        .unwrap();
        assert_eq!(blocked["code"], "HUMAN_CONTROL_ACTIVE");

        // S3 AI action on different device MUST succeed unaffected!
        let ok3: AiActionResponse = post_json(
            &http,
            &format!("{base}/api/v2/sessions/{}/ai/action", s3.session_id),
            &json!({
                "lease_id": extract_lease(&acq3).unwrap(),
                "expected_fence_epoch": acq3.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Tap { x: 180, y: 120 }
            }),
        )
        .await
        .unwrap();
        assert!(matches!(
            ok3.outcome,
            ActionOutcome::Sent {
                verified_effect: EffectVerdict::Confirmed,
                ..
            }
        ));

        daemon.shutdown().await;
    }

    #[tokio::test]
    async fn concurrency_1_5_15_isolated_streams_and_preemption() {
        for count in [1usize, 5, 15] {
            let daemon = start_daemon(DaemonConfig {
                bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                mock: true,
                mock_devices: count,
                node_id: Some(format!("node-conc-{count}")),
                node_name: format!("conc-{count}"),
                audit_path: None,
            })
            .await
            .unwrap();
            let base = daemon.base_url();
            let http = reqwest::Client::builder().no_proxy().build().unwrap();

            let devs: DevicesResponse = get_json(&http, &format!("{base}/api/v2/devices"))
                .await
                .unwrap();
            assert_eq!(devs.devices.len(), count);
            if count == 15 {
                let androids = devs
                    .devices
                    .iter()
                    .filter(|d| d.platform == Platform::Android)
                    .count();
                let iphones = devs
                    .devices
                    .iter()
                    .filter(|d| d.platform == Platform::Ios)
                    .count();
                assert_eq!(androids, 10);
                assert_eq!(iphones, 5);
            }

            // Open N sessions + attach N concurrent WS streams + acquire AI leases
            let mut leases = Vec::with_capacity(count);
            let mut ws_tasks = Vec::with_capacity(count);
            for dev in &devs.devices {
                let sess: SessionView = post_json(
                    &http,
                    &format!("{base}/api/v2/sessions"),
                    &json!({ "device_id": dev.id }),
                )
                .await
                .unwrap();
                let acq: SessionView = post_json(
                    &http,
                    &format!("{base}/api/v2/sessions/{}/ai/acquire", sess.session_id),
                    &json!({ "actor": "conc-ai" }),
                )
                .await
                .unwrap();
                let lease = extract_lease(&acq).unwrap();
                let ws_url = format!(
                    "ws://{}/ws/v2/sessions/{}/mirror",
                    daemon.addr, sess.session_id
                );
                ws_tasks.push(tokio::spawn(async move {
                    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
                    let mut got_frame = false;
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                    while !got_frame && tokio::time::Instant::now() < deadline {
                        if let Ok(Some(Ok(WsMsg::Binary(bin)))) =
                            timeout(Duration::from_millis(600), ws.next()).await
                            && FramePacket::parse_ws_binary(&bin).is_ok()
                        {
                            got_frame = true;
                        }
                    }
                    let _ = ws.close(None).await;
                    got_frame
                }));
                leases.push((dev.id.clone(), sess.session_id, lease, acq.fence_epoch));
            }

            for t in ws_tasks {
                assert!(
                    t.await.unwrap(),
                    "every concurrent device stream must deliver frames"
                );
            }

            // Preempt ONLY device #0 with 0ms human takeover
            let _: SessionView = post_json(
                &http,
                &format!("{base}/api/v2/sessions/{}/human/takeover", leases[0].1),
                &json!({ "reason": "human_on_device_0" }),
            )
            .await
            .unwrap();

            // Concurrently run AI Tap across ALL N devices!
            let mut act_tasks = Vec::with_capacity(count);
            for (idx, (_, sid, lease, fence)) in leases.into_iter().enumerate() {
                let http_c = http.clone();
                let base_c = base.clone();
                act_tasks.push(tokio::spawn(async move {
                    let resp: Value = post_json(
                        &http_c,
                        &format!("{base_c}/api/v2/sessions/{sid}/ai/action"),
                        &json!({
                            "lease_id": lease,
                            "expected_fence_epoch": fence,
                            "operation_id": Uuid::new_v4(),
                            "action": Action::Tap { x: 100 + (idx as i32 * 3), y: 140 }
                        }),
                    )
                    .await
                    .unwrap();
                    (idx, resp)
                }));
            }

            for t in act_tasks {
                let (idx, resp) = t.await.unwrap();
                if idx == 0 {
                    assert_eq!(
                        resp["code"], "HUMAN_CONTROL_ACTIVE",
                        "device #0 must fail closed"
                    );
                } else {
                    assert_eq!(
                        resp["outcome"]["status"], "sent",
                        "device #{idx} must remain AI-operable"
                    );
                    assert_eq!(
                        resp["outcome"]["verified_effect"], "confirmed",
                        "device #{idx} effect must confirm"
                    );
                }
            }

            daemon.shutdown().await;
        }
    }
}
