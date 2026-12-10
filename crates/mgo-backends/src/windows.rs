use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode,
};

#[cfg(target_os = "windows")]
use mgo_core::{ConnectionState, DeviceCapabilities, Platform, TargetKind, validate_app_id};

/// Windows desktop backend (Direction A/D):
/// - Structured Win32 `SendInput` / `GetSystemMetrics` / generic app launch under `#[cfg(target_os = "windows")]`
/// - Compile-safe explicit fail-closed stub on non-Windows hosts.
pub struct WindowsDesktopBackend {
    node_id: String,
}

impl WindowsDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
        }
    }
}

#[cfg(target_os = "windows")]
mod win32 {
    #[repr(C)]
    pub struct MouseInput {
        pub dx: i32,
        pub dy: i32,
        pub mouse_data: u32,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    pub struct KeybdInput {
        pub w_vk: u16,
        pub w_scan: u16,
        pub dw_flags: u32,
        pub time: u32,
        pub dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct HardwareInput {
        pub u_msg: u32,
        pub w_param_l: u16,
        pub w_param_h: u16,
    }

    #[repr(C)]
    pub union InputUnion {
        pub mi: std::mem::ManuallyDrop<MouseInput>,
        pub ki: std::mem::ManuallyDrop<KeybdInput>,
        pub hi: HardwareInput,
    }

    #[repr(C)]
    pub struct Input {
        pub r#type: u32,
        pub u: InputUnion,
    }

    pub const INPUT_MOUSE: u32 = 0;
    pub const INPUT_KEYBOARD: u32 = 1;
    pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
    pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
    pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
    pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
    pub const KEYEVENTF_KEYUP: u32 = 0x0002;
    pub const KEYEVENTF_UNICODE: u32 = 0x0004;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetSystemMetrics(index: i32) -> i32;
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    pub fn screen_size() -> (u32, u32) {
        unsafe {
            let w = GetSystemMetrics(0).max(1) as u32;
            let h = GetSystemMetrics(1).max(1) as u32;
            (w, h)
        }
    }

    pub fn send_mouse(x: i32, y: i32, flags: u32) -> bool {
        let (w, h) = screen_size();
        let abs_x = ((x as i64 * 65535) / (w as i64)).clamp(0, 65535) as i32;
        let abs_y = ((y as i64 * 65535) / (h as i64)).clamp(0, 65535) as i32;
        let input = Input {
            r#type: INPUT_MOUSE,
            u: InputUnion {
                mi: std::mem::ManuallyDrop::new(MouseInput {
                    dx: abs_x,
                    dy: abs_y,
                    mouse_data: 0,
                    dw_flags: flags | MOUSEEVENTF_ABSOLUTE,
                    time: 0,
                    dw_extra_info: 0,
                }),
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<Input>() as i32) == 1 }
    }

    pub fn send_unicode_text(text: &str) -> bool {
        let mut inputs = Vec::new();
        for unit in text.encode_utf16() {
            inputs.push(Input {
                r#type: INPUT_KEYBOARD,
                u: InputUnion {
                    ki: std::mem::ManuallyDrop::new(KeybdInput {
                        w_vk: 0,
                        w_scan: unit,
                        dw_flags: KEYEVENTF_UNICODE,
                        time: 0,
                        dw_extra_info: 0,
                    }),
                },
            });
            inputs.push(Input {
                r#type: INPUT_KEYBOARD,
                u: InputUnion {
                    ki: std::mem::ManuallyDrop::new(KeybdInput {
                        w_vk: 0,
                        w_scan: unit,
                        dw_flags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dw_extra_info: 0,
                    }),
                },
            });
        }
        if inputs.is_empty() {
            return true;
        }
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<Input>() as i32,
            ) == inputs.len() as u32
        }
    }
}

#[async_trait]
impl ControlBackend for WindowsDesktopBackend {
    fn name(&self) -> &'static str {
        "windows-desktop"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "windows")]
        {
            let (width, height) = win32::screen_size();
            vec![DeviceDescriptor {
                id: "desktop:windows-local".to_string(),
                name: "Windows Local Desktop".to_string(),
                platform: Platform::Windows,
                target_kind: TargetKind::LocalDesktop,
                state: ConnectionState::Ready,
                is_mock: false,
                width,
                height,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: false,
                    screenshot_rgba: false,
                    ui_tree: false,
                    touch: false,
                    pointer: true,
                    keyboard: true,
                    text_input: true,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some("Win32 SendInput driver (hardware unverified)".to_string()),
            }]
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, _device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(
            "Windows continuous video stream not active".to_string(),
        ))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, _device_id: &str) -> Result<RgbaFrame, BackendError> {
        Err(BackendError::Unavailable(
            "Windows DXGI/GDI screenshot capture requires Windows host".to_string(),
        ))
    }

    async fn ui_tree(&self, _device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        Ok(Vec::new())
    }

    async fn inject_human_input(
        &self,
        _device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        #[cfg(target_os = "windows")]
        {
            let ok = match event {
                HumanInputEvent::PointerDown { x, y } => win32::send_mouse(
                    *x,
                    *y,
                    win32::MOUSEEVENTF_MOVE | win32::MOUSEEVENTF_LEFTDOWN,
                ),
                HumanInputEvent::PointerMove { x, y } => {
                    win32::send_mouse(*x, *y, win32::MOUSEEVENTF_MOVE)
                }
                HumanInputEvent::PointerUp { x, y } => {
                    win32::send_mouse(*x, *y, win32::MOUSEEVENTF_MOVE | win32::MOUSEEVENTF_LEFTUP)
                }
                HumanInputEvent::KeyPress { key } => win32::send_unicode_text(key),
            };
            if !ok {
                return Err(BackendError::Unavailable(
                    "Win32 SendInput failed".to_string(),
                ));
            }
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = event;
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        _device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "windows")]
        {
            match action {
                Action::Tap { x, y } => {
                    let ok = win32::send_mouse(
                        *x,
                        *y,
                        win32::MOUSEEVENTF_MOVE
                            | win32::MOUSEEVENTF_LEFTDOWN
                            | win32::MOUSEEVENTF_LEFTUP,
                    );
                    if !ok {
                        return Err(BackendError::Unavailable("Win32 SendInput failed".into()));
                    }
                    Ok(ActionExecResult::ok("Win32 SendInput click sent"))
                }
                Action::Swipe { x1, y1, x2, y2, .. } => {
                    win32::send_mouse(
                        *x1,
                        *y1,
                        win32::MOUSEEVENTF_MOVE | win32::MOUSEEVENTF_LEFTDOWN,
                    );
                    win32::send_mouse(
                        *x2,
                        *y2,
                        win32::MOUSEEVENTF_MOVE | win32::MOUSEEVENTF_LEFTUP,
                    );
                    Ok(ActionExecResult::ok("Win32 SendInput drag sent"))
                }
                Action::Text { text } => {
                    win32::send_unicode_text(text);
                    Ok(ActionExecResult::ok("Win32 unicode text sent"))
                }
                Action::LaunchApp { app_id } => {
                    if !validate_app_id(app_id) {
                        return Err(BackendError::InvalidInput(format!(
                            "invalid app_id: {app_id}"
                        )));
                    }
                    let status = tokio::process::Command::new("cmd")
                        .args(["/C", "start", "", app_id])
                        .status()
                        .await
                        .map_err(|e| BackendError::Unavailable(e.to_string()))?;
                    if !status.success() {
                        return Err(BackendError::Unavailable(format!("start {app_id} failed")));
                    }
                    Ok(ActionExecResult::ok(format!("launched {app_id}")))
                }
                Action::Key { key } => {
                    win32::send_unicode_text(key);
                    Ok(ActionExecResult::ok("Win32 key sent"))
                }
                Action::Home | Action::Back => Ok(ActionExecResult::ok("Win32 nav ignored")),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = action;
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}
