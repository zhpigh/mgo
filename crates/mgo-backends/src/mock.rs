use async_trait::async_trait;
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker, Platform,
    RgbaFrame, StreamHandle, TargetKind, UiNode, VideoCodecKind, encode_rgba_to_png, now_ms,
    validate_app_id,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Mutex, Notify, RwLock, broadcast};
use tokio::time::{Duration, interval};

struct StreamTaskGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for StreamTaskGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

struct MockDeviceState {
    descriptor: DeviceDescriptor,
    frame: RgbaFrame,
    action_counter: u32,
    active_app: String,
    last_point: (i32, i32),
    tx: broadcast::Sender<FramePacket>,
    seq: u32,
    latency: LatencyTracker,
    stream_running: bool,
    stop_notify: Arc<Notify>,
}

impl MockDeviceState {
    fn new(descriptor: DeviceDescriptor) -> Self {
        let w = descriptor.width;
        let h = descriptor.height;
        let (tx, _) = broadcast::channel(64);
        let mut s = Self {
            descriptor,
            frame: RgbaFrame {
                width: w,
                height: h,
                captured_at_ms: now_ms(),
                rgba: vec![0; (w * h * 4) as usize],
            },
            action_counter: 0,
            active_app: "com.mgo.launcher".to_string(),
            last_point: (w as i32 / 2, h as i32 / 2),
            tx,
            seq: 0,
            latency: LatencyTracker::new(256),
            stream_running: false,
            stop_notify: Arc::new(Notify::new()),
        };
        s.render_frame();
        s
    }

    /// Renders a clean deterministic RGBA frame with:
    /// - Top status bar (`y < 24`) and bottom nav bar (`y >= h - 20`)
    /// - Body region (`24..h-20`) with a deterministic mutated visual block for each action,
    ///   so `EffectVerifier` genuinely proves pixel-cluster change outside status bars!
    fn render_frame(&mut self) {
        let w = self.frame.width as usize;
        let h = self.frame.height as usize;
        let buf = &mut self.frame.rgba;
        let tick = (now_ms() / 500) as u8;

        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                if y < 24 {
                    // Status bar with ticking clock pixels (must be ignored by verifier)
                    buf[idx] = 24;
                    buf[idx + 1] = 30;
                    buf[idx + 2] = 42u8.wrapping_add(if x < 64 { tick } else { 0 });
                    buf[idx + 3] = 255;
                } else if y >= h.saturating_sub(20) {
                    // Bottom navigation bar
                    buf[idx] = 18;
                    buf[idx + 1] = 22;
                    buf[idx + 2] = 30;
                    buf[idx + 3] = 255;
                } else {
                    // Calm dark UI canvas
                    buf[idx] = 15;
                    buf[idx + 1] = 23;
                    buf[idx + 2] = 42;
                    buf[idx + 3] = 255;
                }
            }
        }

        // Draw deterministic interactive target block shifted by `action_counter` & `last_point`
        // strictly inside safe non-status-bar body rows (`y in 32..h-32`).
        let cx = (self.last_point.0.clamp(24, (w as i32) - 25)) as usize;
        let cy = (self.last_point.1.clamp(48, (h as i32) - 48)) as usize;
        let color_r = ((self.action_counter.wrapping_mul(67) + 90) % 255) as u8;
        let color_g = ((self.action_counter.wrapping_mul(113) + 140) % 255) as u8;
        let color_b = ((self.action_counter.wrapping_mul(43) + 200) % 255) as u8;

        for dy in 0..24 {
            for dx in 0..32 {
                let px = (cx.saturating_sub(16) + dx).min(w - 1);
                let py = (cy.saturating_sub(12) + dy).clamp(28, h.saturating_sub(25));
                let idx = (py * w + px) * 4;
                buf[idx] = color_r;
                buf[idx + 1] = color_g;
                buf[idx + 2] = color_b;
                buf[idx + 3] = 255;
            }
        }

        self.frame.captured_at_ms = now_ms();
    }

    fn emit_png_packet(&mut self) -> Result<FramePacket, BackendError> {
        let t0 = now_ms();
        let png = encode_rgba_to_png(&self.frame).map_err(BackendError::Internal)?;
        self.seq = self.seq.wrapping_add(1);
        let pkt = FramePacket {
            seq: self.seq,
            timestamp_ms: now_ms(),
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: self.frame.width,
            height: self.frame.height,
            payload: Bytes::from(png),
        };
        let elapsed = now_ms().saturating_sub(t0);
        self.latency.record(elapsed);
        let _ = self.tx.send(pkt.clone());
        Ok(pkt)
    }
}

/// Explicit `--mock` ONLY backend supporting synthetic Attached Phone (Direction B)
/// and Local Desktop (Direction A) devices with deterministic visual state mutation.
/// ALWAYS reports `is_mock: true`.
pub struct MockBackend {
    devices: Arc<RwLock<HashMap<String, Arc<Mutex<MockDeviceState>>>>>,
    active_stream_tasks: Arc<AtomicUsize>,
}

impl MockBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self::with_device_count(node_id, 2)
    }

    /// Creates an explicit `--mock` backend with `count` synthetic devices:
    /// - `count <= 2` (default 2): `mock-android-01` + `mock-desktop-01`
    /// - `count >= 3` (e.g. 15): ~2/3 Android phones (`mock-android-01..N`) + remaining iOS phones (`mock-ios-01..M`)
    ///   (for `count == 15`: 10 mock Android + 5 mock iPhone).
    pub fn with_device_count(node_id: impl Into<String>, count: usize) -> Self {
        let node_id = node_id.into();
        let count = count.max(1);
        let mut map = HashMap::new();

        let caps = DeviceCapabilities {
            video_stream: true,
            screenshot_rgba: true,
            ui_tree: true,
            touch: true,
            pointer: true,
            keyboard: true,
            text_input: true,
            launch_app: true,
            clipboard_readback: true,
            human_preemption: true,
        };

        if count <= 2 {
            let phone = DeviceDescriptor {
                id: "mock-android-01".to_string(),
                name: "Mock Android Phone (Synthetic)".to_string(),
                platform: Platform::Android,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: true,
                width: 360,
                height: 640,
                node_id: node_id.clone(),
                remote_peer_id: None,
                capabilities: caps.clone(),
                detail: Some("explicit --mock device; NOT real hardware evidence".to_string()),
                display_corner_radii_px: None,
            };
            map.insert(
                phone.id.clone(),
                Arc::new(Mutex::new(MockDeviceState::new(phone))),
            );

            if count == 2 {
                let desktop = DeviceDescriptor {
                    id: "mock-desktop-01".to_string(),
                    name: "Mock Local Desktop (Synthetic)".to_string(),
                    platform: Platform::current_host(),
                    target_kind: TargetKind::LocalDesktop,
                    state: ConnectionState::Ready,
                    is_mock: true,
                    width: 480,
                    height: 300,
                    node_id,
                    remote_peer_id: None,
                    capabilities: caps,
                    detail: Some("explicit --mock device; NOT real hardware evidence".to_string()),
                    display_corner_radii_px: None,
                };
                map.insert(
                    desktop.id.clone(),
                    Arc::new(Mutex::new(MockDeviceState::new(desktop))),
                );
            }
        } else {
            let android_count = (count * 2).div_ceil(3);
            let ios_count = count - android_count;
            for i in 1..=android_count {
                let id = format!("mock-android-{i:02}");
                let dev = DeviceDescriptor {
                    id: id.clone(),
                    name: format!("Mock Android #{i:02}"),
                    platform: Platform::Android,
                    target_kind: TargetKind::AttachedPhone,
                    state: ConnectionState::Ready,
                    is_mock: true,
                    width: 240,
                    height: 420,
                    node_id: node_id.clone(),
                    remote_peer_id: None,
                    capabilities: caps.clone(),
                    detail: Some("explicit --mock device; NOT real hardware evidence".to_string()),
                    display_corner_radii_px: None,
                };
                map.insert(id, Arc::new(Mutex::new(MockDeviceState::new(dev))));
            }
            for i in 1..=ios_count {
                let id = format!("mock-ios-{i:02}");
                let dev = DeviceDescriptor {
                    id: id.clone(),
                    name: format!("Mock iPhone #{i:02}"),
                    platform: Platform::Ios,
                    target_kind: TargetKind::AttachedPhone,
                    state: ConnectionState::Ready,
                    is_mock: true,
                    width: 240,
                    height: 420,
                    node_id: node_id.clone(),
                    remote_peer_id: None,
                    capabilities: caps.clone(),
                    detail: Some("explicit --mock device; NOT real hardware evidence".to_string()),
                    display_corner_radii_px: None,
                };
                map.insert(id, Arc::new(Mutex::new(MockDeviceState::new(dev))));
            }
        }

        Self {
            devices: Arc::new(RwLock::new(map)),
            active_stream_tasks: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Number of currently running background stream emitter tasks across all mock devices.
    pub fn active_stream_tasks(&self) -> usize {
        self.active_stream_tasks.load(Ordering::SeqCst)
    }

    async fn get_state(
        &self,
        device_id: &str,
    ) -> Result<Arc<Mutex<MockDeviceState>>, BackendError> {
        self.devices
            .read()
            .await
            .get(device_id)
            .cloned()
            .ok_or_else(|| BackendError::DeviceNotFound(device_id.to_string()))
    }
}

#[async_trait]
impl ControlBackend for MockBackend {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn is_mock(&self) -> bool {
        true
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let map = self.devices.read().await;
        let mut out = Vec::with_capacity(map.len());
        for state in map.values() {
            out.push(state.lock().await.descriptor.clone());
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let state = self.get_state(device_id).await?;
        let (rx, width, height, initial_pkt, should_spawn, stop_notify) = {
            let mut guard = state.lock().await;
            let pkt = guard.emit_png_packet()?;
            let spawn = !guard.stream_running;
            guard.stream_running = true;
            let stop_notify = Arc::new(Notify::new());
            if spawn {
                guard.stop_notify = Arc::clone(&stop_notify);
            }
            (
                guard.tx.subscribe(),
                guard.frame.width,
                guard.frame.height,
                pkt,
                spawn,
                stop_notify,
            )
        };

        if should_spawn {
            let state_bg = Arc::clone(&state);
            let active_tasks = Arc::clone(&self.active_stream_tasks);
            active_tasks.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _task_guard = StreamTaskGuard {
                    counter: active_tasks,
                };
                let mut ticker = interval(Duration::from_millis(60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut idle_ticks: u8 = 0;
                loop {
                    tokio::select! {
                        biased;
                        _ = stop_notify.notified() => break,
                        _ = ticker.tick() => {}
                    }
                    let mut guard = state_bg.lock().await;
                    if !guard.stream_running {
                        break;
                    }
                    if guard.tx.receiver_count() > 0 {
                        idle_ticks = 0;
                        let _ = guard.emit_png_packet();
                    } else {
                        idle_ticks = idle_ticks.saturating_add(1);
                        if idle_ticks >= 2 {
                            guard.stream_running = false;
                            break;
                        }
                    }
                }
            });
        }

        Ok(StreamHandle {
            rx,
            width,
            height,
            codec: VideoCodecKind::Png,
            initial_config: Some(initial_pkt),
            initial_keyframe: None,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Ok(state) = self.get_state(device_id).await {
            let mut guard = state.lock().await;
            guard.stream_running = false;
            guard.stop_notify.notify_waiters();
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let states: Vec<Arc<Mutex<MockDeviceState>>> =
            self.devices.read().await.values().cloned().collect();
        let mut stopped = 0usize;
        for state in states {
            let mut guard = state.lock().await;
            if guard.stream_running {
                guard.stream_running = false;
                guard.stop_notify.notify_waiters();
                stopped += 1;
            }
        }
        stopped
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        let state = self.get_state(device_id).await?;
        let mut guard = state.lock().await;
        guard.frame.captured_at_ms = now_ms();
        Ok(guard.frame.clone())
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        let state = self.get_state(device_id).await?;
        let guard = state.lock().await;
        Ok(vec![
            UiNode {
                id: "mock:id/active_app".to_string(),
                text: guard.active_app.clone(),
                class_name: "mgo.mock.Surface".to_string(),
                bounds: [16, 40, guard.frame.width as i32 - 16, 96],
                clickable: false,
            },
            UiNode {
                id: "mock:id/action_target".to_string(),
                text: format!("count={}", guard.action_counter),
                class_name: "mgo.mock.Button".to_string(),
                bounds: [
                    guard.last_point.0 - 20,
                    guard.last_point.1 - 20,
                    guard.last_point.0 + 20,
                    guard.last_point.1 + 20,
                ],
                clickable: true,
            },
        ])
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let state = self.get_state(device_id).await?;
        let mut guard = state.lock().await;
        match event {
            HumanInputEvent::PointerDown { x, y }
            | HumanInputEvent::PointerMove { x, y }
            | HumanInputEvent::PointerUp { x, y } => {
                guard.last_point = (*x, *y);
                guard.action_counter = guard.action_counter.wrapping_add(1);
                guard.render_frame();
                let _ = guard.emit_png_packet();
            }
            HumanInputEvent::KeyPress { .. } => {
                guard.action_counter = guard.action_counter.wrapping_add(1);
                guard.render_frame();
                let _ = guard.emit_png_packet();
            }
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let state = self.get_state(device_id).await?;
        let mut guard = state.lock().await;

        if let Action::LaunchApp { app_id } = action
            && !validate_app_id(app_id)
        {
            return Err(BackendError::InvalidInput(format!(
                "invalid app_id: {app_id}"
            )));
        }

        if simulate_unknown {
            return Ok(ActionExecResult::unknown(
                "simulated transport disconnect after dispatch (outcome unknown; sealed)",
            ));
        }

        match action {
            Action::Tap { x, y } => {
                guard.last_point = (*x, *y);
            }
            Action::Swipe { x2, y2, .. } => {
                guard.last_point = (*x2, *y2);
            }
            Action::LaunchApp { app_id } => {
                guard.active_app = app_id.clone();
                guard.last_point = (
                    (guard.frame.width as i32 / 3) + ((guard.action_counter as i32 * 17) % 120),
                    120,
                );
            }
            Action::Text { .. } | Action::Key { .. } | Action::Home | Action::Back => {
                guard.last_point = (
                    60 + ((guard.action_counter as i32 * 29) % (guard.frame.width as i32 - 120)),
                    100 + ((guard.action_counter as i32 * 23) % (guard.frame.height as i32 - 180)),
                );
            }
        }

        guard.action_counter = guard.action_counter.wrapping_add(1);
        guard.render_frame();
        let _ = guard.emit_png_packet();
        Ok(ActionExecResult::ok(format!(
            "mock {} applied (counter={})",
            action.kind_name(),
            guard.action_counter
        )))
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        if let Ok(state) = self.get_state(device_id).await {
            state.lock().await.latency.stats()
        } else {
            LatencyStats::default()
        }
    }
}
