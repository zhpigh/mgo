use futures_util::StreamExt;
use mgo_backends::{MockBackend, RemotePeerBackend};
use mgo_core::{
    Action, ActionOutcome, CompositeBackend, ConnectionState, ControlBackend, ControlOwner,
    DaemonMetrics, EffectVerdict, FramePacket, PeerRegistry, Platform, SessionView,
};
use mgo_daemon::{
    AiActionResponse, AppState, DaemonConfig, DevicesResponse, start_daemon_with_state,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Barrier;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

const DEVICE_COUNT: usize = 15;
/// 0-based indices for devices #1, #5, #10, #15 (3 Android + 1 iOS in sorted 10A+5i layout).
const ROTATION_TARGETS: [usize; 4] = [0, 4, 9, 14];
/// Minimum sustained streaming soak window (~2.2s keeps CI fast while proving multi-second stability).
const MIN_SOAK_DURATION: Duration = Duration::from_millis(2_200);
/// Per-round spacing across the 4 takeover rotations (~550ms x 4 = ~2.2s).
const PER_ROUND_BUDGET: Duration = Duration::from_millis(550);
/// Generous upper bound for loopback WS p95 delivery latency across noisy CI runners.
const MAX_WS_P95_MS: u64 = 2_000;

#[derive(Debug, Clone)]
struct TrackedSession {
    session_id: Uuid,
    device_id: String,
    lease_id: Uuid,
    fence_epoch: u64,
    cell: (i32, i32),
}

fn extract_lease_id(view: &SessionView) -> Uuid {
    match view.owner {
        ControlOwner::Ai { lease_id, .. } => lease_id,
        ref other => panic!("expected ControlOwner::Ai, got {other:?}"),
    }
}

fn unique_cell_for(idx: usize) -> (i32, i32) {
    let col = (idx % 3) as i32;
    let row = (idx / 3) as i32;
    (48 + col * 72, 64 + row * 64)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soak_15_mixed_devices_streaming_rotating_takeover_metrics_and_graceful_shutdown() {
    let wall_start = Instant::now();
    let audit_dir = std::env::temp_dir().join(format!("mgo-soak15-{}", Uuid::new_v4()));
    let audit_path = audit_dir.join("audit.jsonl");

    let node_id = "node-soak-15-mixed".to_string();
    let peers = Arc::new(PeerRegistry::new());
    let mock_backend = Arc::new(MockBackend::with_device_count(&node_id, DEVICE_COUNT));
    let composite = Arc::new(CompositeBackend::new(vec![
        Arc::clone(&mock_backend) as Arc<dyn ControlBackend>,
        Arc::new(RemotePeerBackend::new(&node_id, Arc::clone(&peers))) as Arc<dyn ControlBackend>,
    ]));

    let cfg = DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: DEVICE_COUNT,
        node_id: Some(node_id.clone()),
        node_name: "mgo-soak-15".into(),
        audit_path: Some(audit_path.clone()),
        peer_bind_addr: None,
        lan_discovery: None,
        disable_lan_discovery: true,
    };

    let state = AppState::from_config_with_parts(&cfg, node_id, peers, composite);
    let daemon = start_daemon_with_state(cfg, state.clone())
        .await
        .expect("start loopback 15-device mock daemon");

    let base_url = daemon.base_url();
    let ws_base_url = base_url.replace("http://", "ws://");
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("build reqwest client");

    // 1. Discover 15 mock devices and verify exact 10 Android + 5 iOS mix.
    let dev_resp: DevicesResponse = http
        .get(format!("{base_url}/api/v2/devices"))
        .send()
        .await
        .expect("GET /api/v2/devices")
        .error_for_status()
        .expect("devices 200")
        .json()
        .await
        .expect("decode DevicesResponse");
    assert!(dev_resp.node.is_mock);
    assert_eq!(dev_resp.devices.len(), DEVICE_COUNT);
    let android_count = dev_resp
        .devices
        .iter()
        .filter(|d| d.platform == Platform::Android)
        .count();
    let ios_count = dev_resp
        .devices
        .iter()
        .filter(|d| d.platform == Platform::Ios)
        .count();
    assert_eq!(android_count, 10, "expected 10 mock Android devices");
    assert_eq!(ios_count, 5, "expected 5 mock iOS devices");
    for d in &dev_resp.devices {
        assert!(d.is_mock);
        assert_eq!(d.state, ConnectionState::Ready);
    }

    // 2. Open 15 independent sessions and acquire AI leases on all 15 devices.
    let mut tracked: Vec<TrackedSession> = Vec::with_capacity(DEVICE_COUNT);
    for (idx, dev) in dev_resp.devices.iter().enumerate() {
        let open_resp = http
            .post(format!("{base_url}/api/v2/sessions"))
            .json(&json!({ "device_id": dev.id }))
            .send()
            .await
            .expect("open session");
        assert_eq!(open_resp.status(), StatusCode::CREATED);
        let opened: SessionView = open_resp.json().await.expect("decode opened session");
        assert_eq!(opened.fence_epoch, 1);

        let acq_resp = http
            .post(format!(
                "{base_url}/api/v2/sessions/{}/ai/acquire",
                opened.session_id
            ))
            .json(&json!({ "actor": format!("soak-ai-{idx:02}") }))
            .send()
            .await
            .expect("ai acquire");
        assert_eq!(acq_resp.status(), StatusCode::OK);
        let acquired: SessionView = acq_resp.json().await.expect("decode acquired session");
        assert_eq!(acquired.fence_epoch, 2);

        tracked.push(TrackedSession {
            session_id: acquired.session_id,
            device_id: acquired.device_id.clone(),
            lease_id: extract_lease_id(&acquired),
            fence_epoch: acquired.fence_epoch,
            cell: unique_cell_for(idx),
        });
    }

    // 3. Open 15 concurrent WS mirror streams simultaneously and keep all 15 streaming
    //    continuously until graceful `state.shutdown().await` closes them.
    let all_connected = Arc::new(Barrier::new(DEVICE_COUNT + 1));
    let mut ws_tasks = Vec::with_capacity(DEVICE_COUNT);

    for sess in &tracked {
        let ws_url = format!("{ws_base_url}/ws/v2/sessions/{}/mirror", sess.session_id);
        let expected_sid = sess.session_id.to_string();
        let expected_dev = sess.device_id.clone();
        let bar = Arc::clone(&all_connected);

        ws_tasks.push(tokio::spawn(async move {
            let (mut ws, _) = timeout(Duration::from_secs(10), connect_async(&ws_url))
                .await
                .expect("ws connect timeout")
                .expect("ws connect ok");

            let init_msg = timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("ws init timeout")
                .expect("ws stream open")
                .expect("ws init ok");
            let WsMessage::Text(init_txt) = init_msg else {
                panic!("expected JSON init on {expected_dev}, got {init_msg:?}");
            };
            let init_json: Value = serde_json::from_str(&init_txt).expect("parse init json");
            assert_eq!(init_json["type"], "init");
            assert_eq!(init_json["session_id"], expected_sid);
            assert_eq!(init_json["device_id"], expected_dev);
            assert_eq!(init_json["is_mock"], true);

            bar.wait().await;

            let mut client_frames = 0u64;
            let mut last_seq: Option<u32> = None;
            let mut observed_clean_close = false;

            while let Ok(Some(frame_res)) = timeout(Duration::from_secs(10), ws.next()).await {
                match frame_res {
                    Ok(WsMessage::Binary(bin)) => {
                        let (kind, seq, _ts_ms, payload) =
                            FramePacket::parse_ws_binary(&bin).expect("parse ws binary header");
                        assert_eq!(kind, 4, "mock stream emits PNG kind=4");
                        assert!(payload.starts_with(b"\x89PNG\r\n\x1a\n"));
                        if let Some(prev) = last_seq {
                            assert!(
                                seq > prev,
                                "non-monotonic frame seq on {expected_dev}: prev={prev}, seq={seq}"
                            );
                        }
                        last_seq = Some(seq);
                        client_frames += 1;
                    }
                    Ok(WsMessage::Close(_)) => {
                        observed_clean_close = true;
                        break;
                    }
                    Ok(WsMessage::Text(_)) | Ok(WsMessage::Ping(_)) | Ok(WsMessage::Pong(_)) => {}
                    Ok(WsMessage::Frame(_)) => {}
                    Err(_) => {
                        observed_clean_close = true;
                        break;
                    }
                }
            }
            (expected_dev, client_frames, observed_clean_close)
        }));
    }

    // Wait until all 15 WS mirror clients are connected simultaneously.
    all_connected.wait().await;
    assert_eq!(state.active_mirror_streams(), DEVICE_COUNT);
    assert_eq!(mock_backend.active_stream_tasks(), DEVICE_COUNT);

    // Give the initial frame cadence a brief moment so every stream delivers initial + live frames.
    sleep(Duration::from_millis(150)).await;

    // 4. Sustained multi-second streaming soak while rotating human takeover -> 409 check -> release
    //    across devices #1, #5, #10, #15 while all other 14 devices execute AI actions uninterrupted.
    let soak_start = Instant::now();
    let mut mid_soak_metrics: Option<DaemonMetrics> = None;
    let mut total_ai_actions_confirmed = 0usize;
    let mut total_409_blocked = 0usize;

    for (round_num, &target_idx) in ROTATION_TARGETS.iter().enumerate() {
        let round_start = Instant::now();

        // 4a. Human takeover on target device (#1, #5, #10, or #15).
        let target_sid = tracked[target_idx].session_id;
        let takeover_resp = http
            .post(format!(
                "{base_url}/api/v2/sessions/{target_sid}/human/takeover"
            ))
            .json(&json!({ "reason": format!("soak_rotation_round_{round_num}") }))
            .send()
            .await
            .expect("POST human/takeover");
        assert_eq!(takeover_resp.status(), StatusCode::OK);
        let taken: SessionView = takeover_resp.json().await.expect("decode takeover view");
        assert!(matches!(taken.owner, ControlOwner::Human { .. }));
        assert_eq!(taken.fence_epoch, tracked[target_idx].fence_epoch + 1);
        let stale_lease = tracked[target_idx].lease_id;
        let stale_fence = tracked[target_idx].fence_epoch;
        tracked[target_idx].fence_epoch = taken.fence_epoch;

        // 4b. Fire concurrent AI actions across ALL 15 devices simultaneously:
        //     - Target device MUST return 409 HUMAN_CONTROL_ACTIVE.
        //     - All other 14 devices MUST succeed uninterrupted with EffectVerdict::Confirmed.
        let mut action_tasks = Vec::with_capacity(DEVICE_COUNT);
        for (idx, sess) in tracked.iter().enumerate() {
            let http_c = http.clone();
            let url = format!("{base_url}/api/v2/sessions/{}/ai/action", sess.session_id);
            let is_target = idx == target_idx;
            let lease_id = if is_target {
                stale_lease
            } else {
                sess.lease_id
            };
            let fence = if is_target {
                stale_fence
            } else {
                sess.fence_epoch
            };
            let (base_x, base_y) = sess.cell;
            let x = base_x + ((round_num as i32) * 3 - 4);
            let y = base_y + ((round_num as i32) * 2 - 2);

            action_tasks.push(tokio::spawn(async move {
                let resp = http_c
                    .post(&url)
                    .json(&json!({
                        "lease_id": lease_id,
                        "expected_fence_epoch": fence,
                        "operation_id": Uuid::new_v4(),
                        "action": Action::Tap { x, y },
                    }))
                    .send()
                    .await
                    .expect("concurrent AI action");
                let status = resp.status();
                let body: Value = resp.json().await.expect("parse AI action response");
                (idx, is_target, status, body)
            }));
        }

        let mut round_blocked = 0usize;
        let mut round_ok = 0usize;
        for task in action_tasks {
            let (idx, is_target, status, body) = task.await.expect("action task join");
            if is_target {
                assert_eq!(
                    status,
                    StatusCode::CONFLICT,
                    "round={round_num} device idx={idx} must return 409 Conflict, got {status}: {body}"
                );
                assert_eq!(
                    body["code"], "HUMAN_CONTROL_ACTIVE",
                    "round={round_num} device idx={idx} must return HUMAN_CONTROL_ACTIVE, got {body}"
                );
                round_blocked += 1;
            } else {
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "round={round_num} non-preempted device idx={idx} failed: {status} {body}"
                );
                let parsed: AiActionResponse =
                    serde_json::from_value(body).expect("decode AiActionResponse");
                assert!(
                    matches!(
                        parsed.outcome,
                        ActionOutcome::Sent {
                            verified_effect: EffectVerdict::Confirmed,
                            ..
                        }
                    ),
                    "round={round_num} device idx={idx} did not confirm effect: {:?}",
                    parsed.outcome
                );
                round_ok += 1;
            }
        }
        assert_eq!(round_blocked, 1);
        assert_eq!(round_ok, DEVICE_COUNT - 1);
        total_409_blocked += round_blocked;
        total_ai_actions_confirmed += round_ok;

        // 4c. Mid-soak GET /api/v2/metrics verification (on round 1 while device #5 is in human takeover).
        if round_num == 1 {
            let raw_metrics = http
                .get(format!("{base_url}/api/v2/metrics"))
                .send()
                .await
                .expect("GET /api/v2/metrics mid-soak")
                .error_for_status()
                .expect("metrics 200")
                .text()
                .await
                .expect("read metrics body");

            // Redaction check: never leak AI lease UUIDs or secrets.
            for sess in &tracked {
                assert!(
                    !raw_metrics.contains(&sess.lease_id.to_string()),
                    "metrics leaked lease_id for {}",
                    sess.device_id
                );
            }

            let m: DaemonMetrics =
                serde_json::from_str(&raw_metrics).expect("parse mid-soak DaemonMetrics");
            assert!(m.is_mock);
            assert!(m.uptime_ms > 0);
            assert_eq!(m.active_sessions, DEVICE_COUNT);
            assert_eq!(m.total_ws_mirror_clients, DEVICE_COUNT);
            assert_eq!(m.pending_approvals, 0);
            assert!(m.audit.total_entries > 0);
            assert!(m.audit.current_file_bytes > 0);
            assert_eq!(m.sessions.len(), DEVICE_COUNT);

            let by_sid: HashMap<Uuid, _> = m.sessions.iter().map(|s| (s.session_id, s)).collect();
            for (idx, sess) in tracked.iter().enumerate() {
                let sm = by_sid
                    .get(&sess.session_id)
                    .expect("active session present in mid-soak metrics");
                assert_eq!(sm.device_id, sess.device_id);
                assert_eq!(
                    sm.fence_epoch, sess.fence_epoch,
                    "mid-soak fence_epoch mismatch on {}",
                    sess.device_id
                );
                let expected_owner = if idx == target_idx { "human" } else { "ai" };
                assert_eq!(
                    sm.owner_kind, expected_owner,
                    "mid-soak owner_kind mismatch on {}",
                    sess.device_id
                );
                assert!(
                    sm.frames_sent > 0,
                    "expected frames_sent > 0 mid-soak on {}",
                    sess.device_id
                );
                assert!(
                    sm.ws_latency_p95_ms < MAX_WS_P95_MS,
                    "ws_latency_p95_ms={} exceeded bound on {}",
                    sm.ws_latency_p95_ms,
                    sess.device_id
                );
                assert!(sm.ws_latency_p50_ms <= sm.ws_latency_p95_ms);
                assert!(sm.last_activity_ms > 0);
            }
            mid_soak_metrics = Some(m);
        }

        // Maintain sustained streaming cadence across the round.
        let elapsed_round = round_start.elapsed();
        if elapsed_round < PER_ROUND_BUDGET {
            sleep(PER_ROUND_BUDGET - elapsed_round).await;
        }

        // 4d. Release human control on target device and restore fresh AI lease.
        let release_resp = http
            .post(format!(
                "{base_url}/api/v2/sessions/{target_sid}/human/release"
            ))
            .send()
            .await
            .expect("POST human/release");
        assert_eq!(release_resp.status(), StatusCode::OK);
        let released: SessionView = release_resp.json().await.expect("decode release view");
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(released.fence_epoch, tracked[target_idx].fence_epoch + 1);

        let reacquire_resp = http
            .post(format!(
                "{base_url}/api/v2/sessions/{target_sid}/ai/acquire"
            ))
            .json(&json!({ "actor": format!("soak-ai-restored-{round_num}") }))
            .send()
            .await
            .expect("POST ai/acquire after release");
        assert_eq!(reacquire_resp.status(), StatusCode::OK);
        let restored: SessionView = reacquire_resp.json().await.expect("decode restored view");
        assert_eq!(restored.fence_epoch, released.fence_epoch + 1);
        tracked[target_idx].lease_id = extract_lease_id(&restored);
        tracked[target_idx].fence_epoch = restored.fence_epoch;

        // Verify restored AI lease succeeds immediately.
        let (rx, ry) = tracked[target_idx].cell;
        let restored_act = http
            .post(format!("{base_url}/api/v2/sessions/{target_sid}/ai/action"))
            .json(&json!({
                "lease_id": tracked[target_idx].lease_id,
                "expected_fence_epoch": tracked[target_idx].fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Tap { x: rx, y: ry },
            }))
            .send()
            .await
            .expect("restored AI action");
        assert_eq!(restored_act.status(), StatusCode::OK);
        let restored_body: AiActionResponse =
            restored_act.json().await.expect("decode restored action");
        assert!(matches!(
            restored_body.outcome,
            ActionOutcome::Sent {
                verified_effect: EffectVerdict::Confirmed,
                ..
            }
        ));
        total_ai_actions_confirmed += 1;
    }

    assert!(
        mid_soak_metrics.is_some(),
        "mid-soak metrics snapshot must have been verified"
    );

    // Ensure the sustained streaming soak spans at least MIN_SOAK_DURATION (~2.2s).
    if soak_start.elapsed() < MIN_SOAK_DURATION {
        sleep(MIN_SOAK_DURATION - soak_start.elapsed()).await;
    }

    // 5. Final pre-shutdown GET /api/v2/metrics verification after all 4 rotations.
    let final_metrics: DaemonMetrics = http
        .get(format!("{base_url}/api/v2/metrics"))
        .send()
        .await
        .expect("GET /api/v2/metrics end-of-soak")
        .error_for_status()
        .expect("end-of-soak metrics 200")
        .json()
        .await
        .expect("decode end-of-soak DaemonMetrics");

    assert!(final_metrics.is_mock);
    assert!(
        final_metrics.uptime_ms >= 2_000,
        "expected >=2000ms sustained soak uptime, got {}ms",
        final_metrics.uptime_ms
    );
    assert_eq!(final_metrics.active_sessions, DEVICE_COUNT);
    assert_eq!(final_metrics.total_ws_mirror_clients, DEVICE_COUNT);
    assert_eq!(final_metrics.sessions.len(), DEVICE_COUNT);

    let mut total_frames_sent = 0u64;
    let mut total_frames_dropped = 0u64;
    let mut min_frames_sent = u64::MAX;
    let mut max_frames_sent = 0u64;
    let mut max_p50_ms = 0u64;
    let mut max_p95_ms = 0u64;

    let final_by_sid: HashMap<Uuid, _> = final_metrics
        .sessions
        .iter()
        .map(|s| (s.session_id, s))
        .collect();
    for (idx, sess) in tracked.iter().enumerate() {
        let sm = final_by_sid
            .get(&sess.session_id)
            .expect("session present in final metrics");
        assert_eq!(sm.owner_kind, "ai");
        let expected_fence = if ROTATION_TARGETS.contains(&idx) {
            5
        } else {
            2
        };
        assert_eq!(
            sm.fence_epoch, expected_fence,
            "final fence_epoch mismatch on {}",
            sess.device_id
        );
        assert!(
            sm.frames_sent >= 10,
            "expected sustained frames_sent >= 10 on {}, got {}",
            sess.device_id,
            sm.frames_sent
        );
        assert!(
            sm.ws_latency_p95_ms < MAX_WS_P95_MS,
            "final ws_latency_p95_ms={} exceeded bound on {}",
            sm.ws_latency_p95_ms,
            sess.device_id
        );
        total_frames_sent += sm.frames_sent;
        total_frames_dropped += sm.frames_dropped;
        min_frames_sent = min_frames_sent.min(sm.frames_sent);
        max_frames_sent = max_frames_sent.max(sm.frames_sent);
        max_p50_ms = max_p50_ms.max(sm.ws_latency_p50_ms);
        max_p95_ms = max_p95_ms.max(sm.ws_latency_p95_ms);
    }

    // 6. Trigger graceful `state.shutdown().await` while all 15 sessions & 15 WS streams are live
    //    and verify clean teardown with 0 remaining active sessions and 0 hung tasks.
    let shutdown_report = timeout(Duration::from_secs(5), state.shutdown())
        .await
        .expect("state.shutdown() must complete promptly with 15 active WS streams");
    assert!(!shutdown_report.already_shut_down);
    assert_eq!(shutdown_report.sessions_closed, DEVICE_COUNT);
    assert_eq!(shutdown_report.streams_stopped, DEVICE_COUNT);
    assert!(state.is_shutting_down());
    assert!(
        state.sessions.list_sessions().is_empty(),
        "0 active sessions must remain after state.shutdown()"
    );

    // Every single WS client task must observe graceful close/EOF and exit without hanging.
    let mut total_client_frames = 0u64;
    for task in ws_tasks {
        let (dev, client_frames, observed_close) = timeout(Duration::from_secs(5), task)
            .await
            .expect("WS client task must exit promptly on state.shutdown()")
            .expect("WS client task must not panic");
        assert!(
            observed_close,
            "WS client for {dev} must observe clean close/EOF on shutdown"
        );
        assert!(
            client_frames > 0,
            "WS client for {dev} must have received frames during soak"
        );
        total_client_frames += client_frames;
    }

    // Wait briefly for all server-side WS handlers & MockBackend emitter tasks to drop guards.
    let teardown_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while state.active_mirror_streams() > 0 || mock_backend.active_stream_tasks() > 0 {
        assert!(
            tokio::time::Instant::now() < teardown_deadline,
            "hung tasks after state.shutdown(): active_mirror_streams={}, active_stream_tasks={}",
            state.active_mirror_streams(),
            mock_backend.active_stream_tasks()
        );
        sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state.active_mirror_streams(), 0);
    assert_eq!(mock_backend.active_stream_tasks(), 0);

    // Confirm post-shutdown metrics snapshot reports 0 active sessions and 0 WS clients.
    let post_shutdown_metrics = state.metrics();
    assert_eq!(post_shutdown_metrics.active_sessions, 0);
    assert_eq!(post_shutdown_metrics.total_ws_mirror_clients, 0);
    assert!(post_shutdown_metrics.sessions.is_empty());

    // Confirm HTTP listener join handle also exits cleanly with zero hung tasks.
    timeout(Duration::from_secs(5), daemon.shutdown())
        .await
        .expect("daemon server join handles must exit promptly after state.shutdown()");

    println!(
        "SOAK_15DEV_RESULT {}",
        json!({
            "is_mock": true,
            "devices": DEVICE_COUNT,
            "android_devices": android_count,
            "ios_devices": ios_count,
            "wall_clock_ms": wall_start.elapsed().as_millis(),
            "uptime_ms": final_metrics.uptime_ms,
            "total_frames_sent": total_frames_sent,
            "total_client_frames": total_client_frames,
            "min_frames_per_session": min_frames_sent,
            "max_frames_per_session": max_frames_sent,
            "total_frames_dropped": total_frames_dropped,
            "max_ws_latency_p50_ms": max_p50_ms,
            "max_ws_latency_p95_ms": max_p95_ms,
            "rotations_verified": ROTATION_TARGETS.len(),
            "ai_actions_confirmed": total_ai_actions_confirmed,
            "human_takeover_409_blocked": total_409_blocked,
            "audit_file_bytes": final_metrics.audit.current_file_bytes,
            "audit_total_entries": final_metrics.audit.total_entries,
            "audit_rotations": final_metrics.audit.rotation_count,
            "shutdown_sessions_closed": shutdown_report.sessions_closed,
            "shutdown_streams_stopped": shutdown_report.streams_stopped,
        })
    );

    let _ = std::fs::remove_dir_all(&audit_dir);
}
