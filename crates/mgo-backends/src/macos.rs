use async_trait::async_trait;
#[cfg(target_os = "macos")]
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode,
};
#[cfg(target_os = "macos")]
use mgo_core::{
    ConnectionState, DeviceCapabilities, FramePacket, LatencyTracker, Platform, TargetKind,
    VideoCodecKind, decode_png_to_rgba, now_ms, validate_app_id,
};
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(target_os = "macos")]
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
#[cfg(target_os = "macos")]
use tokio::time::{Duration, sleep, timeout};

pub const MACOS_LOCAL_DEVICE_ID: &str = "desktop:macos-local";

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayPixelsWide(display: u32) -> usize;
        fn CGDisplayPixelsHigh(display: u32) -> usize;
        fn CGEventSourceCreate(state_id: i32) -> *mut c_void;
        fn CGEventCreateMouseEvent(
            source: *const c_void,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> *mut c_void;
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventKeyboardSetUnicodeString(
            event: *mut c_void,
            string_length: usize,
            unicode_string: *const u16,
        );
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    const K_CG_HID_EVENT_TAP: u32 = 0;
    const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;

    /// Strictly read-only TCC Accessibility check (never prompts or modifies permissions).
    pub fn is_accessibility_trusted() -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    pub fn main_display_size() -> (u32, u32) {
        unsafe {
            let id = CGMainDisplayID();
            (
                CGDisplayPixelsWide(id) as u32,
                CGDisplayPixelsHigh(id) as u32,
            )
        }
    }

    pub fn post_mouse(kind: u8, x: i32, y: i32) {
        let ev_type = match kind {
            0 => K_CG_EVENT_LEFT_MOUSE_DOWN,
            1 => K_CG_EVENT_LEFT_MOUSE_UP,
            3 => K_CG_EVENT_LEFT_MOUSE_DRAGGED,
            _ => K_CG_EVENT_MOUSE_MOVED,
        };
        unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            let ev = CGEventCreateMouseEvent(
                src as *const c_void,
                ev_type,
                CGPoint {
                    x: x as f64,
                    y: y as f64,
                },
                K_CG_MOUSE_BUTTON_LEFT,
            );
            if !ev.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
            if !src.is_null() {
                CFRelease(src);
            }
        }
    }

    pub fn post_key(keycode: u16, down: bool) {
        unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            let ev = CGEventCreateKeyboardEvent(src as *const c_void, keycode, down);
            if !ev.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
            if !src.is_null() {
                CFRelease(src);
            }
        }
    }

    pub fn post_unicode_char(ch: char) {
        let mut utf16 = [0u16; 2];
        let slice = ch.encode_utf16(&mut utf16);
        unsafe {
            let src = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
            let down = CGEventCreateKeyboardEvent(src as *const c_void, 0, true);
            if !down.is_null() {
                CGEventKeyboardSetUnicodeString(down, slice.len(), slice.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                CFRelease(down);
            }
            let up = CGEventCreateKeyboardEvent(src as *const c_void, 0, false);
            if !up.is_null() {
                CGEventKeyboardSetUnicodeString(up, slice.len(), slice.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up);
            }
            if !src.is_null() {
                CFRelease(src);
            }
        }
    }
}

pub fn macos_accessibility_trusted() -> bool {
    #[cfg(target_os = "macos")]
    {
        native::is_accessibility_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

pub fn macos_display_size() -> (u32, u32) {
    #[cfg(target_os = "macos")]
    {
        native::main_display_size()
    }
    #[cfg(not(target_os = "macos"))]
    {
        (0, 0)
    }
}

/// Parses `(width, height)` from a PNG IHDR chunk header without decoding pixel data.
pub fn parse_png_dimensions(png_bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png_bytes.len() < 24 || &png_bytes[..8] != SIG || &png_bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([png_bytes[16], png_bytes[17], png_bytes[18], png_bytes[19]]);
    let h = u32::from_be_bytes([png_bytes[20], png_bytes[21], png_bytes[22], png_bytes[23]]);
    Some((w, h))
}

pub fn map_macos_keycode(key: &str) -> u16 {
    match key.to_ascii_lowercase().as_str() {
        "return" | "enter" => 36,
        "tab" => 48,
        "space" => 49,
        "backspace" | "delete" => 51,
        "escape" | "esc" => 53,
        "left" | "arrowleft" => 123,
        "right" | "arrowright" => 124,
        "down" | "arrowdown" => 125,
        "up" | "arrowup" => 126,
        other => other.parse::<u16>().unwrap_or(0),
    }
}

#[cfg(target_os = "macos")]
struct TempFileGuard(PathBuf);

#[cfg(target_os = "macos")]
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(target_os = "macos")]
async fn capture_screen_frame() -> Result<(RgbaFrame, Vec<u8>, u64), BackendError> {
    let t0 = now_ms();
    let tmp =
        TempFileGuard(std::env::temp_dir().join(format!("mgo-mac-{}.png", uuid::Uuid::new_v4())));
    let tmp_arg = tmp.0.to_string_lossy().to_string();

    let status = timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("screencapture")
            .args(["-x", "-m", "-t", "png", &tmp_arg])
            .status(),
    )
    .await
    .map_err(|_| BackendError::Unavailable("screencapture timed out after 5s".to_string()))?
    .map_err(|e| BackendError::Unavailable(e.to_string()))?;

    if !status.success() {
        return Err(BackendError::Unavailable(
            "screencapture failed (Screen Recording permission may be missing)".to_string(),
        ));
    }

    // Record the genuine capture timestamp right as screencapture finishes writing the frame.
    let captured_at_ms = now_ms();

    let (disp_w, disp_h) = native::main_display_size();
    let initial_bytes = std::fs::read(&tmp.0).map_err(|e| BackendError::Internal(e.to_string()))?;
    let png_bytes = if disp_w > 0
        && disp_h > 0
        && let Some((pw, ph)) = parse_png_dimensions(&initial_bytes)
        && (pw != disp_w || ph != disp_h)
    {
        // Scale Retina physical capture (e.g. 2880x1800) to logical display points (1440x900)
        // so observe/mirror image coordinates align 1:1 with CoreGraphics pointer coordinates.
        let sips_ok = timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("sips")
                .args(["-z", &disp_h.to_string(), &disp_w.to_string(), &tmp_arg])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|s| s.success());
        if sips_ok {
            std::fs::read(&tmp.0).unwrap_or(initial_bytes)
        } else {
            initial_bytes
        }
    } else {
        initial_bytes
    };

    drop(tmp);

    let png_for_decode = png_bytes.clone();
    let frame =
        tokio::task::spawn_blocking(move || decode_png_to_rgba(&png_for_decode, captured_at_ms))
            .await
            .map_err(|e| BackendError::Internal(format!("png decode task join failed: {e}")))?
            .map_err(BackendError::Internal)?;

    let elapsed_ms = now_ms().saturating_sub(t0);
    Ok((frame, png_bytes, elapsed_ms))
}

#[cfg(target_os = "macos")]
struct MacosStreamState {
    tx: broadcast::Sender<FramePacket>,
    width: u32,
    height: u32,
    seq: Arc<AtomicU32>,
    latest_frame: Arc<RwLock<Option<RgbaFrame>>>,
    latest_packet: Arc<RwLock<Option<FramePacket>>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "macos")]
impl Drop for MacosStreamState {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

/// Native macOS desktop backend (Direction A/D):
/// - Read-only TCC check (`AXIsProcessTrusted`, never prompts or modifies TCC)
/// - Main display geometry via CoreGraphics
/// - Bounded `screencapture` PNG live stream + RGBA observe/effect verification with genuine timestamps
/// - CoreGraphics mouse/drag/key/unicode injection
/// - Generic `open -b <bundle_id>` app launch with strict bundle ID validation
/// - Fail-closed if TCC Accessibility permission is not granted or on non-macOS hosts.
pub struct MacosDesktopBackend {
    node_id: String,
    #[cfg(target_os = "macos")]
    stream: Arc<Mutex<Option<MacosStreamState>>>,
    #[cfg(target_os = "macos")]
    latency: Arc<Mutex<LatencyTracker>>,
}

impl MacosDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            #[cfg(target_os = "macos")]
            stream: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "macos")]
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    #[cfg(target_os = "macos")]
    fn check_device_id(device_id: &str) -> Result<(), BackendError> {
        if device_id != MACOS_LOCAL_DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        Ok(())
    }
}

#[async_trait]
impl ControlBackend for MacosDesktopBackend {
    fn name(&self) -> &'static str {
        "macos-desktop"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "macos")]
        {
            let trusted = native::is_accessibility_trusted();
            let (width, height) = native::main_display_size();
            vec![DeviceDescriptor {
                id: MACOS_LOCAL_DEVICE_ID.to_string(),
                name: "macOS Local Desktop".to_string(),
                platform: Platform::Macos,
                target_kind: TargetKind::LocalDesktop,
                state: if trusted {
                    ConnectionState::Ready
                } else {
                    ConnectionState::Unauthorized
                },
                is_mock: false,
                width,
                height,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: trusted,
                    screenshot_rgba: trusted,
                    ui_tree: false,
                    touch: false,
                    pointer: trusted,
                    keyboard: trusted,
                    text_input: trusted,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: if trusted {
                    Some("TCC Accessibility trusted".to_string())
                } else {
                    Some("TCC Accessibility not granted (fail-closed; read-only check)".to_string())
                },
                display_corner_radii_px: None,
            }]
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::check_device_id(device_id)?;
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC Accessibility permission not granted (fail-closed)".to_string(),
                ));
            }

            {
                let guard = self.stream.lock().await;
                if let Some(st) = guard.as_ref()
                    && !st.task.is_finished()
                {
                    return Ok(StreamHandle {
                        rx: st.tx.subscribe(),
                        width: st.width,
                        height: st.height,
                        codec: VideoCodecKind::Png,
                        initial_config: st.latest_packet.read().await.clone(),
                        initial_keyframe: None,
                    });
                }
            }

            let (frame, png_bytes, elapsed_ms) = capture_screen_frame().await?;
            self.latency.lock().await.record(elapsed_ms);

            let width = frame.width;
            let height = frame.height;
            let initial_pkt = FramePacket {
                seq: 1,
                timestamp_ms: frame.captured_at_ms,
                codec: VideoCodecKind::Png,
                is_config: false,
                is_keyframe: true,
                width,
                height,
                payload: Bytes::from(png_bytes),
            };

            let (tx, rx) = broadcast::channel(8);
            let seq_counter = Arc::new(AtomicU32::new(2));
            let latest_frame = Arc::new(RwLock::new(Some(frame)));
            let latest_packet = Arc::new(RwLock::new(Some(initial_pkt.clone())));
            let (stop_tx, mut stop_rx) = oneshot::channel();

            let tx_c = tx.clone();
            let seq_c = Arc::clone(&seq_counter);
            let lf_c = Arc::clone(&latest_frame);
            let lp_c = Arc::clone(&latest_packet);
            let lat_c = Arc::clone(&self.latency);

            let task = tokio::spawn(async move {
                let mut idle_ticks: u8 = 0;
                loop {
                    tokio::select! {
                        _ = &mut stop_rx => break,
                        _ = sleep(Duration::from_millis(250)) => {}
                    }
                    if tx_c.receiver_count() == 0 {
                        idle_ticks = idle_ticks.saturating_add(1);
                        if idle_ticks >= 2 {
                            break;
                        }
                        continue;
                    }
                    idle_ticks = 0;
                    if let Ok((f, png, elapsed)) = capture_screen_frame().await {
                        lat_c.lock().await.record(elapsed);
                        let seq = seq_c.fetch_add(1, Ordering::SeqCst);
                        let pkt = FramePacket {
                            seq,
                            timestamp_ms: f.captured_at_ms,
                            codec: VideoCodecKind::Png,
                            is_config: false,
                            is_keyframe: true,
                            width: f.width,
                            height: f.height,
                            payload: Bytes::from(png),
                        };
                        *lf_c.write().await = Some(f);
                        *lp_c.write().await = Some(pkt.clone());
                        let _ = tx_c.send(pkt);
                    }
                }
            });

            let mut guard = self.stream.lock().await;
            *guard = Some(MacosStreamState {
                tx,
                width,
                height,
                seq: seq_counter,
                latest_frame,
                latest_packet,
                stop_tx: Some(stop_tx),
                task,
            });

            Ok(StreamHandle {
                rx,
                width,
                height,
                codec: VideoCodecKind::Png,
                initial_config: Some(initial_pkt),
                initial_keyframe: None,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        #[cfg(target_os = "macos")]
        {
            let mut guard = self.stream.lock().await;
            let _ = guard.take();
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        #[cfg(target_os = "macos")]
        {
            let mut guard = self.stream.lock().await;
            usize::from(guard.take().is_some())
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::check_device_id(device_id)?;
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC permission not granted (fail-closed)".to_string(),
                ));
            }
            // Reuse a recent frame from the active live stream with its genuine timestamp.
            {
                let guard = self.stream.lock().await;
                if let Some(st) = guard.as_ref()
                    && !st.task.is_finished()
                    && let Some(cached) = st.latest_frame.read().await.clone()
                    && now_ms().saturating_sub(cached.captured_at_ms) <= 400
                {
                    return Ok(cached);
                }
            }
            let (frame, _, elapsed_ms) = capture_screen_frame().await?;
            self.latency.lock().await.record(elapsed_ms);
            Ok(frame)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::check_device_id(device_id)?;
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC permission not granted (fail-closed)".to_string(),
                ));
            }
            // Allow WindowServer/AppKit a brief settle window to composite the action effect.
            let target_ms = min_timestamp_ms.saturating_add(120);
            let now = now_ms();
            if now < target_ms {
                sleep(Duration::from_millis(target_ms - now)).await;
            }
            let (frame, png_bytes, elapsed_ms) = capture_screen_frame().await?;
            self.latency.lock().await.record(elapsed_ms);
            {
                let guard = self.stream.lock().await;
                if let Some(st) = guard.as_ref() {
                    let seq = st.seq.fetch_add(1, Ordering::SeqCst);
                    let pkt = FramePacket {
                        seq,
                        timestamp_ms: frame.captured_at_ms,
                        codec: VideoCodecKind::Png,
                        is_config: false,
                        is_keyframe: true,
                        width: frame.width,
                        height: frame.height,
                        payload: Bytes::from(png_bytes),
                    };
                    *st.latest_frame.write().await = Some(frame.clone());
                    *st.latest_packet.write().await = Some(pkt.clone());
                    let _ = st.tx.send(pkt);
                }
            }
            Ok(frame)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (device_id, min_timestamp_ms);
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn ui_tree(&self, _device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        Ok(Vec::new())
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::check_device_id(device_id)?;
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC Accessibility permission not granted (fail-closed)".to_string(),
                ));
            }
            match event {
                HumanInputEvent::PointerDown { x, y } => native::post_mouse(0, *x, *y),
                HumanInputEvent::PointerUp { x, y } => native::post_mouse(1, *x, *y),
                HumanInputEvent::PointerMove { x, y } => native::post_mouse(2, *x, *y),
                HumanInputEvent::KeyPress { key } => {
                    let kc = map_macos_keycode(key);
                    native::post_key(kc, true);
                    sleep(Duration::from_millis(12)).await;
                    native::post_key(kc, false);
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (device_id, event);
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::check_device_id(device_id)?;
            if let Action::LaunchApp { app_id } = action {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid macOS bundle id: {app_id}"
                    )));
                }
                if simulate_unknown {
                    return Ok(ActionExecResult::unknown(
                        "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                    ));
                }
                let status = tokio::process::Command::new("open")
                    .args(["-b", app_id])
                    .status()
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))?;
                if !status.success() {
                    return Err(BackendError::Unavailable(format!(
                        "open -b {app_id} failed"
                    )));
                }
                return Ok(ActionExecResult::ok(format!("launched {app_id}")));
            }
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC Accessibility permission not granted (fail-closed)".to_string(),
                ));
            }
            if simulate_unknown {
                return Ok(ActionExecResult::unknown(
                    "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                ));
            }
            match action {
                Action::Tap { x, y } => {
                    native::post_mouse(2, *x, *y);
                    sleep(Duration::from_millis(10)).await;
                    native::post_mouse(0, *x, *y);
                    sleep(Duration::from_millis(20)).await;
                    native::post_mouse(1, *x, *y);
                    Ok(ActionExecResult::ok("macos CGEvent click posted"))
                }
                Action::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms,
                } => {
                    let steps = ((*duration_ms / 25).clamp(3, 20)) as i32;
                    let step_delay =
                        Duration::from_millis((*duration_ms as u64 / steps as u64).max(8));
                    native::post_mouse(2, *x1, *y1);
                    sleep(Duration::from_millis(10)).await;
                    native::post_mouse(0, *x1, *y1);
                    for i in 1..=steps {
                        sleep(step_delay).await;
                        let nx = x1 + (x2 - x1) * i / steps;
                        let ny = y1 + (y2 - y1) * i / steps;
                        native::post_mouse(3, nx, ny);
                    }
                    sleep(Duration::from_millis(10)).await;
                    native::post_mouse(1, *x2, *y2);
                    Ok(ActionExecResult::ok("macos CGEvent drag posted"))
                }
                Action::Key { key } => {
                    let kc = map_macos_keycode(key);
                    native::post_key(kc, true);
                    sleep(Duration::from_millis(15)).await;
                    native::post_key(kc, false);
                    Ok(ActionExecResult::ok("macos CGEvent key posted"))
                }
                Action::Text { text } => {
                    for ch in text.chars() {
                        native::post_unicode_char(ch);
                        sleep(Duration::from_millis(8)).await;
                    }
                    Ok(ActionExecResult::ok("macos CGEvent unicode posted"))
                }
                Action::Home | Action::Back => {
                    native::post_key(53, true);
                    sleep(Duration::from_millis(15)).await;
                    native::post_key(53, false);
                    Ok(ActionExecResult::ok("macos escape posted"))
                }
                Action::LaunchApp { .. } => unreachable!(),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (device_id, action, simulate_unknown);
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        #[cfg(target_os = "macos")]
        {
            self.latency.lock().await.stats()
        }
        #[cfg(not(target_os = "macos"))]
        {
            LatencyStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_png_ihdr_dimensions() {
        let mut hdr = Vec::new();
        hdr.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        hdr.extend_from_slice(&13u32.to_be_bytes());
        hdr.extend_from_slice(b"IHDR");
        hdr.extend_from_slice(&2880u32.to_be_bytes());
        hdr.extend_from_slice(&1800u32.to_be_bytes());
        assert_eq!(parse_png_dimensions(&hdr), Some((2880, 1800)));
        assert_eq!(parse_png_dimensions(b"not-a-png"), None);
    }

    #[test]
    fn maps_named_macos_keycodes() {
        assert_eq!(map_macos_keycode("Enter"), 36);
        assert_eq!(map_macos_keycode("tab"), 48);
        assert_eq!(map_macos_keycode("Escape"), 53);
        assert_eq!(map_macos_keycode("ArrowLeft"), 123);
        assert_eq!(map_macos_keycode("42"), 42);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn rejects_unknown_device_and_invalid_bundle_id() {
        let backend = MacosDesktopBackend::new("test-node");
        let err = backend
            .execute_action("desktop:other", &Action::Home, false)
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::DeviceNotFound(_)));

        let err2 = backend
            .execute_action(
                MACOS_LOCAL_DEVICE_ID,
                &Action::LaunchApp {
                    app_id: "-evil;rm".to_string(),
                },
                false,
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, BackendError::InvalidInput(_)));

        let unk = backend
            .execute_action(
                MACOS_LOCAL_DEVICE_ID,
                &Action::LaunchApp {
                    app_id: "com.mgo.safe.test".to_string(),
                },
                true,
            )
            .await
            .unwrap();
        assert!(unk.unknown_outcome);
    }
}
