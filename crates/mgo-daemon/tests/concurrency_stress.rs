use futures_util::StreamExt;
use mgo_backends::{MockBackend, RemotePeerBackend};
use mgo_core::{
    Action, ActionOutcome, CompositeBackend, ConnectionState, ControlBackend, ControlOwner,
    EffectVerdict, FramePacket, LatencyTracker, PeerRegistry, Platform, SessionView,
    decode_png_to_rgba, now_ms,
};
use mgo_daemon::{
    AiActionResponse, AppState, DaemonConfig, DevicesResponse, start_daemon_with_state,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

const CANVAS_DARK_RGB: [u8; 3] = [15, 23, 42];
const FRAMES_PER_STREAM: usize = 6;

fn extract_lease_id(view: &SessionView) -> Uuid {
    match view.owner {
        ControlOwner::Ai { lease_id, .. } => lease_id,
        ref other => panic!("expected ControlOwner::Ai, got {other:?}"),
    }
}

/// Portable best-effort current process RSS in KiB (macOS & Linux; `None` on Windows).
fn current_rss_kib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                let num = rest.split_whitespace().next()?;
                return num.parse::<u64>().ok();
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .ok()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Deterministic, non-overlapping grid coordinates inside the MockBackend body canvas
/// so every device renders its colored target block in a strictly disjoint cell.
fn unique_cell_for(idx: usize, width: u32, height: u32) -> (i32, i32) {
    if width >= 360 && height >= 640 {
        (120, 120)
    } else {
        // 3 columns x 5 rows inside 240x420 safe body region (x in [24..215], y in [48..372]).
        // Cell spacing is 72px horizontal (> 32px block) and 64px vertical (> 24px block).
        let col = (idx % 3) as i32;
        let row = (idx / 3) as i32;
        (48 + col * 72, 64 + row * 64)
    }
}

#[derive(Debug)]
struct StressMetrics {
    device_count: usize,
    android_count: usize,
    ios_count: usize,
    wall_clock_ms: u128,
    frames_delivered: usize,
    ws_p50_ms: u64,
    ws_p95_ms: u64,
    ws_max_ms: u64,
    preempted_device_id: String,
    preemption_isolated: bool,
    other_devices_succeeded: usize,
    rss_before_kib: Option<u64>,
    rss_peak_kib: Option<u64>,
    rss_after_kib: Option<u64>,
    rss_delta_kib: Option<i64>,
    leaked_mirror_streams: usize,
    leaked_backend_tasks: usize,
}

async fn run_scale_benchmark(device_count: usize) -> StressMetrics {
    let wall_start = Instant::now();
    let rss_before_kib = current_rss_kib();

    let node_id = format!("node-stress-{device_count}");
    let peers = Arc::new(PeerRegistry::new());
    let mock_backend = Arc::new(MockBackend::with_device_count(&node_id, device_count));
    let backends: Vec<Arc<dyn ControlBackend>> = vec![
        mock_backend.clone(),
        Arc::new(RemotePeerBackend::new(&node_id, Arc::clone(&peers))),
    ];
    let composite = Arc::new(CompositeBackend::new(backends));

    let cfg = DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: device_count,
        node_id: Some(node_id.clone()),
        node_name: format!("mgo-stress-{device_count}"),
        audit_path: None,
        peer_bind_addr: None,
        lan_discovery: None,
        disable_lan_discovery: true,
    };
    let state = AppState::from_config_with_parts(&cfg, node_id, peers, composite);
    let daemon = start_daemon_with_state(cfg, state)
        .await
        .expect("start loopback stress daemon");

    let base_url = daemon.base_url();
    let ws_base_url = base_url.replace("http://", "ws://");
    let http = Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("build http client");

    // 1. Discover all mock devices and verify synthetic profiles
    let dev_resp: DevicesResponse = http
        .get(format!("{base_url}/api/v2/devices"))
        .send()
        .await
        .expect("GET /api/v2/devices")
        .error_for_status()
        .expect("devices status 200")
        .json()
        .await
        .expect("decode DevicesResponse");

    assert!(dev_resp.node.is_mock);
    assert_eq!(dev_resp.devices.len(), device_count);
    for dev in &dev_resp.devices {
        assert!(dev.is_mock, "stress test must remain strictly synthetic");
        assert_eq!(dev.state, ConnectionState::Ready);
    }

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
    if device_count == 15 {
        assert_eq!(android_count, 10, "15-device profile expects 10 Android");
        assert_eq!(ios_count, 5, "15-device profile expects 5 iOS");
    }

    // 2. Open N independent sessions and acquire AI leases concurrently
    let mut sessions = Vec::with_capacity(device_count);
    let mut cells = Vec::with_capacity(device_count);
    for (idx, dev) in dev_resp.devices.iter().enumerate() {
        let open_resp = http
            .post(format!("{base_url}/api/v2/sessions"))
            .json(&json!({ "device_id": dev.id }))
            .send()
            .await
            .expect("open session");
        assert_eq!(open_resp.status(), StatusCode::CREATED);
        let opened: SessionView = open_resp.json().await.expect("decode SessionView");
        assert_eq!(opened.device_id, dev.id);
        assert!(opened.is_mock);

        let acq_resp = http
            .post(format!(
                "{base_url}/api/v2/sessions/{}/ai/acquire",
                opened.session_id
            ))
            .json(&json!({ "actor": format!("stress-ai-{idx:02}") }))
            .send()
            .await
            .expect("ai acquire");
        assert_eq!(acq_resp.status(), StatusCode::OK);
        let acquired: SessionView = acq_resp.json().await.expect("decode acquired session");
        assert!(matches!(acquired.owner, ControlOwner::Ai { .. }));

        cells.push(unique_cell_for(idx, dev.width, dev.height));
        sessions.push(acquired);
    }

    // 3. Position each device's visual target block at its unique disjoint grid cell
    //    so pixel-level verification can prove zero cross-device frame leakage.
    let mut init_tap_tasks = Vec::with_capacity(device_count);
    for (idx, sess) in sessions.iter().enumerate() {
        let http_c = http.clone();
        let url = format!("{base_url}/api/v2/sessions/{}/ai/action", sess.session_id);
        let lease_id = extract_lease_id(sess);
        let fence = sess.fence_epoch;
        let (x, y) = cells[idx];
        init_tap_tasks.push(tokio::spawn(async move {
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
                .expect("initial tap");
            assert_eq!(resp.status(), StatusCode::OK);
            let body: AiActionResponse = resp.json().await.expect("decode AiActionResponse");
            assert!(
                matches!(
                    body.outcome,
                    ActionOutcome::Sent {
                        verified_effect: EffectVerdict::Confirmed,
                        ..
                    }
                ),
                "initial positioning tap must confirm effect on device idx={idx}: {:?}",
                body.outcome
            );
        }));
    }
    for task in init_tap_tasks {
        task.await.expect("init tap join");
    }

    // 4. Open N concurrent WebSocket mirror streams simultaneously and keep all N alive
    //    until every stream has delivered bounded frames + passed leakage checks.
    let all_connected = Arc::new(tokio::sync::Barrier::new(device_count + 1));
    let all_done_reading = Arc::new(tokio::sync::Barrier::new(device_count + 1));
    let cells_shared = Arc::new(cells.clone());
    let mut ws_tasks = Vec::with_capacity(device_count);

    for (idx, sess) in sessions.iter().enumerate() {
        let ws_url = format!("{ws_base_url}/ws/v2/sessions/{}/mirror", sess.session_id);
        let expected_sid = sess.session_id.to_string();
        let expected_dev = sess.device_id.clone();
        let bar_conn = Arc::clone(&all_connected);
        let bar_done = Arc::clone(&all_done_reading);
        let all_cells = Arc::clone(&cells_shared);

        ws_tasks.push(tokio::spawn(async move {
            let (mut ws, _) = timeout(Duration::from_secs(10), connect_async(&ws_url))
                .await
                .expect("ws connect timeout")
                .expect("ws connect ok");

            // First message must be JSON init matching exact session_id and device_id
            let init_msg = timeout(Duration::from_secs(5), ws.next())
                .await
                .expect("ws init timeout")
                .expect("ws init some")
                .expect("ws init ok");
            let WsMessage::Text(init_txt) = init_msg else {
                panic!("expected JSON text init frame on {expected_dev}, got {init_msg:?}");
            };
            let init_json: Value = serde_json::from_str(&init_txt).expect("parse init json");
            assert_eq!(init_json["type"], "init");
            assert_eq!(init_json["session_id"], expected_sid);
            assert_eq!(init_json["device_id"], expected_dev);
            assert_eq!(init_json["is_mock"], true);
            assert_eq!(init_json["codec"], "png");

            // Synchronize so all N WebSocket streams are active concurrently
            bar_conn.wait().await;

            let mut frames_received = 0usize;
            let mut last_seq: Option<u32> = None;
            let mut latencies_ms = Vec::with_capacity(FRAMES_PER_STREAM);
            let mut last_png_bytes = Vec::new();

            while frames_received < FRAMES_PER_STREAM {
                let msg = timeout(Duration::from_secs(8), ws.next())
                    .await
                    .expect("ws binary frame timeout")
                    .expect("ws stream open")
                    .expect("ws frame ok");
                if let WsMessage::Binary(bin) = msg {
                    let recv_ms = now_ms();
                    let (kind, seq, ts_ms, payload) =
                        FramePacket::parse_ws_binary(&bin).expect("parse ws binary header");
                    assert_eq!(kind, 4, "mock stream emits PNG kind=4");
                    assert!(
                        payload.starts_with(b"\x89PNG\r\n\x1a\n"),
                        "payload must be valid PNG"
                    );
                    if let Some(prev) = last_seq {
                        assert!(
                            seq > prev,
                            "seq must be strictly monotonic on {expected_dev}: prev={prev}, seq={seq}"
                        );
                    }
                    last_seq = Some(seq);
                    latencies_ms.push(recv_ms.saturating_sub(ts_ms));
                    last_png_bytes = payload.to_vec();
                    frames_received += 1;
                }
            }

            // Pixel-level zero cross-device frame leakage verification:
            // This device's own unique cell must contain its rendered target block,
            // while every other device's unique cell must remain calm dark canvas RGB.
            let decoded = decode_png_to_rgba(&last_png_bytes, 0).expect("decode WS PNG frame");
            let w = decoded.width as usize;
            let pixel_rgb = |x: i32, y: i32| -> [u8; 3] {
                let offset = ((y as usize) * w + (x as usize)) * 4;
                [
                    decoded.rgba[offset],
                    decoded.rgba[offset + 1],
                    decoded.rgba[offset + 2],
                ]
            };

            let (own_x, own_y) = all_cells[idx];
            let own_rgb = pixel_rgb(own_x, own_y);
            assert_ne!(
                own_rgb, CANVAS_DARK_RGB,
                "device {expected_dev} missing its own visual block at ({own_x},{own_y})"
            );
            for (other_idx, &(ox, oy)) in all_cells.iter().enumerate() {
                if other_idx == idx {
                    continue;
                }
                let other_rgb = pixel_rgb(ox, oy);
                assert_eq!(
                    other_rgb, CANVAS_DARK_RGB,
                    "cross-device frame leakage detected on {expected_dev}: cell of idx={other_idx} at ({ox},{oy}) had {other_rgb:?}"
                );
            }

            // Hold connection open until coordinator inspects active stream counts
            bar_done.wait().await;
            let _ = ws.close(None).await;
            (frames_received, latencies_ms)
        }));
    }

    // All N WebSocket streams are now connected simultaneously
    all_connected.wait().await;
    assert_eq!(
        daemon.state.active_mirror_streams(),
        device_count,
        "all {device_count} WS mirror streams must be simultaneously active"
    );
    assert_eq!(
        mock_backend.active_stream_tasks(),
        device_count,
        "all {device_count} MockBackend stream emitter tasks must be active"
    );
    let rss_peak_kib = current_rss_kib();

    // Release all N WS tasks to close cleanly once every stream completed its frame verification
    all_done_reading.wait().await;

    let mut total_frames = 0usize;
    let mut tracker = LatencyTracker::new(device_count * FRAMES_PER_STREAM + 16);
    for task in ws_tasks {
        let (cnt, lats) = task.await.expect("ws reader task join");
        total_frames += cnt;
        for ms in lats {
            tracker.record(ms);
        }
    }
    let lat_stats = tracker.stats();
    assert_eq!(total_frames, device_count * FRAMES_PER_STREAM);
    assert!(
        lat_stats.p95_ms < 2_000,
        "WS delivery p95 latency exceeded 2000ms bound: {:?}",
        lat_stats
    );

    // 5. Strict per-device 0ms human preemption isolation:
    //    Trigger human/takeover on device #3 (idx=2 for N>=3, idx=0 for N=1) and
    //    fire concurrent AI actions across ALL N devices simultaneously.
    let target_idx = if device_count >= 3 { 2 } else { 0 };
    let target_sess = &sessions[target_idx];
    let takeover_resp = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/human/takeover",
            target_sess.session_id
        ))
        .json(&json!({ "reason": "stress_device3_preemption_test" }))
        .send()
        .await
        .expect("POST human/takeover");
    assert_eq!(takeover_resp.status(), StatusCode::OK);
    let taken_view: SessionView = takeover_resp.json().await.expect("decode takeover view");
    assert!(matches!(taken_view.owner, ControlOwner::Human { .. }));
    assert!(taken_view.fence_epoch > target_sess.fence_epoch);

    let mut preemption_tasks = Vec::with_capacity(device_count);
    for (idx, sess) in sessions.iter().enumerate() {
        let http_c = http.clone();
        let url = format!("{base_url}/api/v2/sessions/{}/ai/action", sess.session_id);
        let lease_id = extract_lease_id(sess);
        let fence = sess.fence_epoch;
        let is_target = idx == target_idx;
        let (x, y) = cells[idx];
        preemption_tasks.push(tokio::spawn(async move {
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
                .expect("concurrent preemption action");
            let status = resp.status();
            let body: Value = resp.json().await.expect("parse preemption response");
            (idx, is_target, status, body)
        }));
    }

    let mut target_blocked_409 = false;
    let mut other_devices_succeeded = 0usize;
    for task in preemption_tasks {
        let (idx, is_target, status, body) = task.await.expect("preemption task join");
        if is_target {
            assert_eq!(
                status,
                StatusCode::CONFLICT,
                "preempted device idx={idx} must return HTTP 409 Conflict, got {status}: {body}"
            );
            assert_eq!(
                body["code"], "HUMAN_CONTROL_ACTIVE",
                "preempted device idx={idx} must return HUMAN_CONTROL_ACTIVE, got {body}"
            );
            target_blocked_409 = true;
        } else {
            assert_eq!(
                status,
                StatusCode::OK,
                "non-preempted device idx={idx} must succeed uninterrupted, got {status}: {body}"
            );
            let parsed: AiActionResponse =
                serde_json::from_value(body).expect("decode non-preempted AiActionResponse");
            assert!(
                matches!(
                    parsed.outcome,
                    ActionOutcome::Sent {
                        verified_effect: EffectVerdict::Confirmed,
                        ..
                    }
                ),
                "non-preempted device idx={idx} must confirm effect: {:?}",
                parsed.outcome
            );
            other_devices_succeeded += 1;
        }
    }
    assert!(target_blocked_409);
    assert_eq!(other_devices_succeeded, device_count - 1);

    // Release device #3 and confirm AI control restores cleanly with fresh lease & fence
    let release_resp = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/human/release",
            target_sess.session_id
        ))
        .send()
        .await
        .expect("POST human/release");
    assert_eq!(release_resp.status(), StatusCode::OK);
    let released: SessionView = release_resp.json().await.expect("decode released view");
    assert_eq!(released.owner, ControlOwner::Idle);

    let reacquire_resp = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/ai/acquire",
            target_sess.session_id
        ))
        .json(&json!({ "actor": "stress-ai-restored" }))
        .send()
        .await
        .expect("POST ai/acquire after release");
    assert_eq!(reacquire_resp.status(), StatusCode::OK);
    let restored: SessionView = reacquire_resp.json().await.expect("decode restored view");
    let restored_lease_id = extract_lease_id(&restored);

    let (tx, ty) = cells[target_idx];
    let restored_action = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/ai/action",
            restored.session_id
        ))
        .json(&json!({
            "lease_id": restored_lease_id,
            "expected_fence_epoch": restored.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: tx, y: ty },
        }))
        .send()
        .await
        .expect("restored AI action");
    assert_eq!(restored_action.status(), StatusCode::OK);
    let restored_body: AiActionResponse = restored_action.json().await.expect("decode restored");
    assert!(matches!(
        restored_body.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    ));

    // 6. Clean session DELETE + zero leaked background tasks/streams on teardown
    for sess in &sessions {
        let del = http
            .delete(format!("{base_url}/api/v2/sessions/{}", sess.session_id))
            .send()
            .await
            .expect("DELETE session");
        assert_eq!(del.status(), StatusCode::OK);
    }

    let remaining_sessions: Vec<SessionView> = http
        .get(format!("{base_url}/api/v2/sessions"))
        .send()
        .await
        .expect("GET sessions after delete")
        .error_for_status()
        .expect("sessions 200")
        .json()
        .await
        .expect("decode empty sessions");
    assert!(
        remaining_sessions.is_empty(),
        "expected zero remaining sessions after DELETE"
    );

    let teardown_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while daemon.state.active_mirror_streams() > 0 || mock_backend.active_stream_tasks() > 0 {
        assert!(
            tokio::time::Instant::now() < teardown_deadline,
            "leaked streams/tasks after teardown: active_mirror_streams={}, active_stream_tasks={}",
            daemon.state.active_mirror_streams(),
            mock_backend.active_stream_tasks()
        );
        sleep(Duration::from_millis(20)).await;
    }

    let health: Value = http
        .get(format!("{base_url}/api/v2/health"))
        .send()
        .await
        .expect("GET health after teardown")
        .error_for_status()
        .expect("health 200")
        .json()
        .await
        .expect("decode health");
    assert_eq!(health["active_sessions"], 0);
    assert_eq!(health["active_mirror_streams"], 0);

    let leaked_mirror_streams = daemon.state.active_mirror_streams();
    let leaked_backend_tasks = mock_backend.active_stream_tasks();
    assert_eq!(leaked_mirror_streams, 0);
    assert_eq!(leaked_backend_tasks, 0);

    let preempted_device_id = target_sess.device_id.clone();
    daemon.shutdown().await;

    let rss_after_kib = current_rss_kib();
    let rss_delta_kib = match (rss_before_kib, rss_after_kib) {
        (Some(before), Some(after)) => Some(after as i64 - before as i64),
        _ => None,
    };

    StressMetrics {
        device_count,
        android_count,
        ios_count,
        wall_clock_ms: wall_start.elapsed().as_millis(),
        frames_delivered: total_frames,
        ws_p50_ms: lat_stats.p50_ms,
        ws_p95_ms: lat_stats.p95_ms,
        ws_max_ms: lat_stats.max_ms,
        preempted_device_id,
        preemption_isolated: target_blocked_409 && other_devices_succeeded == device_count - 1,
        other_devices_succeeded,
        rss_before_kib,
        rss_peak_kib,
        rss_after_kib,
        rss_delta_kib,
        leaked_mirror_streams,
        leaked_backend_tasks,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stress_1_5_and_15_mock_devices_concurrency_preemption_and_teardown() {
    for scale in [1usize, 5, 15] {
        let m = run_scale_benchmark(scale).await;
        assert!(m.preemption_isolated);
        assert_eq!(m.leaked_mirror_streams, 0);
        assert_eq!(m.leaked_backend_tasks, 0);
        println!(
            "STRESS_RESULT {}",
            json!({
                "is_mock": true,
                "devices": m.device_count,
                "android_devices": m.android_count,
                "ios_devices": m.ios_count,
                "wall_clock_ms": m.wall_clock_ms,
                "frames_delivered": m.frames_delivered,
                "ws_p50_ms": m.ws_p50_ms,
                "ws_p95_ms": m.ws_p95_ms,
                "ws_max_ms": m.ws_max_ms,
                "preempted_device_id": m.preempted_device_id,
                "preemption_isolated": m.preemption_isolated,
                "other_devices_succeeded": m.other_devices_succeeded,
                "rss_before_kib": m.rss_before_kib,
                "rss_peak_kib": m.rss_peak_kib,
                "rss_after_kib": m.rss_after_kib,
                "rss_delta_kib": m.rss_delta_kib,
                "leaked_mirror_streams": m.leaked_mirror_streams,
                "leaked_backend_tasks": m.leaked_backend_tasks,
            })
        );
    }
}
