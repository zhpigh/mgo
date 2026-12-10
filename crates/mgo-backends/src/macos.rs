use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode,
};
#[cfg(target_os = "macos")]
use mgo_core::{
    ConnectionState, DeviceCapabilities, Platform, TargetKind, decode_png_to_rgba, now_ms,
    validate_app_id,
};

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
    const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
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
            _ => K_CG_EVENT_MOUSE_MOVED,
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(
                std::ptr::null(),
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
        }
    }

    pub fn post_key(keycode: u16, down: bool) {
        unsafe {
            let ev = CGEventCreateKeyboardEvent(std::ptr::null(), keycode, down);
            if !ev.is_null() {
                CGEventPost(K_CG_HID_EVENT_TAP, ev);
                CFRelease(ev);
            }
        }
    }

    pub fn post_unicode(text: &str) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let down = CGEventCreateKeyboardEvent(std::ptr::null(), 0, true);
            if !down.is_null() {
                CGEventKeyboardSetUnicodeString(down, utf16.len(), utf16.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, down);
                CFRelease(down);
            }
            let up = CGEventCreateKeyboardEvent(std::ptr::null(), 0, false);
            if !up.is_null() {
                CGEventKeyboardSetUnicodeString(up, utf16.len(), utf16.as_ptr());
                CGEventPost(K_CG_HID_EVENT_TAP, up);
                CFRelease(up);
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

#[cfg(target_os = "macos")]
fn map_macos_keycode(key: &str) -> u16 {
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

/// Native macOS desktop backend (Direction A/D):
/// - Read-only TCC check (`AXIsProcessTrusted`, never prompts or modifies TCC)
/// - Main display geometry via CoreGraphics
/// - Generic `open -b <bundle_id>` app launch
/// - Fail-closed if TCC Accessibility permission is not granted or on non-macOS hosts.
pub struct MacosDesktopBackend {
    node_id: String,
}

impl MacosDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
        }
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
                id: "desktop:macos-local".to_string(),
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
                    video_stream: false,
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
            }]
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, _device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(
            "macOS continuous ScreenCaptureKit video stream not active; use observe screenshot"
                .to_string(),
        ))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, _device_id: &str) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "macos")]
        {
            if !native::is_accessibility_trusted() {
                return Err(BackendError::Unauthorized(
                    "macOS TCC permission not granted (fail-closed)".to_string(),
                ));
            }
            let tmp = std::env::temp_dir().join(format!("mgo-mac-{}.png", uuid::Uuid::new_v4()));
            let status = tokio::process::Command::new("screencapture")
                .args(["-x", "-t", "png", tmp.to_string_lossy().as_ref()])
                .status()
                .await
                .map_err(|e| BackendError::Unavailable(e.to_string()))?;
            if !status.success() {
                return Err(BackendError::Unavailable(
                    "screencapture failed (Screen Recording permission may be missing)".to_string(),
                ));
            }
            let bytes = std::fs::read(&tmp).map_err(|e| BackendError::Internal(e.to_string()))?;
            let _ = std::fs::remove_file(&tmp);
            decode_png_to_rgba(&bytes, now_ms()).map_err(BackendError::Internal)
        }
        #[cfg(not(target_os = "macos"))]
        {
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
        _device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        #[cfg(target_os = "macos")]
        {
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
                    native::post_key(kc, false);
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = event;
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        _device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "macos")]
        {
            if let Action::LaunchApp { app_id } = action {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid macOS bundle id: {app_id}"
                    )));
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
            match action {
                Action::Tap { x, y } => {
                    native::post_mouse(0, *x, *y);
                    native::post_mouse(1, *x, *y);
                    Ok(ActionExecResult::ok("macos CGEvent click posted"))
                }
                Action::Swipe { x1, y1, x2, y2, .. } => {
                    native::post_mouse(0, *x1, *y1);
                    native::post_mouse(2, *x2, *y2);
                    native::post_mouse(1, *x2, *y2);
                    Ok(ActionExecResult::ok("macos CGEvent drag posted"))
                }
                Action::Key { key } => {
                    let kc = map_macos_keycode(key);
                    native::post_key(kc, true);
                    native::post_key(kc, false);
                    Ok(ActionExecResult::ok("macos CGEvent key posted"))
                }
                Action::Text { text } => {
                    native::post_unicode(text);
                    Ok(ActionExecResult::ok("macos CGEvent unicode posted"))
                }
                Action::Home | Action::Back => {
                    native::post_key(53, true);
                    native::post_key(53, false);
                    Ok(ActionExecResult::ok("macos escape posted"))
                }
                Action::LaunchApp { .. } => unreachable!(),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = action;
            Err(BackendError::Unavailable(
                "macos backend unavailable on non-macOS host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}
