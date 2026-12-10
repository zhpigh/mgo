use async_trait::async_trait;
#[cfg(target_os = "linux")]
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode,
};
#[cfg(target_os = "linux")]
use mgo_core::{
    ConnectionState, DeviceCapabilities, FramePacket, LatencyTracker, Platform, TargetKind,
    VideoCodecKind, encode_rgba_to_png, now_ms, validate_app_id,
};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(target_os = "linux")]
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
#[cfg(target_os = "linux")]
use tokio::time::{Duration, sleep};

pub const LINUX_LOCAL_DEVICE_ID: &str = "desktop:linux-local";

/// Optional session environment override used for deterministic unit/integration testing
/// without mutating global process environment variables.
#[derive(Debug, Clone, Default)]
pub struct LinuxSessionEnvOverride {
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_session_type: Option<String>,
}

/// Evaluates X11 vs Wayland/headless environment variables and returns the validated `DISPLAY`
/// string or an explicit fail-closed reason (`WaylandSessionUnsupported` on Wayland).
pub fn evaluate_linux_session_env(
    display: Option<&str>,
    wayland_display: Option<&str>,
    xdg_session_type: Option<&str>,
) -> Result<String, String> {
    if wayland_display.is_some_and(|v| !v.trim().is_empty())
        || xdg_session_type.is_some_and(|v| v.trim().eq_ignore_ascii_case("wayland"))
    {
        return Err(
            "WaylandSessionUnsupported: Wayland session detected; Linux X11 backend fails closed without XWayland/portal".into(),
        );
    }
    match display.map(str::trim).filter(|v| !v.is_empty()) {
        Some(d) => Ok(d.to_string()),
        None => Err("DISPLAY not set; headless Linux desktop fails closed".into()),
    }
}

fn extract_masked_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else {
        ((val as u64 * 255 + (max_val as u64 / 2)) / (max_val as u64)) as u8
    }
}

/// Converts raw X11 `GetImage` (`ZPixmap`) pixel bytes into an opaque RGBA buffer using the
/// root visual's channel masks, `bits_per_pixel`, and server `image_byte_order`.
#[allow(clippy::too_many_arguments)]
pub fn x11_zpixmap_to_rgba(
    data: &[u8],
    width: u32,
    height: u32,
    bits_per_pixel: u8,
    msb_first: bool,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
) -> Result<Vec<u8>, String> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "X11 frame dimensions overflow".to_string())?;
    let bpp_bytes = match bits_per_pixel {
        32 => 4usize,
        24 => 3usize,
        16 => 2usize,
        other => return Err(format!("unsupported X11 ZPixmap bits_per_pixel: {other}")),
    };
    let expected_src = pixel_count
        .checked_mul(bpp_bytes)
        .ok_or_else(|| "X11 source buffer size overflow".to_string())?;
    if data.len() < expected_src {
        return Err(format!(
            "X11 ZPixmap buffer too short: got {} bytes, expected at least {expected_src}",
            data.len()
        ));
    }

    let mut rgba = Vec::with_capacity(pixel_count * 4);

    // Fast path for standard 32-bit little-endian BGRX (Xorg / Xvfb TrueColor depth 24/32).
    if bits_per_pixel == 32
        && !msb_first
        && red_mask == 0x00ff_0000
        && green_mask == 0x0000_ff00
        && blue_mask == 0x0000_00ff
    {
        for px in data[..expected_src].as_chunks::<4>().0 {
            rgba.push(px[2]); // R
            rgba.push(px[1]); // G
            rgba.push(px[0]); // B
            rgba.push(255); // A
        }
        return Ok(rgba);
    }

    for chunk in data[..expected_src].chunks_exact(bpp_bytes) {
        let px: u32 = match (bpp_bytes, msb_first) {
            (4, false) => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            (4, true) => u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            (3, false) => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
            (3, true) => u32::from_be_bytes([0, chunk[0], chunk[1], chunk[2]]),
            (2, false) => u16::from_le_bytes([chunk[0], chunk[1]]) as u32,
            (2, true) => u16::from_be_bytes([chunk[0], chunk[1]]) as u32,
            _ => unreachable!(),
        };
        rgba.push(extract_masked_channel(px, red_mask));
        rgba.push(extract_masked_channel(px, green_mask));
        rgba.push(extract_masked_channel(px, blue_mask));
        rgba.push(255);
    }
    Ok(rgba)
}

/// Maps key names or single characters to standard X11 keysym values (MIT/X.Org `keysymdef.h`).
pub fn map_x11_keysym(key: &str) -> Option<u32> {
    if key.is_empty() {
        return None;
    }
    if key.chars().count() == 1 {
        let ch = key.chars().next().unwrap();
        let cp = ch as u32;
        return match ch {
            '\n' | '\r' => Some(0xff0d),
            '\t' => Some(0xff09),
            '\x08' => Some(0xff08),
            '\x1b' => Some(0xff1b),
            ' '..='~' | '\u{00a0}'..='\u{00ff}' => Some(cp),
            _ if cp >= 0x0100 => Some(0x0100_0000 | cp),
            _ => None,
        };
    }

    match key.trim().to_ascii_lowercase().as_str() {
        "return" | "enter" => Some(0xff0d),
        "tab" => Some(0xff09),
        "escape" | "esc" => Some(0xff1b),
        "backspace" => Some(0xff08),
        "delete" | "del" => Some(0xffff),
        "insert" | "ins" => Some(0xff63),
        "space" | "spacebar" => Some(0x0020),
        "left" | "arrowleft" => Some(0xff51),
        "up" | "arrowup" => Some(0xff52),
        "right" | "arrowright" => Some(0xff53),
        "down" | "arrowdown" => Some(0xff54),
        "home" => Some(0xff50),
        "end" => Some(0xff57),
        "pageup" | "prior" => Some(0xff55),
        "pagedown" | "next" => Some(0xff56),
        "back" | "xf86back" => Some(0x1008_ff26),
        "volumeup" | "volume_up" | "xf86audioraisevolume" => Some(0x1008_ff13),
        "volumedown" | "volume_down" | "xf86audiolowervolume" => Some(0x1008_ff11),
        "volumemute" | "volume_mute" | "mute" | "xf86audiomute" => Some(0x1008_ff12),
        "shift" | "shift_l" => Some(0xffe1),
        "ctrl" | "control" | "control_l" => Some(0xffe3),
        "alt" | "alt_l" => Some(0xffe9),
        "super" | "super_l" | "meta" => Some(0xffeb),
        "f1" => Some(0xffbe),
        "f2" => Some(0xffbf),
        "f3" => Some(0xffc0),
        "f4" => Some(0xffc1),
        "f5" => Some(0xffc2),
        "f6" => Some(0xffc3),
        "f7" => Some(0xffc4),
        "f8" => Some(0xffc5),
        "f9" => Some(0xffc6),
        "f10" => Some(0xffc7),
        "f11" => Some(0xffc8),
        "f12" => Some(0xffc9),
        other => {
            if let Some(hex) = other.strip_prefix("0x") {
                u32::from_str_radix(hex, 16).ok().filter(|&v| v != 0)
            } else {
                None
            }
        }
    }
}

/// Searches an X11 `GetKeyboardMapping` keysym table for `target_keysym` and returns
/// `(keycode, needs_shift)`.
pub fn lookup_x11_keycode(
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: &[u32],
    target_keysym: u32,
) -> Option<(u8, bool)> {
    let stride = keysyms_per_keycode as usize;
    if stride == 0 || target_keysym == 0 {
        return None;
    }
    let key_count = keysyms.len() / stride;
    // Prefer unshifted (column 0) first.
    for idx in 0..key_count {
        if keysyms[idx * stride] == target_keysym {
            let kc = min_keycode.checked_add(idx as u8)?;
            return Some((kc, false));
        }
    }
    // Check shifted (column 1) next.
    if stride >= 2 {
        for idx in 0..key_count {
            if keysyms[idx * stride + 1] == target_keysym {
                let kc = min_keycode.checked_add(idx as u8)?;
                return Some((kc, true));
            }
        }
    }
    // Fallback: X11 single-entry alphabetic keycodes (where column 0 is lowercase and column 1 is 0)
    // implicitly map uppercase ASCII letters via Shift.
    if (b'A' as u32..=b'Z' as u32).contains(&target_keysym) {
        let lower = target_keysym + 32;
        for idx in 0..key_count {
            if keysyms[idx * stride] == lower {
                let kc = min_keycode.checked_add(idx as u8)?;
                return Some((kc, true));
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
mod native {
    use super::{lookup_x11_keycode, map_x11_keysym, x11_zpixmap_to_rgba};
    use mgo_core::{BackendError, RgbaFrame, now_ms};
    use std::sync::{Arc, Mutex};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        self, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ImageFormat, ImageOrder, KEY_PRESS_EVENT,
        KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT, Screen,
    };
    use x11rb::protocol::xtest;
    use x11rb::rust_connection::RustConnection;

    const XK_SHIFT_L: u32 = 0xffe1;

    pub struct X11ProbeInfo {
        pub width: u32,
        pub height: u32,
        pub xtest_available: bool,
    }

    pub struct CachedX11 {
        display: String,
        conn: RustConnection,
        screen_num: usize,
    }

    pub type SharedX11 = Arc<Mutex<Option<CachedX11>>>;

    fn open_x11(display: &str) -> Result<(RustConnection, usize), BackendError> {
        x11rb::connect(Some(display))
            .map_err(|e| BackendError::Unavailable(format!("X11 connect({display}) failed: {e}")))
    }

    /// Runs `f` against a persistent cached X11 connection for `display`, avoiding repeated
    /// connect overhead and preventing Xvfb single-client server resets between operations.
    pub fn with_x11<F, R>(cache: &SharedX11, display: &str, f: F) -> Result<R, BackendError>
    where
        F: FnOnce(&RustConnection, usize) -> Result<R, BackendError>,
    {
        let mut guard = cache
            .lock()
            .map_err(|_| BackendError::Internal("X11 connection lock poisoned".into()))?;
        let needs_connect = guard
            .as_ref()
            .is_none_or(|cached| cached.display != display);
        if needs_connect {
            let (conn, screen_num) = open_x11(display)?;
            *guard = Some(CachedX11 {
                display: display.to_string(),
                conn,
                screen_num,
            });
        }
        let res = {
            let cached = guard.as_ref().expect("X11 connection just initialized");
            f(&cached.conn, cached.screen_num)
        };
        if matches!(res, Err(BackendError::Unavailable(_))) {
            *guard = None;
        }
        res
    }

    fn root_visual_masks(screen: &Screen) -> (u32, u32, u32) {
        for depth in &screen.allowed_depths {
            for vis in &depth.visuals {
                if vis.visual_id == screen.root_visual {
                    return (vis.red_mask, vis.green_mask, vis.blue_mask);
                }
            }
        }
        (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
    }

    fn bits_per_pixel_for_depth(conn: &RustConnection, depth: u8) -> u8 {
        conn.setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .map(|f| f.bits_per_pixel)
            .unwrap_or(32)
    }

    fn ensure_xtest(conn: &RustConnection) -> Result<(), BackendError> {
        xtest::get_version(conn, 2, 2)
            .map_err(|e| BackendError::Unavailable(format!("XTEST extension unavailable: {e}")))?
            .reply()
            .map_err(|e| BackendError::Unavailable(format!("XTEST reply failed: {e}")))?;
        Ok(())
    }

    pub fn probe_x11(cache: &SharedX11, display: &str) -> Result<X11ProbeInfo, BackendError> {
        with_x11(cache, display, |conn, screen_num| {
            let screen = &conn.setup().roots[screen_num];
            let xtest_available = ensure_xtest(conn).is_ok();
            Ok(X11ProbeInfo {
                width: screen.width_in_pixels as u32,
                height: screen.height_in_pixels as u32,
                xtest_available,
            })
        })
    }

    pub fn capture_screen_rgba(
        cache: &SharedX11,
        display: &str,
    ) -> Result<RgbaFrame, BackendError> {
        with_x11(cache, display, |conn, screen_num| {
            let screen = &conn.setup().roots[screen_num];
            let width = screen.width_in_pixels;
            let height = screen.height_in_pixels;
            if width == 0 || height == 0 {
                return Err(BackendError::Unavailable(
                    "X11 root screen has zero dimensions".into(),
                ));
            }
            let (r_mask, g_mask, b_mask) = root_visual_masks(screen);
            let reply = xproto::get_image(
                conn,
                ImageFormat::Z_PIXMAP,
                screen.root,
                0,
                0,
                width,
                height,
                u32::MAX,
            )
            .map_err(|e| BackendError::Unavailable(format!("X11 GetImage send failed: {e}")))?
            .reply()
            .map_err(|e| BackendError::Unavailable(format!("X11 GetImage reply failed: {e}")))?;
            let captured_at_ms = now_ms();
            let bpp = bits_per_pixel_for_depth(conn, reply.depth);
            let msb_first = conn.setup().image_byte_order == ImageOrder::MSB_FIRST;
            let rgba = x11_zpixmap_to_rgba(
                &reply.data,
                width as u32,
                height as u32,
                bpp,
                msb_first,
                r_mask,
                g_mask,
                b_mask,
            )
            .map_err(BackendError::Internal)?;
            Ok(RgbaFrame {
                width: width as u32,
                height: height as u32,
                captured_at_ms,
                rgba,
            })
        })
    }

    pub fn query_pointer(display: &str) -> Result<(i16, i16), BackendError> {
        let (conn, screen_num) = open_x11(display)?;
        let root = conn.setup().roots[screen_num].root;
        let reply = xproto::query_pointer(&conn, root)
            .map_err(|e| BackendError::Unavailable(format!("X11 QueryPointer send failed: {e}")))?
            .reply()
            .map_err(|e| {
                BackendError::Unavailable(format!("X11 QueryPointer reply failed: {e}"))
            })?;
        Ok((reply.root_x, reply.root_y))
    }

    pub fn xtest_motion(
        cache: &SharedX11,
        display: &str,
        x: i32,
        y: i32,
    ) -> Result<(), BackendError> {
        with_x11(cache, display, |conn, screen_num| {
            ensure_xtest(conn)?;
            let root = conn.setup().roots[screen_num].root;
            let rx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            let ry = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            xtest::fake_input(conn, MOTION_NOTIFY_EVENT, 0, 0, root, rx, ry, 0)
                .map_err(|e| BackendError::Unavailable(format!("XTEST MotionNotify send: {e}")))?
                .check()
                .map_err(|e| BackendError::Unavailable(format!("XTEST MotionNotify rejected: {e}")))
        })
    }

    pub fn xtest_button(
        cache: &SharedX11,
        display: &str,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    ) -> Result<(), BackendError> {
        with_x11(cache, display, |conn, screen_num| {
            ensure_xtest(conn)?;
            let root = conn.setup().roots[screen_num].root;
            let rx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            let ry = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            xtest::fake_input(conn, MOTION_NOTIFY_EVENT, 0, 0, root, rx, ry, 0)
                .map_err(|e| BackendError::Unavailable(format!("XTEST MotionNotify send: {e}")))?
                .check()
                .map_err(|e| {
                    BackendError::Unavailable(format!("XTEST MotionNotify rejected: {e}"))
                })?;
            let ev = if pressed {
                BUTTON_PRESS_EVENT
            } else {
                BUTTON_RELEASE_EVENT
            };
            // Per XTEST spec, ButtonPress/ButtonRelease MUST pass root = NONE (0).
            xtest::fake_input(conn, ev, button, 0, x11rb::NONE, 0, 0, 0)
                .map_err(|e| BackendError::Unavailable(format!("XTEST button send: {e}")))?
                .check()
                .map_err(|e| BackendError::Unavailable(format!("XTEST button rejected: {e}")))
        })
    }

    pub fn xtest_keysyms(
        cache: &SharedX11,
        display: &str,
        keys: &[u32],
    ) -> Result<(), BackendError> {
        with_x11(cache, display, |conn, _screen_num| {
            ensure_xtest(conn)?;
            let min_kc = conn.setup().min_keycode;
            let max_kc = conn.setup().max_keycode;
            let count = max_kc.saturating_sub(min_kc).saturating_add(1);
            let map = xproto::get_keyboard_mapping(conn, min_kc, count)
                .map_err(|e| {
                    BackendError::Unavailable(format!("X11 GetKeyboardMapping failed: {e}"))
                })?
                .reply()
                .map_err(|e| {
                    BackendError::Unavailable(format!("X11 GetKeyboardMapping reply failed: {e}"))
                })?;

            let shift_kc =
                lookup_x11_keycode(min_kc, map.keysyms_per_keycode, &map.keysyms, XK_SHIFT_L)
                    .map(|(kc, _)| kc);

            for &sym in keys {
                let (kc, needs_shift) =
                    lookup_x11_keycode(min_kc, map.keysyms_per_keycode, &map.keysyms, sym)
                        .ok_or_else(|| {
                            BackendError::InvalidInput(format!(
                                "X11 keymap has no keycode for keysym 0x{sym:x}"
                            ))
                        })?;
                if needs_shift && let Some(skc) = shift_kc {
                    xtest::fake_input(conn, KEY_PRESS_EVENT, skc, 0, x11rb::NONE, 0, 0, 0)
                        .map_err(|e| BackendError::Unavailable(format!("XTEST shift down: {e}")))?
                        .check()
                        .map_err(|e| {
                            BackendError::Unavailable(format!("XTEST shift down rejected: {e}"))
                        })?;
                }
                xtest::fake_input(conn, KEY_PRESS_EVENT, kc, 0, x11rb::NONE, 0, 0, 0)
                    .map_err(|e| BackendError::Unavailable(format!("XTEST key down: {e}")))?
                    .check()
                    .map_err(|e| {
                        BackendError::Unavailable(format!("XTEST key down rejected: {e}"))
                    })?;
                xtest::fake_input(conn, KEY_RELEASE_EVENT, kc, 0, x11rb::NONE, 0, 0, 0)
                    .map_err(|e| BackendError::Unavailable(format!("XTEST key up: {e}")))?
                    .check()
                    .map_err(|e| {
                        BackendError::Unavailable(format!("XTEST key up rejected: {e}"))
                    })?;
                if needs_shift && let Some(skc) = shift_kc {
                    xtest::fake_input(conn, KEY_RELEASE_EVENT, skc, 0, x11rb::NONE, 0, 0, 0)
                        .map_err(|e| BackendError::Unavailable(format!("XTEST shift up: {e}")))?
                        .check()
                        .map_err(|e| {
                            BackendError::Unavailable(format!("XTEST shift up rejected: {e}"))
                        })?;
                }
            }
            Ok(())
        })
    }

    pub fn xtest_key_name(cache: &SharedX11, display: &str, key: &str) -> Result<(), BackendError> {
        let sym = map_x11_keysym(key)
            .ok_or_else(|| BackendError::InvalidInput(format!("unrecognized X11 key: {key}")))?;
        xtest_keysyms(cache, display, &[sym])
    }

    pub fn xtest_text(cache: &SharedX11, display: &str, text: &str) -> Result<(), BackendError> {
        if text.is_empty() {
            return Ok(());
        }
        let mut syms = Vec::with_capacity(text.chars().count());
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let s = ch.encode_utf8(&mut buf);
            let sym = map_x11_keysym(s).ok_or_else(|| {
                BackendError::InvalidInput("unsupported character for X11 keysym injection".into())
            })?;
            syms.push(sym);
        }
        xtest_keysyms(cache, display, &syms)
    }

    pub fn find_binary_in_path(name: &str) -> Option<std::path::PathBuf> {
        std::env::var_os("PATH").and_then(|pv| {
            std::env::split_paths(&pv)
                .map(|d| d.join(name))
                .find(|p| p.is_file())
        })
    }
}

/// Queries the current X11 root pointer coordinates on Linux (used by Xvfb integration tests).
#[cfg(target_os = "linux")]
pub fn query_x11_pointer_position(display: Option<&str>) -> Result<(i16, i16), BackendError> {
    let disp = match display {
        Some(d) => d.to_string(),
        None => std::env::var("DISPLAY")
            .map_err(|_| BackendError::Unavailable("DISPLAY not set".into()))?,
    };
    native::query_pointer(&disp)
}

#[cfg(target_os = "linux")]
async fn capture_screen_frame(
    x11: native::SharedX11,
    display: String,
) -> Result<(RgbaFrame, Vec<u8>, u64), BackendError> {
    let t0 = now_ms();
    let (frame, png_bytes) = tokio::task::spawn_blocking(move || {
        let frame = native::capture_screen_rgba(&x11, &display)?;
        let png = encode_rgba_to_png(&frame).map_err(BackendError::Internal)?;
        Ok::<_, BackendError>((frame, png))
    })
    .await
    .map_err(|e| BackendError::Internal(format!("linux X11 capture task join failed: {e}")))??;
    let elapsed_ms = now_ms().saturating_sub(t0);
    Ok((frame, png_bytes, elapsed_ms))
}

#[cfg(target_os = "linux")]
struct LinuxStreamState {
    tx: broadcast::Sender<FramePacket>,
    width: u32,
    height: u32,
    seq: Arc<AtomicU32>,
    latest_frame: Arc<RwLock<Option<RgbaFrame>>>,
    latest_packet: Arc<RwLock<Option<FramePacket>>>,
    stop_tx: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(target_os = "linux")]
impl Drop for LinuxStreamState {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

/// Native Linux desktop backend (Direction A3 / D):
/// - Pure-Rust MIT/Apache-2.0 `x11rb` root window capture (`GetImage` -> RGBA + PNG mirror stream)
/// - Pure-Rust `x11rb` `xtest` extension input injection (pointer, drag, keysyms, text) — zero shell tools
/// - Validated `gtk-launch` / direct `exec` generic app launch (no shell metacharacters)
/// - Explicit Wayland (`WaylandSessionUnsupported`) and headless fail-closed behavior.
pub struct LinuxDesktopBackend {
    node_id: String,
    env_override: Option<LinuxSessionEnvOverride>,
    #[cfg(target_os = "linux")]
    x11: native::SharedX11,
    #[cfg(target_os = "linux")]
    stream: Arc<Mutex<Option<LinuxStreamState>>>,
    #[cfg(target_os = "linux")]
    latency: Arc<Mutex<LatencyTracker>>,
}

impl LinuxDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            env_override: None,
            #[cfg(target_os = "linux")]
            x11: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(target_os = "linux")]
            stream: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "linux")]
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    /// Constructs a backend with an explicit session environment override (for deterministic
    /// thread-safe testing of Wayland / headless / custom X11 display handling).
    pub fn with_session_env_override(
        node_id: impl Into<String>,
        env_override: LinuxSessionEnvOverride,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            env_override: Some(env_override),
            #[cfg(target_os = "linux")]
            x11: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(target_os = "linux")]
            stream: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "linux")]
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    pub fn evaluate_session_env(
        display: Option<&str>,
        wayland_display: Option<&str>,
    ) -> Result<(), String> {
        evaluate_linux_session_env(display, wayland_display, None).map(|_| ())
    }

    #[cfg(target_os = "linux")]
    fn resolve_display(&self) -> Result<String, BackendError> {
        if let Some(ov) = &self.env_override {
            return evaluate_linux_session_env(
                ov.display.as_deref(),
                ov.wayland_display.as_deref(),
                ov.xdg_session_type.as_deref(),
            )
            .map_err(BackendError::Unavailable);
        }
        let disp = std::env::var("DISPLAY").ok();
        let wayland = std::env::var("WAYLAND_DISPLAY").ok();
        let session_type = std::env::var("XDG_SESSION_TYPE").ok();
        evaluate_linux_session_env(disp.as_deref(), wayland.as_deref(), session_type.as_deref())
            .map_err(BackendError::Unavailable)
    }

    #[cfg(target_os = "linux")]
    fn check_device_id(device_id: &str) -> Result<(), BackendError> {
        if device_id != LINUX_LOCAL_DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        Ok(())
    }
}

#[async_trait]
impl ControlBackend for LinuxDesktopBackend {
    fn name(&self) -> &'static str {
        "linux-desktop"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "linux")]
        {
            match self.resolve_display() {
                Err(reason) => vec![DeviceDescriptor {
                    id: LINUX_LOCAL_DEVICE_ID.to_string(),
                    name: "Linux Local Desktop".to_string(),
                    platform: Platform::Linux,
                    target_kind: TargetKind::LocalDesktop,
                    state: ConnectionState::Unavailable,
                    is_mock: false,
                    width: 0,
                    height: 0,
                    node_id: self.node_id.clone(),
                    remote_peer_id: None,
                    capabilities: DeviceCapabilities {
                        video_stream: false,
                        screenshot_rgba: false,
                        ui_tree: false,
                        touch: false,
                        pointer: false,
                        keyboard: false,
                        text_input: false,
                        launch_app: false,
                        clipboard_readback: false,
                        human_preemption: true,
                    },
                    detail: Some(reason.to_string()),
                }],
                Ok(disp) => {
                    let disp_c = disp.clone();
                    let x11_c = Arc::clone(&self.x11);
                    let probe =
                        tokio::task::spawn_blocking(move || native::probe_x11(&x11_c, &disp_c))
                            .await
                            .ok()
                            .and_then(Result::ok);
                    match probe {
                        Some(info) => {
                            let xtest_ok = info.xtest_available;
                            let can_capture = info.width > 0 && info.height > 0;
                            let state = if can_capture && xtest_ok {
                                ConnectionState::Ready
                            } else {
                                ConnectionState::Unavailable
                            };
                            let detail = if can_capture && xtest_ok {
                                format!(
                                    "X11 x11rb capture + XTEST ready on {disp} ({}x{})",
                                    info.width, info.height
                                )
                            } else {
                                format!(
                                    "X11 display {disp} connected but XTEST unavailable (fail-closed)"
                                )
                            };
                            vec![DeviceDescriptor {
                                id: LINUX_LOCAL_DEVICE_ID.to_string(),
                                name: "Linux Local Desktop".to_string(),
                                platform: Platform::Linux,
                                target_kind: TargetKind::LocalDesktop,
                                state,
                                is_mock: false,
                                width: info.width,
                                height: info.height,
                                node_id: self.node_id.clone(),
                                remote_peer_id: None,
                                capabilities: DeviceCapabilities {
                                    video_stream: can_capture,
                                    screenshot_rgba: can_capture,
                                    ui_tree: false,
                                    touch: false,
                                    pointer: xtest_ok,
                                    keyboard: xtest_ok,
                                    text_input: xtest_ok,
                                    launch_app: true,
                                    clipboard_readback: false,
                                    human_preemption: true,
                                },
                                detail: Some(detail),
                            }]
                        }
                        None => vec![DeviceDescriptor {
                            id: LINUX_LOCAL_DEVICE_ID.to_string(),
                            name: "Linux Local Desktop".to_string(),
                            platform: Platform::Linux,
                            target_kind: TargetKind::LocalDesktop,
                            state: ConnectionState::Unavailable,
                            is_mock: false,
                            width: 0,
                            height: 0,
                            node_id: self.node_id.clone(),
                            remote_peer_id: None,
                            capabilities: DeviceCapabilities {
                                human_preemption: true,
                                ..Default::default()
                            },
                            detail: Some(format!("X11 display {disp} unreachable (fail-closed)")),
                        }],
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&self.node_id, &self.env_override);
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = self.resolve_display()?;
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

            let (frame, png_bytes, elapsed_ms) =
                capture_screen_frame(Arc::clone(&self.x11), disp.clone()).await?;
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
            let x11_c = Arc::clone(&self.x11);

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
                    if let Ok((f, png, elapsed)) =
                        capture_screen_frame(Arc::clone(&x11_c), disp.clone()).await
                    {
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
            *guard = Some(LinuxStreamState {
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
        #[cfg(not(target_os = "linux"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        #[cfg(target_os = "linux")]
        {
            let mut guard = self.stream.lock().await;
            let _ = guard.take();
        }
        Ok(())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = self.resolve_display()?;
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
            let x11_c = Arc::clone(&self.x11);
            let frame =
                tokio::task::spawn_blocking(move || native::capture_screen_rgba(&x11_c, &disp))
                    .await
                    .map_err(|e| {
                        BackendError::Internal(format!("linux X11 capture task join failed: {e}"))
                    })??;
            self.latency
                .lock()
                .await
                .record(now_ms().saturating_sub(t0));
            Ok(frame)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = device_id;
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = self.resolve_display()?;
            let target_ms = min_timestamp_ms.saturating_add(80);
            let now = now_ms();
            if now < target_ms {
                sleep(Duration::from_millis((target_ms - now).min(500))).await;
            }
            let (frame, png_bytes, elapsed_ms) =
                capture_screen_frame(Arc::clone(&self.x11), disp).await?;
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
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (device_id, min_timestamp_ms);
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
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
        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = self.resolve_display()?;
            let ev = event.clone();
            let x11_c = Arc::clone(&self.x11);
            tokio::task::spawn_blocking(move || match ev {
                HumanInputEvent::PointerDown { x, y } => {
                    native::xtest_button(&x11_c, &disp, x, y, 1, true)
                }
                HumanInputEvent::PointerMove { x, y } => native::xtest_motion(&x11_c, &disp, x, y),
                HumanInputEvent::PointerUp { x, y } => {
                    native::xtest_button(&x11_c, &disp, x, y, 1, false)
                }
                HumanInputEvent::KeyPress { key } => native::xtest_key_name(&x11_c, &disp, &key),
            })
            .await
            .map_err(|e| BackendError::Internal(format!("linux XTEST task join failed: {e}")))?
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (device_id, event);
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = self.resolve_display()?;

            if let Action::LaunchApp { app_id } = action {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid Linux app_id: {app_id}"
                    )));
                }
                if simulate_unknown {
                    return Ok(ActionExecResult::unknown(
                        "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                    ));
                }
                if let Some(gtk_launch) = native::find_binary_in_path("gtk-launch") {
                    let status = tokio::process::Command::new(gtk_launch)
                        .arg(app_id)
                        .env("DISPLAY", &disp)
                        .status()
                        .await
                        .map_err(|e| {
                            BackendError::Unavailable(format!("gtk-launch failed: {e}"))
                        })?;
                    if status.success() {
                        return Ok(ActionExecResult::ok(format!("launched {app_id}")));
                    }
                }
                // Direct exec fallback (no shell interpolation, strictly validated app_id)
                tokio::process::Command::new(app_id)
                    .env("DISPLAY", &disp)
                    .spawn()
                    .map_err(|e| {
                        BackendError::Unavailable(format!("launch {app_id} failed: {e}"))
                    })?;
                return Ok(ActionExecResult::ok(format!("launched {app_id}")));
            }

            if simulate_unknown {
                return Ok(ActionExecResult::unknown(
                    "simulated transport disconnect after dispatch (outcome unknown; sealed)",
                ));
            }

            match action {
                Action::Tap { x, y } => {
                    let (x, y) = (*x, *y);
                    let d1 = disp.clone();
                    let x11_1 = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_button(&x11_1, &d1, x, y, 1, true)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    sleep(Duration::from_millis(20)).await;
                    let x11_2 = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_button(&x11_2, &disp, x, y, 1, false)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST click posted"))
                }
                Action::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms,
                } => {
                    let (x1, y1, x2, y2, dur) = (*x1, *y1, *x2, *y2, *duration_ms);
                    let steps = ((dur / 25).clamp(3, 20)) as i32;
                    let step_delay = Duration::from_millis((dur as u64 / steps as u64).max(8));
                    let d0 = disp.clone();
                    let x11_0 = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_button(&x11_0, &d0, x1, y1, 1, true)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    for i in 1..=steps {
                        sleep(step_delay).await;
                        let nx = x1 + (x2 - x1) * i / steps;
                        let ny = y1 + (y2 - y1) * i / steps;
                        let di = disp.clone();
                        let x11_i = Arc::clone(&self.x11);
                        tokio::task::spawn_blocking(move || {
                            native::xtest_motion(&x11_i, &di, nx, ny)
                        })
                        .await
                        .map_err(|e| BackendError::Internal(e.to_string()))??;
                    }
                    sleep(Duration::from_millis(10)).await;
                    let x11_end = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_button(&x11_end, &disp, x2, y2, 1, false)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST drag posted"))
                }
                Action::Key { key } => {
                    let key_owned = key.clone();
                    let x11_c = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_key_name(&x11_c, &disp, &key_owned)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST key posted"))
                }
                Action::Text { text } => {
                    let text_owned = text.clone();
                    let x11_c = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_text(&x11_c, &disp, &text_owned)
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST text posted"))
                }
                Action::Home => {
                    let x11_c = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_key_name(&x11_c, &disp, "Home")
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST Home posted"))
                }
                Action::Back => {
                    let x11_c = Arc::clone(&self.x11);
                    tokio::task::spawn_blocking(move || {
                        native::xtest_key_name(&x11_c, &disp, "Escape")
                    })
                    .await
                    .map_err(|e| BackendError::Internal(e.to_string()))??;
                    Ok(ActionExecResult::ok("linux XTEST Escape posted"))
                }
                Action::LaunchApp { .. } => unreachable!(),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (device_id, action, simulate_unknown);
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        #[cfg(target_os = "linux")]
        {
            self.latency.lock().await.stats()
        }
        #[cfg(not(target_os = "linux"))]
        {
            LatencyStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_and_headless_fail_closed() {
        assert!(LinuxDesktopBackend::evaluate_session_env(Some(":0"), None).is_ok());

        let wayland_err =
            LinuxDesktopBackend::evaluate_session_env(Some(":0"), Some("wayland-0")).unwrap_err();
        assert!(
            wayland_err.contains("WaylandSessionUnsupported"),
            "expected WaylandSessionUnsupported, got: {wayland_err}"
        );

        let xdg_wayland_err =
            evaluate_linux_session_env(Some(":0"), None, Some("wayland")).unwrap_err();
        assert!(xdg_wayland_err.contains("WaylandSessionUnsupported"));

        assert!(LinuxDesktopBackend::evaluate_session_env(None, None).is_err());
        assert!(LinuxDesktopBackend::evaluate_session_env(Some("  "), None).is_err());
    }

    #[test]
    fn converts_x11_zpixmap_to_rgba_across_formats() {
        // 32-bit LE BGRX fast path (standard Xorg / Xvfb)
        let bgrx = [0x11, 0x22, 0x33, 0x00, 0x44, 0x55, 0x66, 0x00];
        let rgba = x11_zpixmap_to_rgba(
            &bgrx,
            2,
            1,
            32,
            false,
            0x00ff_0000,
            0x0000_ff00,
            0x0000_00ff,
        )
        .unwrap();
        assert_eq!(rgba, vec![0x33, 0x22, 0x11, 0xff, 0x66, 0x55, 0x44, 0xff]);

        // 32-bit BE XRGB
        let xrgb_be = [0x00, 0xaa, 0xbb, 0xcc];
        let rgba_be = x11_zpixmap_to_rgba(
            &xrgb_be,
            1,
            1,
            32,
            true,
            0x00ff_0000,
            0x0000_ff00,
            0x0000_00ff,
        )
        .unwrap();
        assert_eq!(rgba_be, vec![0xaa, 0xbb, 0xcc, 0xff]);

        // Short buffer fails closed
        assert!(
            x11_zpixmap_to_rgba(
                &[0u8; 3],
                1,
                1,
                32,
                false,
                0x00ff_0000,
                0x0000_ff00,
                0x0000_00ff,
            )
            .is_err()
        );
    }

    #[test]
    fn maps_x11_keysyms_and_resolves_shifted_keycodes() {
        assert_eq!(map_x11_keysym("Return"), Some(0xff0d));
        assert_eq!(map_x11_keysym("enter"), Some(0xff0d));
        assert_eq!(map_x11_keysym("Tab"), Some(0xff09));
        assert_eq!(map_x11_keysym("Escape"), Some(0xff1b));
        assert_eq!(map_x11_keysym("ArrowLeft"), Some(0xff51));
        assert_eq!(map_x11_keysym("Home"), Some(0xff50));
        assert_eq!(map_x11_keysym("a"), Some(b'a' as u32));
        assert_eq!(map_x11_keysym("A"), Some(b'A' as u32));
        assert_eq!(map_x11_keysym(" "), Some(0x0020));
        assert_eq!(map_x11_keysym("unknown_key_xyz"), None);

        // Simulated keyboard mapping: min_keycode=8, stride=2
        // kc 8: ('a', 'A'), kc 9: ('1', '!'), kc 10: (Return, 0)
        let table = vec![
            b'a' as u32,
            b'A' as u32,
            b'1' as u32,
            b'!' as u32,
            0xff0d,
            0,
        ];
        assert_eq!(
            lookup_x11_keycode(8, 2, &table, b'a' as u32),
            Some((8, false))
        );
        assert_eq!(
            lookup_x11_keycode(8, 2, &table, b'A' as u32),
            Some((8, true))
        );
        assert_eq!(
            lookup_x11_keycode(8, 2, &table, b'!' as u32),
            Some((9, true))
        );
        assert_eq!(lookup_x11_keycode(8, 2, &table, 0xff0d), Some((10, false)));
        assert_eq!(lookup_x11_keycode(8, 2, &table, 0xff1b), None);
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn non_linux_host_fails_closed_honestly() {
        let backend = LinuxDesktopBackend::new("test-node");
        assert!(backend.discover().await.is_empty());
        assert!(matches!(
            backend.latest_rgba(LINUX_LOCAL_DEVICE_ID).await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend.start_stream(LINUX_LOCAL_DEVICE_ID).await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend
                .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Tap { x: 10, y: 10 }, false)
                .await,
            Err(BackendError::Unavailable(_))
        ));
    }
}
