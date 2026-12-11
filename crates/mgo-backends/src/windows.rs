use async_trait::async_trait;
#[cfg(target_os = "windows")]
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode, validate_app_id,
};
#[cfg(target_os = "windows")]
use mgo_core::{
    ConnectionState, DeviceCapabilities, FramePacket, LatencyTracker, Platform, TargetKind,
    VideoCodecKind, encode_rgba_to_png, now_ms,
};
#[cfg(target_os = "windows")]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(target_os = "windows")]
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
#[cfg(target_os = "windows")]
use tokio::time::{Duration, sleep};

pub const WINDOWS_LOCAL_DEVICE_ID: &str = "desktop:windows-local";

/// Virtual screen geometry `(origin_x, origin_y, width, height)` for Win32 coordinate normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Validated launch target kinds on Windows (strictly zero shell metacharacters, zero `cmd /C`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsLaunchKind {
    Executable(String),
    AppUserModelId(String),
    Uri(String),
}

/// Normalizes a desktop pixel coordinate within `[origin, origin + extent)` to Win32 `SendInput`
/// `MOUSEEVENTF_ABSOLUTE` range `[0, 65535]`.
pub fn normalize_win32_abs_coord(coord: i32, origin: i32, extent: u32) -> i32 {
    if extent <= 1 {
        return 0;
    }
    let max_idx = (extent as i64) - 1;
    let rel = (coord as i64 - origin as i64).clamp(0, max_idx);
    ((rel * 65_535 + (max_idx / 2)) / max_idx).clamp(0, 65_535) as i32
}

/// Converts a 32-bit BGRA/BGRX buffer (e.g. from Win32 GDI `GetDIBits`) into opaque RGBA.
pub fn bgra_to_rgba(bgra: &[u8]) -> Result<Vec<u8>, String> {
    if !bgra.len().is_multiple_of(4) {
        return Err(format!(
            "BGRA buffer length {} is not a multiple of 4",
            bgra.len()
        ));
    }
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        rgba.push(px[2]); // R
        rgba.push(px[1]); // G
        rgba.push(px[0]); // B
        rgba.push(255); // A (GDI often zeroes the 4th byte)
    }
    Ok(rgba)
}

/// Maps key names and single ASCII alphanumeric characters to Win32 virtual key codes (`VK_*`).
pub fn map_windows_vk(key: &str) -> Option<u16> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() == 1 {
        let b = trimmed.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(b.to_ascii_uppercase() as u16);
        }
        if b.is_ascii_digit() {
            return Some(b as u16);
        }
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "return" | "enter" => Some(0x0D),
        "tab" => Some(0x09),
        "escape" | "esc" => Some(0x1B),
        "backspace" => Some(0x08),
        "delete" | "del" => Some(0x2E),
        "insert" | "ins" => Some(0x2D),
        "space" | "spacebar" => Some(0x20),
        "left" | "arrowleft" => Some(0x25),
        "up" | "arrowup" => Some(0x26),
        "right" | "arrowright" => Some(0x27),
        "down" | "arrowdown" => Some(0x28),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "prior" => Some(0x21),
        "pagedown" | "next" => Some(0x22),
        "back" | "browserback" => Some(0xA6),
        "browserhome" => Some(0xAC),
        "volumeup" | "volume_up" => Some(0xAF),
        "volumedown" | "volume_down" => Some(0xAE),
        "volumemute" | "volume_mute" | "mute" => Some(0xAD),
        "win" | "lwin" | "super" | "meta" => Some(0x5B),
        "f1" => Some(0x70),
        "f2" => Some(0x71),
        "f3" => Some(0x72),
        "f4" => Some(0x73),
        "f5" => Some(0x74),
        "f6" => Some(0x75),
        "f7" => Some(0x76),
        "f8" => Some(0x77),
        "f9" => Some(0x78),
        "f10" => Some(0x79),
        "f11" => Some(0x7A),
        "f12" => Some(0x7B),
        other => {
            if let Some(hex) = other.strip_prefix("0x") {
                u16::from_str_radix(hex, 16)
                    .ok()
                    .filter(|&v| (1..=254).contains(&v))
            } else if let Some(dec) = other.strip_prefix("vk:") {
                dec.parse::<u16>().ok().filter(|&v| (1..=254).contains(&v))
            } else {
                None
            }
        }
    }
}

fn contains_shell_metachar(s: &str) -> bool {
    s.bytes().any(|b| {
        b < 0x20
            || b == 0x7F
            || matches!(
                b,
                b' ' | b'\t'
                    | b'&'
                    | b'|'
                    | b';'
                    | b'<'
                    | b'>'
                    | b'^'
                    | b'%'
                    | b'$'
                    | b'`'
                    | b'"'
                    | b'\''
                    | b'('
                    | b')'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'*'
                    | b'?'
                    | b'~'
                    | b'\\'
            )
    })
}

/// Validates a generic Windows app launch identifier without shell interpolation or hardcoded apps:
/// - Simple executable / package ID (`validate_app_id`) -> `Executable`
/// - AppUserModelID (`<PackageFamilyName>!<AppId>`) -> `AppUserModelId`
/// - Safe URI scheme (`<scheme>:<target>`, blocking script/file/shell schemes) -> `Uri`
pub fn validate_windows_launch_target(app_id: &str) -> Result<WindowsLaunchKind, String> {
    if app_id.is_empty() || app_id.len() > 200 {
        return Err("empty or oversized Windows launch target".to_string());
    }
    if app_id.starts_with('-') || app_id.contains("..") || contains_shell_metachar(app_id) {
        return Err(format!("rejected unsafe Windows launch target: {app_id}"));
    }

    if validate_app_id(app_id) {
        return Ok(WindowsLaunchKind::Executable(app_id.to_string()));
    }

    // AppUserModelID: `<PackageFamilyName>!<ApplicationId>`
    if let Some((pkg, app)) = app_id.split_once('!') {
        if !app.contains('!') && validate_app_id(pkg) && validate_app_id(app) {
            return Ok(WindowsLaunchKind::AppUserModelId(app_id.to_string()));
        }
        return Err(format!("invalid Windows AppUserModelID: {app_id}"));
    }

    // Safe URI launch: `<scheme>:<rest>`
    if let Some((scheme, rest)) = app_id.split_once(':') {
        let scheme_ok = (2..=32).contains(&scheme.len())
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        let lower = scheme.to_ascii_lowercase();
        let blocked_scheme = matches!(
            lower.as_str(),
            "file"
                | "javascript"
                | "vbscript"
                | "data"
                | "cmd"
                | "powershell"
                | "ms-msdt"
                | "search-ms"
                | "shell"
        );
        let rest_ok = !rest.is_empty()
            && rest.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b'-' | b'/' | b':' | b'#' | b'@' | b'+')
            });
        if scheme_ok && !blocked_scheme && rest_ok {
            return Ok(WindowsLaunchKind::Uri(app_id.to_string()));
        }
    }

    Err(format!("invalid Windows launch target: {app_id}"))
}

#[cfg(target_os = "windows")]
mod native {
    use super::{VirtualScreenRect, bgra_to_rgba, normalize_win32_abs_coord};
    use mgo_core::{BackendError, RgbaFrame, now_ms};
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HBITMAP, HDC,
        HGDIOBJ, RGBQUAD, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_READOBJECTS, OpenInputDesktop,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
        SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNORMAL,
    };

    struct ScreenDcGuard(HDC);
    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    ReleaseDC(null_mut(), self.0);
                }
            }
        }
    }

    struct MemDcGuard(HDC);
    impl Drop for MemDcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    DeleteObject(self.0 as HGDIOBJ);
                }
            }
        }
    }

    struct SelectGuard {
        dc: HDC,
        old: HGDIOBJ,
    }
    impl Drop for SelectGuard {
        fn drop(&mut self) {
            if !self.dc.is_null() && !self.old.is_null() {
                unsafe {
                    SelectObject(self.dc, self.old);
                }
            }
        }
    }

    /// Returns `true` when Windows UAC / lock-screen secure desktop blocks interactive desktop access.
    pub fn is_secure_desktop_active() -> bool {
        unsafe {
            let hdesk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
            if !hdesk.is_null() {
                CloseDesktop(hdesk);
                return false;
            }
            GetLastError() == ERROR_ACCESS_DENIED
        }
    }

    /// Queries the virtual desktop bounding rectangle, falling back to primary monitor dimensions.
    pub fn virtual_screen_rect() -> Option<VirtualScreenRect> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw > 0 && vh > 0 {
                return Some(VirtualScreenRect {
                    x: vx,
                    y: vy,
                    width: vw as u32,
                    height: vh as u32,
                });
            }
            let pw = GetSystemMetrics(SM_CXSCREEN);
            let ph = GetSystemMetrics(SM_CYSCREEN);
            if pw > 0 && ph > 0 {
                return Some(VirtualScreenRect {
                    x: 0,
                    y: 0,
                    width: pw as u32,
                    height: ph as u32,
                });
            }
            None
        }
    }

    /// Captures the live Win32 virtual screen via GDI `GetDC(0)` + `BitBlt` + `GetDIBits`.
    /// Fails closed on secure desktop, headless zero-size screen, or GDI failure.
    pub fn capture_screen_rgba() -> Result<RgbaFrame, BackendError> {
        if is_secure_desktop_active() {
            return Err(BackendError::Unauthorized(
                "Windows secure desktop (UAC/lock screen) active; capture failed closed".into(),
            ));
        }
        let rect = virtual_screen_rect().ok_or_else(|| {
            BackendError::Unavailable("Windows display metrics unavailable (fail-closed)".into())
        })?;
        let w = rect.width;
        let h = rect.height;
        let byte_len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| BackendError::Internal("Windows screen dimensions overflow".into()))?;

        unsafe {
            let hdc_screen = GetDC(null_mut());
            if hdc_screen.is_null() {
                return Err(BackendError::Unavailable(
                    "Win32 GetDC(0) failed (fail-closed)".into(),
                ));
            }
            let _screen_guard = ScreenDcGuard(hdc_screen);

            let hdc_mem = CreateCompatibleDC(hdc_screen);
            if hdc_mem.is_null() {
                return Err(BackendError::Unavailable(
                    "Win32 CreateCompatibleDC failed".into(),
                ));
            }
            let _mem_guard = MemDcGuard(hdc_mem);

            let hbm = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
            if hbm.is_null() {
                return Err(BackendError::Unavailable(
                    "Win32 CreateCompatibleBitmap failed".into(),
                ));
            }
            let _bm_guard = BitmapGuard(hbm);

            let old = SelectObject(hdc_mem, hbm as HGDIOBJ);
            if old.is_null() {
                return Err(BackendError::Unavailable(
                    "Win32 SelectObject failed".into(),
                ));
            }
            let _select_guard = SelectGuard { dc: hdc_mem, old };

            let blt_ok = BitBlt(
                hdc_mem,
                0,
                0,
                w as i32,
                h as i32,
                hdc_screen,
                rect.x,
                rect.y,
                SRCCOPY | CAPTUREBLT,
            );
            // Win32 GetDIBits contract: hbm MUST NOT be selected into any DC when GetDIBits is called.
            drop(_select_guard);
            if blt_ok == 0 {
                return Err(BackendError::Unavailable(
                    "Win32 BitBlt capture failed (secure desktop or inaccessible session)".into(),
                ));
            }

            let mut bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }],
            };

            let mut bgra = vec![0u8; byte_len];
            let lines = GetDIBits(
                hdc_mem,
                hbm,
                0,
                h,
                bgra.as_mut_ptr() as *mut c_void,
                &mut bmi,
                DIB_RGB_COLORS,
            );
            if lines != h as i32 {
                return Err(BackendError::Unavailable(format!(
                    "Win32 GetDIBits incomplete scanlines: got {lines}, expected {h}"
                )));
            }
            let captured_at_ms = now_ms();
            let rgba = bgra_to_rgba(&bgra).map_err(BackendError::Internal)?;
            Ok(RgbaFrame {
                width: w,
                height: h,
                captured_at_ms,
                rgba,
            })
        }
    }

    pub fn send_mouse(x: i32, y: i32, flags: u32) -> Result<(), BackendError> {
        if is_secure_desktop_active() {
            return Err(BackendError::Unauthorized(
                "Windows secure desktop active; input injection failed closed".into(),
            ));
        }
        let rect = virtual_screen_rect().ok_or_else(|| {
            BackendError::Unavailable("Windows display metrics unavailable".into())
        })?;
        let abs_x = normalize_win32_abs_coord(x, rect.x, rect.width);
        let abs_y = normalize_win32_abs_coord(y, rect.y, rect.height);
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: abs_x,
                    dy: abs_y,
                    mouseData: 0,
                    dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(BackendError::Unavailable(
                "Win32 SendInput(mouse) failed (UIPI or secure desktop)".into(),
            ));
        }
        Ok(())
    }

    pub fn send_mouse_move(x: i32, y: i32) -> Result<(), BackendError> {
        send_mouse(x, y, MOUSEEVENTF_MOVE)
    }

    pub fn send_mouse_down(x: i32, y: i32) -> Result<(), BackendError> {
        send_mouse(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_LEFTDOWN)
    }

    pub fn send_mouse_up(x: i32, y: i32) -> Result<(), BackendError> {
        send_mouse(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_LEFTUP)
    }

    pub fn send_vk(vk: u16, key_up: bool) -> Result<(), BackendError> {
        if is_secure_desktop_active() {
            return Err(BackendError::Unauthorized(
                "Windows secure desktop active; keyboard injection failed closed".into(),
            ));
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let sent = unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
        if sent != 1 {
            return Err(BackendError::Unavailable(
                "Win32 SendInput(vk) failed (UIPI or secure desktop)".into(),
            ));
        }
        Ok(())
    }

    pub fn send_unicode_text(text: &str) -> Result<(), BackendError> {
        if is_secure_desktop_active() {
            return Err(BackendError::Unauthorized(
                "Windows secure desktop active; text injection failed closed".into(),
            ));
        }
        let mut inputs: Vec<INPUT> = Vec::new();
        for unit in text.encode_utf16() {
            let mut down: INPUT = unsafe { zeroed() };
            down.r#type = INPUT_KEYBOARD;
            down.Anonymous.ki = KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE,
                time: 0,
                dwExtraInfo: 0,
            };
            let mut up: INPUT = unsafe { zeroed() };
            up.r#type = INPUT_KEYBOARD;
            up.Anonymous.ki = KEYBDINPUT {
                wVk: 0,
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            };
            inputs.push(down);
            inputs.push(up);
        }
        if inputs.is_empty() {
            return Ok(());
        }
        let expected = inputs.len() as u32;
        let sent = unsafe { SendInput(expected, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent != expected {
            return Err(BackendError::Unavailable(
                "Win32 SendInput(unicode) failed (UIPI or secure desktop)".into(),
            ));
        }
        Ok(())
    }

    pub fn shell_execute_open(target: &str) -> Result<(), BackendError> {
        let mut verb: Vec<u16> = "open".encode_utf16().collect();
        verb.push(0);
        let mut file: Vec<u16> = target.encode_utf16().collect();
        file.push(0);
        let hwnd: HWND = null_mut();
        let res = unsafe {
            ShellExecuteW(
                hwnd,
                verb.as_ptr(),
                file.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) <= 32 {
            return Err(BackendError::Unavailable(format!(
                "Win32 ShellExecuteW failed (code={})",
                res as isize
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
async fn capture_screen_frame() -> Result<(RgbaFrame, Vec<u8>, u64), BackendError> {
    let t0 = now_ms();
    let (frame, png_bytes) = tokio::task::spawn_blocking(|| {
        let frame = native::capture_screen_rgba()?;
        let png = encode_rgba_to_png(&frame).map_err(BackendError::Internal)?;
        Ok::<_, BackendError>((frame, png))
    })
    .await
    .map_err(|e| BackendError::Internal(format!("windows capture task join failed: {e}")))??;
    let elapsed_ms = now_ms().saturating_sub(t0);
    Ok((frame, png_bytes, elapsed_ms))
}

#[cfg(target_os = "windows")]
struct WindowsStreamState {
    tx: broadcast::Sender<FramePacket>,
    width: u32,
    height: u32,
    seq: Arc<AtomicU32>,
    latest_frame: Arc<RwLock<Option<RgbaFrame>>>,
    latest_packet: Arc<RwLock<Option<FramePacket>>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "windows")]
impl Drop for WindowsStreamState {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

/// Native Windows desktop backend (Direction A2 / D):
/// - Real Win32 GDI capture (`GetDC(0)` + `BitBlt` + `GetDIBits`) returning genuine RGBA + PNG mirror stream
/// - Real Win32 `SendInput` pointer, interpolated drag, virtual keycodes, and UTF-16 Unicode text
/// - Generic validated executable/AUMID/URI launch via `Command` / `ShellExecuteW` (zero shell injection)
/// - Fail-closed on secure desktop (UAC/lock screen) and non-Windows hosts.
pub struct WindowsDesktopBackend {
    node_id: String,
    #[cfg(target_os = "windows")]
    stream: Arc<Mutex<Option<WindowsStreamState>>>,
    #[cfg(target_os = "windows")]
    latency: Arc<Mutex<LatencyTracker>>,
}

impl WindowsDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            #[cfg(target_os = "windows")]
            stream: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "windows")]
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    #[cfg(target_os = "windows")]
    fn check_device_id(device_id: &str) -> Result<(), BackendError> {
        if device_id != WINDOWS_LOCAL_DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        Ok(())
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
            let secure = native::is_secure_desktop_active();
            let rect = native::virtual_screen_rect();
            let (width, height) = rect.map(|r| (r.width, r.height)).unwrap_or((0, 0));
            let ready = !secure && width > 0 && height > 0;
            let state = if secure {
                ConnectionState::Unauthorized
            } else if ready {
                ConnectionState::Ready
            } else {
                ConnectionState::Unavailable
            };
            let detail = if secure {
                "Windows secure desktop active (fail-closed)".to_string()
            } else if ready {
                format!("Win32 GDI capture + SendInput ready ({width}x{height})")
            } else {
                "Windows virtual screen unavailable (fail-closed)".to_string()
            };
            vec![DeviceDescriptor {
                id: WINDOWS_LOCAL_DEVICE_ID.to_string(),
                name: "Windows Local Desktop".to_string(),
                platform: Platform::Windows,
                target_kind: TargetKind::LocalDesktop,
                state,
                is_mock: false,
                width,
                height,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: ready,
                    screenshot_rgba: ready,
                    ui_tree: false,
                    touch: false,
                    pointer: ready,
                    keyboard: ready,
                    text_input: ready,
                    launch_app: !secure,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(detail),
                display_corner_radii_px: None,
            }]
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        #[cfg(target_os = "windows")]
        {
            Self::check_device_id(device_id)?;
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
            *guard = Some(WindowsStreamState {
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
        #[cfg(not(target_os = "windows"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        #[cfg(target_os = "windows")]
        {
            let mut guard = self.stream.lock().await;
            let _ = guard.take();
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        #[cfg(target_os = "windows")]
        {
            let mut guard = self.stream.lock().await;
            usize::from(guard.take().is_some())
        }
        #[cfg(not(target_os = "windows"))]
        {
            0
        }
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "windows")]
        {
            Self::check_device_id(device_id)?;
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
            let t0 = now_ms();
            let frame = tokio::task::spawn_blocking(native::capture_screen_rgba)
                .await
                .map_err(|e| {
                    BackendError::Internal(format!("windows capture task join failed: {e}"))
                })??;
            self.latency
                .lock()
                .await
                .record(now_ms().saturating_sub(t0));
            Ok(frame)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "windows")]
        {
            Self::check_device_id(device_id)?;
            let target_ms = min_timestamp_ms.saturating_add(80);
            let now = now_ms();
            if now < target_ms {
                sleep(Duration::from_millis((target_ms - now).min(500))).await;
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
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (device_id, min_timestamp_ms);
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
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
        #[cfg(target_os = "windows")]
        {
            Self::check_device_id(device_id)?;
            match event {
                HumanInputEvent::PointerDown { x, y } => native::send_mouse_down(*x, *y)?,
                HumanInputEvent::PointerMove { x, y } => native::send_mouse_move(*x, *y)?,
                HumanInputEvent::PointerUp { x, y } => native::send_mouse_up(*x, *y)?,
                HumanInputEvent::KeyPress { key } => {
                    if let Some(vk) = map_windows_vk(key) {
                        native::send_vk(vk, false)?;
                        sleep(Duration::from_millis(12)).await;
                        native::send_vk(vk, true)?;
                    } else if key.chars().count() == 1 {
                        native::send_unicode_text(key)?;
                    } else {
                        return Err(BackendError::InvalidInput(format!(
                            "unrecognized Windows key: {key}"
                        )));
                    }
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (device_id, event);
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "windows")]
        {
            Self::check_device_id(device_id)?;
            if let Action::LaunchApp { app_id } = action {
                if native::is_secure_desktop_active() {
                    return Err(BackendError::Unauthorized(
                        "Windows secure desktop active; LaunchApp failed closed".into(),
                    ));
                }
                let target =
                    validate_windows_launch_target(app_id).map_err(BackendError::InvalidInput)?;
                if simulate_unknown {
                    return Ok(ActionExecResult::unknown(
                        "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                    ));
                }
                match target {
                    WindowsLaunchKind::Executable(exe) => {
                        let direct = tokio::process::Command::new(&exe).spawn();
                        if direct.is_err() {
                            native::shell_execute_open(&exe)?;
                        }
                    }
                    WindowsLaunchKind::AppUserModelId(aumid) => {
                        let shell_target = format!("shell:AppsFolder\\{aumid}");
                        native::shell_execute_open(&shell_target)?;
                    }
                    WindowsLaunchKind::Uri(uri) => {
                        native::shell_execute_open(&uri)?;
                    }
                }
                return Ok(ActionExecResult::ok(format!("launched {app_id}")));
            }
            if simulate_unknown {
                return Ok(ActionExecResult::unknown(
                    "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                ));
            }
            match action {
                Action::Tap { x, y } => {
                    native::send_mouse_move(*x, *y)?;
                    sleep(Duration::from_millis(10)).await;
                    native::send_mouse_down(*x, *y)?;
                    sleep(Duration::from_millis(20)).await;
                    native::send_mouse_up(*x, *y)?;
                    Ok(ActionExecResult::ok("Win32 SendInput click posted"))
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
                    native::send_mouse_move(*x1, *y1)?;
                    sleep(Duration::from_millis(10)).await;
                    native::send_mouse_down(*x1, *y1)?;
                    for i in 1..=steps {
                        sleep(step_delay).await;
                        let nx = x1 + (x2 - x1) * i / steps;
                        let ny = y1 + (y2 - y1) * i / steps;
                        native::send_mouse_move(nx, ny)?;
                    }
                    sleep(Duration::from_millis(10)).await;
                    native::send_mouse_up(*x2, *y2)?;
                    Ok(ActionExecResult::ok("Win32 SendInput drag posted"))
                }
                Action::Text { text } => {
                    native::send_unicode_text(text)?;
                    Ok(ActionExecResult::ok("Win32 unicode text posted"))
                }
                Action::Key { key } => {
                    if let Some(vk) = map_windows_vk(key) {
                        native::send_vk(vk, false)?;
                        sleep(Duration::from_millis(12)).await;
                        native::send_vk(vk, true)?;
                        Ok(ActionExecResult::ok("Win32 SendInput key posted"))
                    } else if key.chars().count() == 1 {
                        native::send_unicode_text(key)?;
                        Ok(ActionExecResult::ok("Win32 SendInput unicode key posted"))
                    } else {
                        Err(BackendError::InvalidInput(format!(
                            "unrecognized Windows key: {key}"
                        )))
                    }
                }
                Action::Home => {
                    native::send_vk(0x24, false)?;
                    sleep(Duration::from_millis(12)).await;
                    native::send_vk(0x24, true)?;
                    Ok(ActionExecResult::ok("Win32 VK_HOME posted"))
                }
                Action::Back => {
                    native::send_vk(0x1B, false)?;
                    sleep(Duration::from_millis(12)).await;
                    native::send_vk(0x1B, true)?;
                    Ok(ActionExecResult::ok("Win32 VK_ESCAPE posted"))
                }
                Action::LaunchApp { .. } => unreachable!(),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (device_id, action, simulate_unknown);
            Err(BackendError::Unavailable(
                "windows backend unavailable on non-Windows host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        #[cfg(target_os = "windows")]
        {
            self.latency.lock().await.stats()
        }
        #[cfg(not(target_os = "windows"))]
        {
            LatencyStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_win32_coordinates_across_primary_and_negative_virtual_origins() {
        assert_eq!(normalize_win32_abs_coord(0, 0, 1920), 0);
        assert_eq!(normalize_win32_abs_coord(1919, 0, 1920), 65_535);
        assert_eq!(normalize_win32_abs_coord(960, 0, 1920), 32_785);
        // Negative secondary monitor origin (-1920..0)
        assert_eq!(normalize_win32_abs_coord(-1920, -1920, 3840), 0);
        assert_eq!(normalize_win32_abs_coord(1919, -1920, 3840), 65_535);
        // Clamping out-of-bounds and degenerate extents
        assert_eq!(normalize_win32_abs_coord(-50, 0, 1920), 0);
        assert_eq!(normalize_win32_abs_coord(9999, 0, 1920), 65_535);
        assert_eq!(normalize_win32_abs_coord(10, 0, 0), 0);
        assert_eq!(normalize_win32_abs_coord(10, 0, 1), 0);
    }

    #[test]
    fn converts_bgra_to_opaque_rgba_and_rejects_malformed_lengths() {
        let bgra = [0x10, 0x20, 0x30, 0x00, 0xAA, 0xBB, 0xCC, 0x05];
        let rgba = bgra_to_rgba(&bgra).unwrap();
        assert_eq!(rgba, vec![0x30, 0x20, 0x10, 0xFF, 0xCC, 0xBB, 0xAA, 0xFF]);
        assert!(bgra_to_rgba(&[1, 2, 3]).is_err());
    }

    #[test]
    fn maps_windows_virtual_keycodes_deterministically() {
        assert_eq!(map_windows_vk("Enter"), Some(0x0D));
        assert_eq!(map_windows_vk("return"), Some(0x0D));
        assert_eq!(map_windows_vk("Tab"), Some(0x09));
        assert_eq!(map_windows_vk("Escape"), Some(0x1B));
        assert_eq!(map_windows_vk("Backspace"), Some(0x08));
        assert_eq!(map_windows_vk("Space"), Some(0x20));
        assert_eq!(map_windows_vk("ArrowLeft"), Some(0x25));
        assert_eq!(map_windows_vk("ArrowUp"), Some(0x26));
        assert_eq!(map_windows_vk("ArrowRight"), Some(0x27));
        assert_eq!(map_windows_vk("ArrowDown"), Some(0x28));
        assert_eq!(map_windows_vk("Home"), Some(0x24));
        assert_eq!(map_windows_vk("Back"), Some(0xA6));
        assert_eq!(map_windows_vk("VolumeUp"), Some(0xAF));
        assert_eq!(map_windows_vk("VolumeDown"), Some(0xAE));
        assert_eq!(map_windows_vk("a"), Some(0x41));
        assert_eq!(map_windows_vk("Z"), Some(0x5A));
        assert_eq!(map_windows_vk("1"), Some(0x31));
        assert_eq!(map_windows_vk("F12"), Some(0x7B));
        assert_eq!(map_windows_vk("0x0D"), Some(0x0D));
        assert_eq!(map_windows_vk("vk:27"), Some(27));
        assert_eq!(map_windows_vk(""), None);
        assert_eq!(map_windows_vk("unknown_key_xyz"), None);
    }

    #[test]
    fn validates_windows_launch_targets_and_blocks_shell_injection() {
        assert_eq!(
            validate_windows_launch_target("app.example.exe").unwrap(),
            WindowsLaunchKind::Executable("app.example.exe".into())
        );
        assert_eq!(
            validate_windows_launch_target("Vendor.SampleApp_8wekyb3d8bbwe!App").unwrap(),
            WindowsLaunchKind::AppUserModelId("Vendor.SampleApp_8wekyb3d8bbwe!App".into())
        );
        assert_eq!(
            validate_windows_launch_target("ms-settings:display").unwrap(),
            WindowsLaunchKind::Uri("ms-settings:display".into())
        );

        // Shell metacharacters & dangerous schemes must fail closed
        for bad in [
            "",
            "-flag",
            "app.exe & calc",
            "app.exe | whoami",
            "app.exe; dir",
            "app.exe && echo hi",
            "%COMSPEC%",
            "$(whoami)",
            "file:///C:/Windows/System32/cmd.exe",
            "javascript:alert(1)",
            "powershell:Get-Process",
            "shell:AppsFolder\\evil",
            "..\\..\\Windows\\cmd.exe",
            "a!b!c",
        ] {
            assert!(
                validate_windows_launch_target(bad).is_err(),
                "expected launch target to be rejected: {bad}"
            );
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn non_windows_host_fails_closed_honestly() {
        let backend = WindowsDesktopBackend::new("test-node");
        assert!(backend.discover().await.is_empty());
        assert!(matches!(
            backend.latest_rgba(WINDOWS_LOCAL_DEVICE_ID).await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend.start_stream(WINDOWS_LOCAL_DEVICE_ID).await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend
                .inject_human_input(
                    WINDOWS_LOCAL_DEVICE_ID,
                    &HumanInputEvent::PointerMove { x: 10, y: 10 }
                )
                .await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend
                .execute_action(
                    WINDOWS_LOCAL_DEVICE_ID,
                    &Action::Tap { x: 10, y: 10 },
                    false
                )
                .await,
            Err(BackendError::Unavailable(_))
        ));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn windows_host_rejects_unknown_device_and_invalid_launch() {
        let backend = WindowsDesktopBackend::new("test-node");
        let devs = backend.discover().await;
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].id, WINDOWS_LOCAL_DEVICE_ID);
        assert_eq!(devs[0].platform, Platform::Windows);
        assert!(!devs[0].is_mock);

        let err = backend
            .execute_action("desktop:other", &Action::Home, false)
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::DeviceNotFound(_)));

        let err2 = backend
            .execute_action(
                WINDOWS_LOCAL_DEVICE_ID,
                &Action::LaunchApp {
                    app_id: "calc & whoami".into(),
                },
                false,
            )
            .await
            .unwrap_err();
        assert!(matches!(err2, BackendError::InvalidInput(_)));

        // Exercise real Win32 GDI screen capture on Windows CI / hosts (or verify honest fail-closed error).
        match backend.latest_rgba(WINDOWS_LOCAL_DEVICE_ID).await {
            Ok(frame) => {
                assert!(frame.width > 0 && frame.height > 0);
                assert!(frame.captured_at_ms > 0);
                assert_eq!(
                    frame.rgba.len(),
                    (frame.width as usize) * (frame.height as usize) * 4
                );
            }
            Err(BackendError::Unavailable(_)) | Err(BackendError::Unauthorized(_)) => {
                // Non-interactive service desktop / secure desktop fails closed cleanly.
            }
            Err(other) => panic!("unexpected Windows capture error: {other}"),
        }
    }
}
