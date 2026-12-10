use futures_util::{SinkExt, StreamExt};
use mgo_core::{
    Action, ActionOutcome, ApprovalToken, AuditReport, ControlOwner, EffectVerdict, ErrorCode,
    FramePacket, LatencyTracker, PeerChallenge, PeerPublicView, PeerTrustState, Platform,
    SessionView, TargetKind, compute_approval_digest, now_ms,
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

pub async fn run_verify(mock: bool, serial: Option<String>) -> Result<VerifyReport, String> {
    if !mock && serial.is_none() {
        return Err(
            "pass --mock for synthetic verification or --serial <id> for an authorized real device"
                .into(),
        );
    }

    let started = now_ms();
    let daemon = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock,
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
        let wanted = serial.as_deref().unwrap_or("");
        let prefixed = format!("android:{wanted}");
        dev_resp
            .devices
            .iter()
            .find(|d| d.id == wanted || d.id == prefixed)
            .cloned()
            .ok_or_else(|| format!("serial {wanted} not discovered"))?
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
