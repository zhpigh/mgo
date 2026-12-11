//! Headless end-to-end smoke verification (`--smoke-mock` / `--headless-smoke`).
//!
//! Exercises the real `mgo-desktop` multi-device discovery, concurrent WS mirror streaming,
//! frame decoding, HiDPI hit-testing, 0ms human preemption (`HUMAN_CONTROL_ACTIVE`),
//! cross-device isolation, and clean session teardown — requiring zero GUI display server.

use crate::client::DaemonClientHandle;
use crate::layout::{
    Rect, TileSpec, WindowPlacementPlanner, compute_ideal_window_size, compute_window_layout,
    hit_test_physical,
};
use crate::telemetry::DeviceDecodeTelemetry;
use mgo_core::{
    Action, ActionOutcome, ControlOwner, ErrorCode, HumanInputEvent, LatencyStats, SessionView,
    now_ms,
};
use mgo_daemon::{AiActionResponse, DaemonConfig, start_daemon};
use serde::Serialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::time::{Duration, Instant, sleep};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct SmokeMetrics {
    pub passed: bool,
    pub is_mock: bool,
    pub devices_rendered: usize,
    pub frames_decoded: u64,
    pub frames_dropped: u64,
    pub decode_latency_p50_ms: u64,
    pub decode_latency_p95_ms: u64,
    pub decode_latency_max_ms: u64,
    pub decode_p50_us: u64,
    pub decode_p95_us: u64,
    pub decode_max_us: u64,
    pub preemption_verified: bool,
    pub isolation_verified: bool,
    pub sessions_cleaned_up: usize,
    pub duration_ms: u64,
    pub device_telemetry: Vec<DeviceDecodeTelemetry>,
}

pub async fn run_smoke_mock(mock_devices: usize) -> Result<SmokeMetrics, String> {
    let started = now_ms();
    let device_count = mock_devices.max(2);

    let daemon = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: device_count,
        node_id: Some("node-desktop-smoke".to_string()),
        node_name: "desktop-smoke".to_string(),
        audit_path: None,
        ..Default::default()
    })
    .await?;
    let base = daemon.base_url();

    let rt = tokio::runtime::Handle::current();
    let wake = Arc::new(|| {});
    // Synthetic `--mock` with `mock_devices == 2` creates `mock-android-01` + `mock-desktop-01`.
    // Opt into `include_local_desktop` here when `device_count <= 2` so multi-tile smoke tests
    // exercise both mock tiles; real `mgo-desktop` excludes `LocalDesktop` by default.
    let include_local_desktop = device_count <= 2;
    let client = DaemonClientHandle::spawn_with_options(
        &rt,
        base.clone(),
        Duration::from_millis(120),
        include_local_desktop,
        wake,
    );

    // 1. Wait for all mock devices to open sessions and decode >= 2 real WS frames each.
    let wait_secs = if device_count > 5 { 15 } else { 8 };
    let deadline = Instant::now() + Duration::from_secs(wait_secs);
    let ready_snaps = loop {
        let snaps = client.snapshots();
        let all_ready = snaps.len() == device_count
            && snaps.iter().all(|s| {
                s.session_id.is_some() && s.frames_decoded >= 2 && s.latest_frame.is_some()
            });
        if all_ready {
            break snaps;
        }
        if Instant::now() >= deadline {
            let _ = client.shutdown_async().await;
            daemon.shutdown().await;
            return Err(format!(
                "timed out waiting for {device_count} devices to decode >=2 frames (got {})",
                snaps.len()
            ));
        }
        sleep(Duration::from_millis(30)).await;
    };

    // 2. Plan independent floating windows for each connected device and verify HiDPI 2x Retina
    //    hit-test on device 0's own independent window layout.
    let planner = WindowPlacementPlanner::for_monitor(0.0, 0.0, 1440.0, 900.0);
    let mut placed_rects: Vec<Rect> = Vec::with_capacity(ready_snaps.len());
    let mut dev0_tile = None;
    for (idx, snap) in ready_snaps.iter().enumerate() {
        let spec = TileSpec {
            device_id: snap.descriptor.id.clone(),
            device_width: snap.descriptor.width,
            device_height: snap.descriptor.height,
            platform: Some(snap.descriptor.platform),
            is_desktop: snap.is_desktop(),
            display_corner_radii_px: snap.descriptor.display_corner_radii_px,
        };
        let (win_w, win_h) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let pos = planner.plan_next(win_w, win_h, &placed_rects);
        placed_rects.push(pos.rect(win_w, win_h));
        if idx == 0 {
            let wl = compute_window_layout(win_w, win_h, Some(&spec));
            dev0_tile = wl.tile;
        }
    }
    let tile0 = dev0_tile
        .as_ref()
        .ok_or_else(|| "expected laid-out single-phone window for device 0".to_string())?;
    let dev0 = ready_snaps[0].descriptor.id.clone();
    let dev1 = ready_snaps[1].descriptor.id.clone();

    let hit0 = hit_test_physical(
        Some(tile0),
        (tile0.screen_rect.x + tile0.screen_rect.w * 0.5) as f64 * 2.0,
        (tile0.screen_rect.y + tile0.screen_rect.h * 0.5) as f64 * 2.0,
        2.0,
    )
    .ok_or_else(|| "HiDPI hit-test missed device 0 independent window".to_string())?;
    if hit0.device_id != dev0 || !hit0.in_screen {
        return Err(format!("unexpected hit-test result: {hit0:?}"));
    }

    // 3. Acquire independent AI control sessions on BOTH device 0 and device 1.
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let (ai_s0, lease0, epoch0) = open_and_acquire_ai(&http, &base, &dev0, "ai-dev0").await?;
    let (ai_s1, lease1, epoch1) = open_and_acquire_ai(&http, &base, &dev1, "ai-dev1").await?;

    // 4. Inject human click directly via mgo-desktop's live WS on device 0 (0ms preemption!).
    if !client.send_input(
        &dev0,
        HumanInputEvent::PointerDown {
            x: hit0.device_x,
            y: hit0.device_y,
        },
    ) {
        return Err(format!("failed to send WS pointer_down to {dev0}"));
    }
    let _ = client.send_input(
        &dev0,
        HumanInputEvent::PointerUp {
            x: hit0.device_x,
            y: hit0.device_y,
        },
    );

    // Wait briefly for daemon WS loop to reflect Human ownership back on device 0.
    let preempt_deadline = Instant::now() + Duration::from_secs(3);
    let mut preemption_verified = false;
    while Instant::now() < preempt_deadline {
        if client
            .snapshots()
            .iter()
            .any(|s| s.descriptor.id == dev0 && matches!(s.owner, ControlOwner::Human { .. }))
        {
            preemption_verified = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }

    // 5. Verify AI action on device 0 is rejected with HUMAN_CONTROL_ACTIVE.
    let ai0_resp = http
        .post(format!("{base}/api/v2/sessions/{ai_s0}/ai/action"))
        .json(&json!({
            "lease_id": lease0,
            "expected_fence_epoch": epoch0,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 80, y: 120 },
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let ai0_status = ai0_resp.status();
    let ai0_body: Value = ai0_resp.json().await.map_err(|e| e.to_string())?;
    let dev0_blocked = ai0_status == reqwest::StatusCode::CONFLICT
        && ai0_body.get("code").and_then(Value::as_str) == Some("HUMAN_CONTROL_ACTIVE");
    preemption_verified = preemption_verified && dev0_blocked;

    // 6. Verify device 1 remains COMPLETELY untouched and AI-operable!
    let ai1_resp = http
        .post(format!("{base}/api/v2/sessions/{ai_s1}/ai/action"))
        .json(&json!({
            "lease_id": lease1,
            "expected_fence_epoch": epoch1,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 90, y: 120 },
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let ai1_ok = ai1_resp.status().is_success();
    let ai1_parsed: AiActionResponse = ai1_resp.json().await.map_err(|e| e.to_string())?;
    let isolation_verified = ai1_ok && matches!(ai1_parsed.outcome, ActionOutcome::Sent { .. });

    // Collect aggregate and per-device decode telemetry before clean teardown.
    let final_snaps = client.snapshots();
    let devices_rendered = final_snaps
        .iter()
        .filter(|s| s.latest_frame.is_some())
        .count();
    let frames_decoded: u64 = final_snaps.iter().map(|s| s.frames_decoded).sum();
    let frames_dropped: u64 = final_snaps.iter().map(|s| s.telemetry.frames_dropped).sum();
    let agg_latency = merge_latency_stats(&final_snaps);
    let device_telemetry: Vec<DeviceDecodeTelemetry> = final_snaps
        .iter()
        .map(|s| DeviceDecodeTelemetry::from_snapshot(s.descriptor.id.clone(), s.telemetry))
        .collect();
    let decode_p50_us = device_telemetry
        .iter()
        .map(|d| d.decode_p50_us)
        .max()
        .unwrap_or(0);
    let decode_p95_us = device_telemetry
        .iter()
        .map(|d| d.decode_p95_us)
        .max()
        .unwrap_or(0);
    let decode_max_us = device_telemetry
        .iter()
        .map(|d| d.decode_max_us)
        .max()
        .unwrap_or(0);

    // 7. Cleanly close desktop client sessions and auxiliary AI test sessions.
    let sessions_cleaned_up = client.shutdown_async().await;
    let _ = http
        .delete(format!("{base}/api/v2/sessions/{ai_s0}"))
        .send()
        .await;
    let _ = http
        .delete(format!("{base}/api/v2/sessions/{ai_s1}"))
        .send()
        .await;

    let remaining: Vec<SessionView> = http
        .get(format!("{base}/api/v2/sessions"))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;

    daemon.shutdown().await;

    let passed = devices_rendered == device_count
        && frames_decoded >= (device_count as u64) * 2
        && preemption_verified
        && isolation_verified
        && sessions_cleaned_up == device_count
        && remaining.is_empty();

    Ok(SmokeMetrics {
        passed,
        is_mock: true,
        devices_rendered,
        frames_decoded,
        frames_dropped,
        decode_latency_p50_ms: agg_latency.p50_ms,
        decode_latency_p95_ms: agg_latency.p95_ms,
        decode_latency_max_ms: agg_latency.max_ms,
        decode_p50_us,
        decode_p95_us,
        decode_max_us,
        preemption_verified,
        isolation_verified,
        sessions_cleaned_up,
        duration_ms: now_ms().saturating_sub(started),
        device_telemetry,
    })
}

async fn open_and_acquire_ai(
    http: &reqwest::Client,
    base: &str,
    device_id: &str,
    actor: &str,
) -> Result<(Uuid, Uuid, u64), String> {
    let opened: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": device_id }))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let acq: SessionView = http
        .post(format!(
            "{base}/api/v2/sessions/{}/ai/acquire",
            opened.session_id
        ))
        .json(&json!({ "actor": actor }))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    match acq.owner {
        ControlOwner::Ai { lease_id, .. } => Ok((acq.session_id, lease_id, acq.fence_epoch)),
        _ => Err(format!(
            "failed to acquire AI lease on {device_id} (expected {:?})",
            ErrorCode::HumanControlActive
        )),
    }
}

fn merge_latency_stats(snaps: &[crate::client::TileSnapshot]) -> LatencyStats {
    if snaps.is_empty() {
        return LatencyStats::default();
    }
    LatencyStats {
        sample_count: snaps.iter().map(|s| s.latency.sample_count).sum(),
        p50_ms: snaps.iter().map(|s| s.latency.p50_ms).max().unwrap_or(0),
        p95_ms: snaps.iter().map(|s| s.latency.p95_ms).max().unwrap_or(0),
        max_ms: snaps.iter().map(|s| s.latency.max_ms).max().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn headless_smoke_multi_device_decode_and_zero_ms_preemption() {
        let metrics = run_smoke_mock(2).await.expect("smoke mock 2 devices");
        assert!(metrics.passed, "smoke metrics failed: {metrics:?}");
        assert_eq!(metrics.devices_rendered, 2);
        assert!(metrics.frames_decoded >= 4);
        assert!(metrics.preemption_verified);
        assert!(metrics.isolation_verified);
        assert_eq!(metrics.sessions_cleaned_up, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn default_client_excludes_local_desktop_end_to_end() {
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-local-filter-test".to_string()),
            node_name: "filter-test".to_string(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let rt = tokio::runtime::Handle::current();
        let client =
            DaemonClientHandle::spawn(&rt, base, Duration::from_millis(80), Arc::new(|| {}));

        let deadline = Instant::now() + Duration::from_secs(4);
        let snaps = loop {
            let s = client.snapshots();
            if s.iter().any(|t| t.frames_decoded >= 1) {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for mock phone"
            );
            sleep(Duration::from_millis(25)).await;
        };

        assert_eq!(snaps.len(), 1, "expected only AttachedPhone, got {snaps:?}");
        assert_eq!(snaps[0].descriptor.id, "mock-android-01");
        assert!(!snaps[0].is_desktop());

        let _ = client.shutdown_async().await;
        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn headless_smoke_five_concurrent_devices_without_drops() {
        let metrics = run_smoke_mock(5).await.expect("smoke mock 5 devices");
        assert!(metrics.passed, "smoke metrics failed: {metrics:?}");
        assert_eq!(metrics.devices_rendered, 5);
        assert!(metrics.frames_decoded >= 10);
        assert_eq!(metrics.frames_dropped, 0);
        assert_eq!(metrics.device_telemetry.len(), 5);
        assert!(metrics.preemption_verified);
        assert!(metrics.isolation_verified);
        assert_eq!(metrics.sessions_cleaned_up, 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn headless_smoke_fifteen_devices_emits_per_device_decode_telemetry() {
        use crate::decoder::DecoderBackendKind;

        let metrics = run_smoke_mock(15).await.expect("smoke mock 15 devices");
        assert!(metrics.passed, "smoke metrics failed: {metrics:?}");
        assert_eq!(metrics.devices_rendered, 15);
        assert!(metrics.frames_decoded >= 30);
        assert_eq!(metrics.frames_dropped, 0);
        assert_eq!(metrics.sessions_cleaned_up, 15);
        assert_eq!(
            metrics.device_telemetry.len(),
            15,
            "expected per-device decode telemetry for all 15 devices"
        );

        let mut seen_ids = std::collections::HashSet::new();
        for dev in &metrics.device_telemetry {
            assert!(
                seen_ids.insert(dev.device_id.clone()),
                "duplicate device_id in telemetry: {}",
                dev.device_id
            );
            assert!(
                dev.frames_decoded >= 2,
                "device {} expected >=2 decoded frames, got {}",
                dev.device_id,
                dev.frames_decoded
            );
            assert_eq!(dev.frames_dropped, 0);
            assert_eq!(dev.decoder_backend, Some(DecoderBackendKind::Png));
            assert!(dev.decode_p50_us <= dev.decode_p95_us);
            assert!(dev.decode_p95_us <= dev.decode_max_us);
            assert!(dev.avg_fps.is_finite() && dev.avg_fps >= 0.0);
        }

        let json_out = serde_json::to_value(&metrics).expect("serialize SmokeMetrics");
        let telemetry_arr = json_out
            .get("device_telemetry")
            .and_then(Value::as_array)
            .expect("device_telemetry JSON array");
        assert_eq!(telemetry_arr.len(), 15);
        assert_eq!(
            telemetry_arr[0]
                .get("decoder_backend")
                .and_then(Value::as_str),
            Some("png")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ws_text_preempts_only_focused_device_redacts_audit_and_dismiss_isolates_tile() {
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 3,
            node_id: Some("node-text-isolation".to_string()),
            node_name: "text-isolation".to_string(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let rt = tokio::runtime::Handle::current();
        let client = DaemonClientHandle::spawn(
            &rt,
            base.clone(),
            Duration::from_millis(80),
            Arc::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(6);
        let snaps = loop {
            let s = client.snapshots();
            if s.len() == 3
                && s.iter()
                    .all(|t| t.session_id.is_some() && t.frames_decoded >= 1)
            {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for 3 mock phones"
            );
            sleep(Duration::from_millis(25)).await;
        };

        let dev0 = snaps[0].descriptor.id.clone();
        let dev1 = snaps[1].descriptor.id.clone();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();

        let (ai_s0, lease0, epoch0) = open_and_acquire_ai(&http, &base, &dev0, "ai-0")
            .await
            .unwrap();
        let (ai_s1, lease1, epoch1) = open_and_acquire_ai(&http, &base, &dev1, "ai-1")
            .await
            .unwrap();

        // Forward UTF-8 keyboard/clipboard text over WS to dev0 -> must trigger 0ms human preemption!
        let secret_text = "secret-paste-你好-🚀";
        assert!(client.send_text(&dev0, secret_text));

        let preempt_deadline = Instant::now() + Duration::from_secs(3);
        let mut preempted = false;
        while Instant::now() < preempt_deadline {
            if client
                .snapshots()
                .iter()
                .any(|s| s.descriptor.id == dev0 && matches!(s.owner, ControlOwner::Human { .. }))
            {
                preempted = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(
            preempted,
            "WS text must trigger 0ms human preemption on focused device"
        );

        // AI on dev0 is blocked with HUMAN_CONTROL_ACTIVE; AI on dev1 remains untouched!
        let ai0 = http
            .post(format!("{base}/api/v2/sessions/{ai_s0}/ai/action"))
            .json(&json!({
                "lease_id": lease0,
                "expected_fence_epoch": epoch0,
                "operation_id": Uuid::new_v4(),
                "action": Action::Tap { x: 80, y: 120 },
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ai0.status(), reqwest::StatusCode::CONFLICT);
        let ai0_body: Value = ai0.json().await.unwrap();
        assert_eq!(
            ai0_body.get("code").and_then(Value::as_str),
            Some("HUMAN_CONTROL_ACTIVE")
        );

        let ai1 = http
            .post(format!("{base}/api/v2/sessions/{ai_s1}/ai/action"))
            .json(&json!({
                "lease_id": lease1,
                "expected_fence_epoch": epoch1,
                "operation_id": Uuid::new_v4(),
                "action": Action::Tap { x: 80, y: 120 },
            }))
            .send()
            .await
            .unwrap();
        assert!(ai1.status().is_success());

        // Audit log must NEVER persist raw pasted text.
        let audit_raw = http
            .get(format!("{base}/api/v2/audit"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(
            !audit_raw.contains("secret-paste"),
            "audit log leaked raw human text!"
        );

        // Dismissing ONLY dev1 closes its tile/session while keeping dev0 & dev2 mirrored.
        client.dismiss_device(&dev1);
        let dismiss_deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let s = client.snapshots();
            if s.len() == 2 && s.iter().all(|t| t.descriptor.id != dev1) {
                break;
            }
            assert!(
                Instant::now() < dismiss_deadline,
                "dismiss_device did not remove only {dev1}"
            );
            sleep(Duration::from_millis(25)).await;
        }
        assert!(client.snapshots().iter().any(|t| t.descriptor.id == dev0));

        let cleaned = client.shutdown_async().await;
        assert_eq!(cleaned, 2);
        let _ = http
            .delete(format!("{base}/api/v2/sessions/{ai_s0}"))
            .send()
            .await;
        let _ = http
            .delete(format!("{base}/api/v2/sessions/{ai_s1}"))
            .send()
            .await;
        daemon.shutdown().await;
    }
}
