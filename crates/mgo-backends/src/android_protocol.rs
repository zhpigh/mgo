//! Verified scrcpy 5.0.1 wire protocol constants, packet encoders/decoders,
//! `adb devices -l` parser, and `uiautomator dump` XML parser.
//!
//! Protocol constants verified directly against `/opt/homebrew/share/scrcpy/scrcpy-server` (5.0.1):
//! - Server version arg: `"5.0.1"`
//! - Server options: `tunnel_forward=true`, `audio=false`, `control=true`, `video_codec=h264`,
//!   `send_device_meta=true`, `send_stream_meta=true`, `send_frame_meta=true`, `send_dummy_byte=true`
//! - `DEVICE_NAME_FIELD_LENGTH = 64`
//! - `Streamer.writeVideoHeader`: 4-byte BE codec id (`0x68323634` = "h264")
//! - `Streamer.writeSessionMeta`: 12-byte header with top bit `PACKET_FLAG_SESSION (1 << 63)` set:
//!   `[flags: u32 BE (bit 31 set)][width: u32 BE][height: u32 BE]`
//! - `Streamer.writeFrameMeta`: 12-byte header `[pts_and_flags: u64 BE][size: u32 BE]`
//!   - `PACKET_FLAG_CONFIG = 1 << 62` (`0x4000_0000_0000_0000`)
//!   - `PACKET_FLAG_KEY_FRAME = 1 << 61` (`0x2000_0000_0000_0000`)

use mgo_core::{ConnectionState, UiNode};

pub const SCRCPY_VERSION: &str = "5.0.1";
/// Stable versioned remote jar path used with `cleanup=false` to eliminate `ClassNotFoundException`
/// races when restarting or running concurrent streams on the same Android phone.
pub const SCRCPY_REMOTE_JAR_PATH: &str = "/data/local/tmp/mgo-scrcpy-server-5.0.1.jar";
pub const DEVICE_NAME_FIELD_LENGTH: usize = 64;
pub const VIDEO_CODEC_ID_H264: u32 = 0x6832_3634; // "h264"

/// Default Android scrcpy video frame rate (configurable via `MGO_ANDROID_MAX_FPS`).
pub const DEFAULT_ANDROID_MAX_FPS: u32 = 60;
/// Minimum allowed `MGO_ANDROID_MAX_FPS` value.
pub const MIN_ANDROID_MAX_FPS: u32 = 1;
/// Maximum allowed `MGO_ANDROID_MAX_FPS` value.
pub const MAX_ANDROID_MAX_FPS: u32 = 120;
/// Default Android scrcpy maximum video dimension in pixels (configurable via `MGO_ANDROID_MAX_SIZE`).
/// Keeps MediaTek / Snapdragon hardware H.264 encoders at smooth ~60fps without stalling full-res
/// 1080x2400@60fps encoders (verified live: OPPO PDYM20 MediaTek `c2.mtk.avc.encoder` stalls at
/// 0fps for 1072x2400@60fps, while 576x1280@60fps sustains 53.7fps).
pub const DEFAULT_ANDROID_MAX_SIZE: u32 = 1280;
/// Minimum non-zero `MGO_ANDROID_MAX_SIZE` value (0 explicitly requests unscaled native resolution).
pub const MIN_ANDROID_MAX_SIZE: u32 = 240;
/// Maximum allowed `MGO_ANDROID_MAX_SIZE` value.
pub const MAX_ANDROID_MAX_SIZE: u32 = 4096;
/// Brief hold duration (ms) between `ACTION_DOWN` and `ACTION_UP` for scrcpy keycode taps so
/// Android `InputDispatcher` and OEM ROMs never coalesce/drop 0ms key pairs.
pub const ANDROID_KEYCODE_TAP_HOLD_MS: u64 = 25;
/// Actionable OEM permission remediation hint surfaced when ColorOS/MIUI/OriginOS blocks
/// `INJECT_EVENTS` for `app_process` / `adb shell input`.
pub const ANDROID_OEM_PERMISSION_HINT: &str = "Android rejected input injection (INJECT_EVENTS permission denied). Enable 'Disable permission monitoring' (OPPO/OnePlus/Realme ColorOS) or 'USB debugging (Security Settings)' (Xiaomi MIUI/HyperOS, Vivo OriginOS) in Developer Options.";

pub const PACKET_FLAG_SESSION: u64 = 1u64 << 63;
pub const PACKET_FLAG_CONFIG: u64 = 1u64 << 62;
pub const PACKET_FLAG_KEY_FRAME: u64 = 1u64 << 61;

// ControlMessage types (client -> server) verified from ControlMessage.java in scrcpy 5.0.1
// (`/opt/homebrew/share/scrcpy/scrcpy-server`, git rev dc8a55a24c27ae78ae202b5a3288da681d0f141a):
// - TYPE_INJECT_KEYCODE      (0): [type:u8][action:u8][keycode:i32 BE][repeat:i32 BE][metastate:i32 BE] (14B)
// - TYPE_INJECT_TEXT         (1): [type:u8][len:u32 BE][utf8:len B] (max 300B per INJECT_TEXT_MAX_LENGTH)
// - TYPE_INJECT_TOUCH_EVENT  (2): [type:u8][action:u8][pointer_id:i64 BE][x:i32 BE][y:i32 BE]
//                                 [w:u16 BE][h:u16 BE][pressure:u16 BE][action_btn:i32 BE][buttons:i32 BE] (32B)
// - TYPE_INJECT_SCROLL_EVENT (3): [type:u8][x:i32 BE][y:i32 BE][w:u16 BE][h:u16 BE]
//                                 [hscroll:i16 BE fp][vscroll:i16 BE fp][buttons:i32 BE] (21B)
// - TYPE_BACK_OR_SCREEN_ON   (4): [type:u8][action:u8] (2B; DOWN=0 wakes when screen off, else BACK)
// - TYPE_GET_CLIPBOARD       (8): [type:u8][copy_key:u8] (2B)
// - TYPE_SET_CLIPBOARD       (9): [type:u8][seq:u64 BE][paste:u8][len:u32 BE][utf8:len B]
//                                 (server max 262_130B per CLIPBOARD_TEXT_MAX_LENGTH)
// - TYPE_SET_DISPLAY_POWER  (10): [type:u8][on:u8] (2B; boolean 0=off/1=on -> POWER_MODE_OFF/NORMAL)
// - TYPE_START_APP          (16): [type:u8][len:u8][utf8:len B]
pub const CTRL_TYPE_INJECT_KEYCODE: u8 = 0;
pub const CTRL_TYPE_INJECT_TEXT: u8 = 1;
pub const CTRL_TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const CTRL_TYPE_INJECT_SCROLL_EVENT: u8 = 3;
pub const CTRL_TYPE_BACK_OR_SCREEN_ON: u8 = 4;
pub const CTRL_TYPE_GET_CLIPBOARD: u8 = 8;
pub const CTRL_TYPE_SET_CLIPBOARD: u8 = 9;
pub const CTRL_TYPE_SET_DISPLAY_POWER: u8 = 10;
pub const CTRL_TYPE_START_APP: u8 = 16;

/// Verified `ControlMessageReader.INJECT_TEXT_MAX_LENGTH` in scrcpy 5.0.1.
pub const INJECT_TEXT_MAX_LENGTH: usize = 300;
/// Verified `ControlMessageReader.CLIPBOARD_TEXT_MAX_LENGTH` in scrcpy 5.0.1 (`262144 - 14`).
pub const CLIPBOARD_TEXT_MAX_LENGTH: usize = 262_130;
/// Conservative mgo safety cap (64 KiB) for clipboard text injection.
pub const SAFE_CLIPBOARD_TEXT_MAX_BYTES: usize = 65_536;

// DeviceMessage types (server -> client) verified from DeviceMessage.java in scrcpy 5.0.1
pub const DEV_MSG_TYPE_CLIPBOARD: u8 = 0;
pub const DEV_MSG_TYPE_ACK_CLIPBOARD: u8 = 1;
pub const DEV_MSG_TYPE_UHID_OUTPUT: u8 = 2;

// Android MotionEvent / KeyEvent action constants
pub const AMOTION_EVENT_ACTION_DOWN: u8 = 0;
pub const AMOTION_EVENT_ACTION_UP: u8 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: u8 = 2;
pub const AKEY_EVENT_ACTION_DOWN: u8 = 0;
pub const AKEY_EVENT_ACTION_UP: u8 = 1;
pub const POINTER_ID_GENERIC_FINGER: i64 = -2;

// Android KeyEvent metastate flags (`android.view.KeyEvent.META_*`)
pub const AMETA_NONE: u32 = 0;
pub const AMETA_CTRL_ON: u32 = 0x0000_1000;
pub const AMETA_CTRL_LEFT_ON: u32 = 0x0000_2000;
pub const AMETA_CTRL_LEFT_MASK: u32 = AMETA_CTRL_ON | AMETA_CTRL_LEFT_ON;

// Android KeyEvent navigation, editing, shortcut, power/wake, and clipboard keycodes
pub const ANDROID_KEYCODE_HOME: u32 = 3;
pub const ANDROID_KEYCODE_BACK: u32 = 4;
pub const ANDROID_KEYCODE_DPAD_UP: u32 = 19;
pub const ANDROID_KEYCODE_DPAD_DOWN: u32 = 20;
pub const ANDROID_KEYCODE_DPAD_LEFT: u32 = 21;
pub const ANDROID_KEYCODE_DPAD_RIGHT: u32 = 22;
pub const ANDROID_KEYCODE_POWER: u32 = 26;
pub const ANDROID_KEYCODE_A: u32 = 29;
pub const ANDROID_KEYCODE_C: u32 = 31;
pub const ANDROID_KEYCODE_V: u32 = 50;
pub const ANDROID_KEYCODE_X: u32 = 52;
pub const ANDROID_KEYCODE_Z: u32 = 54;
pub const ANDROID_KEYCODE_TAB: u32 = 61;
pub const ANDROID_KEYCODE_SPACE: u32 = 62;
pub const ANDROID_KEYCODE_ENTER: u32 = 66;
pub const ANDROID_KEYCODE_DEL: u32 = 67;
pub const ANDROID_KEYCODE_ESCAPE: u32 = 111;
pub const ANDROID_KEYCODE_FORWARD_DEL: u32 = 112;
pub const ANDROID_KEYCODE_CTRL_LEFT: u32 = 113;
pub const ANDROID_KEYCODE_APP_SWITCH: u32 = 187;
pub const ANDROID_KEYCODE_SLEEP: u32 = 223;
pub const ANDROID_KEYCODE_WAKEUP: u32 = 224;
pub const ANDROID_KEYCODE_CUT: u32 = 277;
pub const ANDROID_KEYCODE_COPY: u32 = 278;
pub const ANDROID_KEYCODE_PASTE: u32 = 279;

/// Android `KeyEvent` keycode + `metastate` bitmask pair for scrcpy `TYPE_INJECT_KEYCODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidKeyCombo {
    pub keycode: u32,
    pub metastate: u32,
}

impl AndroidKeyCombo {
    pub const fn plain(keycode: u32) -> Self {
        Self {
            keycode,
            metastate: AMETA_NONE,
        }
    }

    pub const fn with_ctrl(keycode: u32) -> Self {
        Self {
            keycode,
            metastate: AMETA_CTRL_LEFT_MASK,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoHeaderPacket {
    SessionMeta {
        width: u32,
        height: u32,
        flags: u32,
    },
    FrameMeta {
        pts: u64,
        is_config: bool,
        is_keyframe: bool,
        payload_size: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceMessage {
    Clipboard(String),
    AckClipboard(u64),
    UhidOutput { id: u16, data: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAdbDevice {
    pub serial: String,
    pub state: ConnectionState,
    pub model: String,
    pub raw_state: String,
}

pub fn build_scrcpy_server_args(scid: u32, max_size: u32, max_fps: u32) -> Vec<String> {
    vec![
        format!("CLASSPATH={SCRCPY_REMOTE_JAR_PATH}"),
        "app_process".to_string(),
        "/".to_string(),
        "com.genymobile.scrcpy.Server".to_string(),
        SCRCPY_VERSION.to_string(),
        format!("scid={scid:08x}"),
        "tunnel_forward=true".to_string(),
        "audio=false".to_string(),
        "control=true".to_string(),
        "video_codec=h264".to_string(),
        format!("max_size={max_size}"),
        format!("max_fps={max_fps}"),
        "video_codec_options=i-frame-interval:int=2,repeat-previous-frame-after:long=5000000"
            .to_string(),
        "send_device_meta=true".to_string(),
        "send_stream_meta=true".to_string(),
        "send_frame_meta=true".to_string(),
        "send_dummy_byte=true".to_string(),
        "cleanup=false".to_string(),
    ]
}

/// Parses `MGO_ANDROID_MAX_FPS`, defaulting to [`DEFAULT_ANDROID_MAX_FPS`] (60) and clamping to
/// `[MIN_ANDROID_MAX_FPS, MAX_ANDROID_MAX_FPS]`.
pub fn parse_android_max_fps(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&v| v > 0)
        .map(|v| v.clamp(MIN_ANDROID_MAX_FPS, MAX_ANDROID_MAX_FPS))
        .unwrap_or(DEFAULT_ANDROID_MAX_FPS)
}

/// Parses `MGO_ANDROID_MAX_SIZE`, defaulting to [`DEFAULT_ANDROID_MAX_SIZE`] (1280).
/// `0` is preserved to explicitly request unscaled native resolution; positive values are clamped
/// to `[MIN_ANDROID_MAX_SIZE, MAX_ANDROID_MAX_SIZE]`.
pub fn parse_android_max_size(raw: Option<&str>) -> u32 {
    match raw.and_then(|s| s.trim().parse::<u32>().ok()) {
        Some(0) => 0,
        Some(v) => v.clamp(MIN_ANDROID_MAX_SIZE, MAX_ANDROID_MAX_SIZE),
        None => DEFAULT_ANDROID_MAX_SIZE,
    }
}

/// Clamps touch coordinates into `[0, width - 1]` x `[0, height - 1]` so scrcpy's
/// `Device.getPhysicalPoint` never silently drops edge/boundary clicks.
pub fn clamp_touch_point(x: i32, y: i32, width: u32, height: u32) -> (i32, i32) {
    let cx = if width > 0 {
        x.clamp(0, width.saturating_sub(1).min(i32::MAX as u32) as i32)
    } else {
        x.max(0)
    };
    let cy = if height > 0 {
        y.clamp(0, height.saturating_sub(1).min(i32::MAX as u32) as i32)
    } else {
        y.max(0)
    };
    (cx, cy)
}

/// Computes scrcpy 5.0.1's target video stream `(width, height)` for physical display
/// `(phys_w, phys_h)` and `max_size` (matching scrcpy's 8-pixel alignment rounding).
pub fn compute_scrcpy_target_dimensions(phys_w: u32, phys_h: u32, max_size: u32) -> (u32, u32) {
    if max_size == 0 || phys_w == 0 || phys_h == 0 || phys_w.max(phys_h) <= max_size {
        return (phys_w, phys_h);
    }
    let aligned_max = (max_size & !7).max(8);
    if phys_h >= phys_w {
        let h = aligned_max;
        let scaled_w = ((phys_w as f64) * (h as f64) / (phys_h as f64)).round() as u32;
        let w = (scaled_w & !7).max(8);
        (w, h)
    } else {
        let w = aligned_max;
        let scaled_h = ((phys_h as f64) * (w as f64) / (phys_w as f64)).round() as u32;
        let h = (scaled_h & !7).max(8);
        (w, h)
    }
}

/// Scales physical display corner radii `[tl, tr, br, bl]` proportionally from physical pixels
/// `(phys_w, phys_h)` into stream coordinates `(stream_w, stream_h)` so `radii_px / stream_w`
/// matches `physical_radii_px / phys_w` with zero corner-radius bloat.
pub fn scale_corner_radii_for_stream(
    radii_px: [f32; 4],
    phys_w: u32,
    phys_h: u32,
    stream_w: u32,
    stream_h: u32,
) -> [f32; 4] {
    if phys_w == 0 || phys_h == 0 || stream_w == 0 || stream_h == 0 {
        return radii_px;
    }
    let oriented_phys_w = if (stream_w > stream_h) != (phys_w > phys_h) {
        phys_h
    } else {
        phys_w
    };
    if oriented_phys_w == 0 || stream_w == oriented_phys_w {
        return radii_px;
    }
    let scale = (stream_w as f32) / (oriented_phys_w as f32);
    [
        radii_px[0] * scale,
        radii_px[1] * scale,
        radii_px[2] * scale,
        radii_px[3] * scale,
    ]
}

/// Scales `uiautomator dump` physical node bounds `[x1, y1, x2, y2]` from `(phys_w, phys_h)` into
/// the active canonical coordinate space `(target_w, target_h)` (orientation-aware).
pub fn scale_ui_nodes_to_space(
    mut nodes: Vec<UiNode>,
    phys_w: u32,
    phys_h: u32,
    target_w: u32,
    target_h: u32,
) -> Vec<UiNode> {
    if phys_w == 0 || phys_h == 0 || target_w == 0 || target_h == 0 {
        return nodes;
    }
    let (src_w, src_h) = if (target_w > target_h) != (phys_w > phys_h) {
        (phys_h, phys_w)
    } else {
        (phys_w, phys_h)
    };
    if src_w == target_w && src_h == target_h {
        return nodes;
    }
    let max_x = target_w.min(i32::MAX as u32) as i32;
    let max_y = target_h.min(i32::MAX as u32) as i32;
    let sx = (target_w as f64) / (src_w as f64);
    let sy = (target_h as f64) / (src_h as f64);
    for node in &mut nodes {
        let [x1, y1, x2, y2] = node.bounds;
        node.bounds = [
            ((x1 as f64) * sx).round().clamp(0.0, max_x as f64) as i32,
            ((y1 as f64) * sy).round().clamp(0.0, max_y as f64) as i32,
            ((x2 as f64) * sx).round().clamp(0.0, max_x as f64) as i32,
            ((y2 as f64) * sy).round().clamp(0.0, max_y as f64) as i32,
        ];
    }
    nodes
}

/// Scales a coordinate in video stream space (`stream_w x stream_h`, e.g. `576x1280` when
/// `max_size=1280`) into physical display pixels (`phys_w x phys_h`, e.g. `1080x2400`) for
/// `adb shell input tap` / `swipe` fallback, preserving landscape/portrait orientation.
pub fn scale_stream_to_physical_point(
    x: i32,
    y: i32,
    stream_w: u32,
    stream_h: u32,
    phys_w: u32,
    phys_h: u32,
) -> (i32, i32) {
    if stream_w == 0 || stream_h == 0 || phys_w == 0 || phys_h == 0 {
        return (x.max(0), y.max(0));
    }
    let (target_w, target_h) = if (stream_w > stream_h) != (phys_w > phys_h) {
        (phys_h, phys_w)
    } else {
        (phys_w, phys_h)
    };
    let (cx, cy) = clamp_touch_point(x, y, stream_w, stream_h);
    let sx = ((cx as f64) * (target_w as f64) / (stream_w as f64)).round() as i32;
    let sy = ((cy as f64) * (target_h as f64) / (stream_h as f64)).round() as i32;
    clamp_touch_point(sx, sy, target_w, target_h)
}

/// Returns `true` if a `scrcpy-server` stdout/stderr diagnostic indicates Android rejected
/// `INJECT_EVENTS` (e.g. ColorOS/MIUI/OriginOS security restriction).
pub fn detect_scrcpy_inject_permission_denied(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("inject_events")
        || lower.contains("usb debugging (security settings)")
        || (lower.contains("securityexception")
            && (lower.contains("inject")
                || lower.contains("permission")
                || lower.contains("input")))
}

pub fn parse_device_meta_name(buf: &[u8; DEVICE_NAME_FIELD_LENGTH]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

pub fn parse_video_packet_header(header: &[u8; 12]) -> VideoHeaderPacket {
    let first_u64 = u64::from_be_bytes([
        header[0], header[1], header[2], header[3], header[4], header[5], header[6], header[7],
    ]);
    if (first_u64 & PACKET_FLAG_SESSION) != 0 {
        let flags = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let width = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let height = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        VideoHeaderPacket::SessionMeta {
            width,
            height,
            flags,
        }
    } else {
        let is_config = (first_u64 & PACKET_FLAG_CONFIG) != 0;
        let is_keyframe = (first_u64 & PACKET_FLAG_KEY_FRAME) != 0;
        let pts = first_u64 & !(PACKET_FLAG_SESSION | PACKET_FLAG_CONFIG | PACKET_FLAG_KEY_FRAME);
        let payload_size = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        VideoHeaderPacket::FrameMeta {
            pts,
            is_config,
            is_keyframe,
            payload_size,
        }
    }
}

/// Encodes `TYPE_INJECT_TOUCH_EVENT` (32 bytes) per scrcpy 5.0.1 `ControlMessageReader`.
#[allow(clippy::too_many_arguments)]
pub fn encode_inject_touch(
    action: u8,
    pointer_id: i64,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    pressure_u16: u16,
    action_button: i32,
    buttons: i32,
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = CTRL_TYPE_INJECT_TOUCH_EVENT;
    buf[1] = action;
    buf[2..10].copy_from_slice(&pointer_id.to_be_bytes());
    buf[10..14].copy_from_slice(&x.to_be_bytes());
    buf[14..18].copy_from_slice(&y.to_be_bytes());
    buf[18..20].copy_from_slice(&width.to_be_bytes());
    buf[20..22].copy_from_slice(&height.to_be_bytes());
    buf[22..24].copy_from_slice(&pressure_u16.to_be_bytes());
    buf[24..28].copy_from_slice(&action_button.to_be_bytes());
    buf[28..32].copy_from_slice(&buttons.to_be_bytes());
    buf
}

/// Converts a normalized scroll delta in `[-1.0, 1.0]` to scrcpy 5.0.1's signed
/// 16-bit fixed-point encoding (inverse of `Binary.i16FixedPointToFloat`):
/// - `NaN` -> `0`
/// - `<= -1.0` -> `i16::MIN` (`-32768`, `-0x8000`; server decodes `-1.0f * 16.0f`)
/// - `>= +1.0` -> `i16::MAX` (`+32767`, `0x7fff`; server decodes `+1.0f * 16.0f`)
/// - intermediate values -> `round(clamped * 32768.0)` clamped to `i16::MIN..=i16::MAX`
pub fn float_to_i16_fixed_point(value: f32) -> i16 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(-1.0, 1.0);
    let scaled = (clamped * 32768.0f32).round() as i32;
    scaled.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Encodes `TYPE_INJECT_SCROLL_EVENT` (21 bytes) verified against scrcpy 5.0.1
/// `ControlMessageReader.parseInjectScrollEvent`:
/// - `[0]`      type = `3` (`CTRL_TYPE_INJECT_SCROLL_EVENT`)
/// - `[1..5]`   position.x (`i32 BE`)
/// - `[5..9]`   position.y (`i32 BE`)
/// - `[9..11]`  screen_width (`u16 BE`)
/// - `[11..13]` screen_height (`u16 BE`)
/// - `[13..15]` hscroll (`i16 BE` fixed-point in `[-1.0, 1.0]`; server multiplies by `16.0f`)
/// - `[15..17]` vscroll (`i16 BE` fixed-point in `[-1.0, 1.0]`; server multiplies by `16.0f`)
/// - `[17..21]` buttons (`i32 BE`)
pub fn encode_inject_scroll_event(
    x: i32,
    y: i32,
    screen_width: u16,
    screen_height: u16,
    hscroll: f32,
    vscroll: f32,
    buttons: i32,
) -> [u8; 21] {
    let mut buf = [0u8; 21];
    buf[0] = CTRL_TYPE_INJECT_SCROLL_EVENT;
    buf[1..5].copy_from_slice(&x.to_be_bytes());
    buf[5..9].copy_from_slice(&y.to_be_bytes());
    buf[9..11].copy_from_slice(&screen_width.to_be_bytes());
    buf[11..13].copy_from_slice(&screen_height.to_be_bytes());
    buf[13..15].copy_from_slice(&float_to_i16_fixed_point(hscroll).to_be_bytes());
    buf[15..17].copy_from_slice(&float_to_i16_fixed_point(vscroll).to_be_bytes());
    buf[17..21].copy_from_slice(&buttons.to_be_bytes());
    buf
}

/// Encodes `TYPE_INJECT_KEYCODE` (14 bytes) per scrcpy 5.0.1 `ControlMessageReader.parseInjectKeycode`:
/// `[type=0:u8][action:u8][keycode:i32 BE][repeat:i32 BE][metastate:i32 BE]`.
pub fn encode_inject_keycode(action: u8, keycode: u32, repeat: u32, metastate: u32) -> [u8; 14] {
    let mut buf = [0u8; 14];
    buf[0] = CTRL_TYPE_INJECT_KEYCODE;
    buf[1] = action;
    buf[2..6].copy_from_slice(&keycode.to_be_bytes());
    buf[6..10].copy_from_slice(&repeat.to_be_bytes());
    buf[10..14].copy_from_slice(&metastate.to_be_bytes());
    buf
}

/// Encodes `TYPE_INJECT_TEXT` (`1 + 4 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_inject_text(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(5 + bytes.len());
    buf.push(CTRL_TYPE_INJECT_TEXT);
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// Encodes `TYPE_SET_CLIPBOARD` (`1 + 8 + 1 + 4 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(14 + bytes.len());
    buf.push(CTRL_TYPE_SET_CLIPBOARD);
    buf.extend_from_slice(&sequence.to_be_bytes());
    buf.push(u8::from(paste));
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// Encodes `TYPE_GET_CLIPBOARD` (2 bytes) per scrcpy 5.0.1.
pub fn encode_get_clipboard(copy_key: u8) -> [u8; 2] {
    [CTRL_TYPE_GET_CLIPBOARD, copy_key]
}

/// Encodes `TYPE_BACK_OR_SCREEN_ON` (2 bytes) verified against scrcpy 5.0.1
/// `ControlMessageReader.parseBackOrScreenOnEvent`: `[type=4:u8][action:u8]`.
pub fn encode_back_or_screen_on(action: u8) -> [u8; 2] {
    [CTRL_TYPE_BACK_OR_SCREEN_ON, action]
}

/// Encodes `TYPE_SET_DISPLAY_POWER` (2 bytes) verified against scrcpy 5.0.1
/// `ControlMessageReader.parseSetDisplayPower`: `[type=10:u8][on:u8]` (`0` = off, `1` = on).
pub fn encode_set_display_power(on: bool) -> [u8; 2] {
    [CTRL_TYPE_SET_DISPLAY_POWER, u8::from(on)]
}

/// Builds the `(ACTION_DOWN, ACTION_UP)` scrcpy `TYPE_INJECT_KEYCODE` frame pair with explicit
/// Android `metastate` (e.g. `AMETA_NONE` or `AMETA_CTRL_LEFT_MASK = 0x3000`).
pub fn encode_keycode_pair_with_meta(keycode: u32, metastate: u32) -> ([u8; 14], [u8; 14]) {
    (
        encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, keycode, 0, metastate),
        encode_inject_keycode(AKEY_EVENT_ACTION_UP, keycode, 0, metastate),
    )
}

/// Builds the `(ACTION_DOWN, ACTION_UP)` scrcpy `TYPE_INJECT_KEYCODE` frame pair for
/// `Ctrl+<key>` shortcuts (`META_CTRL_ON | META_CTRL_LEFT_ON = 0x3000`).
pub fn encode_ctrl_keycode_pair(keycode: u32) -> ([u8; 14], [u8; 14]) {
    encode_keycode_pair_with_meta(keycode, AMETA_CTRL_LEFT_MASK)
}

/// Builds the `(ACTION_DOWN, ACTION_UP)` scrcpy `TYPE_INJECT_KEYCODE` frame pair for
/// idempotent Android wake (`KEYCODE_WAKEUP = 224`).
pub fn encode_wakeup_keycode_pair() -> ([u8; 14], [u8; 14]) {
    encode_keycode_pair_with_meta(ANDROID_KEYCODE_WAKEUP, AMETA_NONE)
}

/// Encodes `TYPE_START_APP` (`1 + 1 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_start_app(app_name: &str) -> Result<Vec<u8>, String> {
    let bytes = app_name.as_bytes();
    if bytes.len() > 255 {
        return Err("app name exceeds 255 bytes".to_string());
    }
    let mut buf = Vec::with_capacity(2 + bytes.len());
    buf.push(CTRL_TYPE_START_APP);
    buf.push(bytes.len() as u8);
    buf.extend_from_slice(bytes);
    Ok(buf)
}

/// Maps common key names (case-insensitive, optional `KEYCODE_` prefix) to
/// Android `KeyEvent.KEYCODE_*` integers. Returns `0` (`KEYCODE_UNKNOWN`) for
/// unrecognized keys so callers can fail closed.
pub fn map_key_to_android_keycode(key: &str) -> u32 {
    let normalized = key.trim().to_ascii_lowercase();
    let k = normalized.strip_prefix("keycode_").unwrap_or(&normalized);
    match k {
        "home" => ANDROID_KEYCODE_HOME,
        "back" => ANDROID_KEYCODE_BACK,
        "up" | "arrowup" | "arrow_up" | "dpad_up" => ANDROID_KEYCODE_DPAD_UP,
        "down" | "arrowdown" | "arrow_down" | "dpad_down" => ANDROID_KEYCODE_DPAD_DOWN,
        "left" | "arrowleft" | "arrow_left" | "dpad_left" => ANDROID_KEYCODE_DPAD_LEFT,
        "right" | "arrowright" | "arrow_right" | "dpad_right" => ANDROID_KEYCODE_DPAD_RIGHT,
        "center" | "dpad_center" => 23,
        "volumeup" | "volume_up" | "vol_up" => 24,
        "volumedown" | "volume_down" | "vol_down" => 25,
        "power" => ANDROID_KEYCODE_POWER,
        "tab" => ANDROID_KEYCODE_TAB,
        "space" => ANDROID_KEYCODE_SPACE,
        "enter" | "return" => ANDROID_KEYCODE_ENTER,
        "backspace" | "del" => ANDROID_KEYCODE_DEL,
        "menu" => 82,
        "search" => 84,
        "pageup" | "page_up" => 92,
        "pagedown" | "page_down" => 93,
        "escape" | "esc" => ANDROID_KEYCODE_ESCAPE,
        "delete" | "forward_del" | "forwarddelete" | "forward_delete" => {
            ANDROID_KEYCODE_FORWARD_DEL
        }
        "move_home" => 122,
        "end" | "move_end" => 123,
        "mute" | "volume_mute" | "volumemute" => 164,
        "recent" | "recents" | "recentapps" | "recent_apps" | "app_switch" | "appswitch"
        | "app_switcher" | "appswitcher" | "overview" | "multitask" => ANDROID_KEYCODE_APP_SWITCH,
        "sleep" => ANDROID_KEYCODE_SLEEP,
        "wake" | "wakeup" | "wake_up" => ANDROID_KEYCODE_WAKEUP,
        "cut" => ANDROID_KEYCODE_CUT,
        "copy" => ANDROID_KEYCODE_COPY,
        "paste" => ANDROID_KEYCODE_PASTE,
        other => other
            .parse::<u32>()
            .ok()
            .filter(|&c| c > 0 && c <= i32::MAX as u32)
            .unwrap_or(0),
    }
}

/// Maps a logical key or editing shortcut name to an [`AndroidKeyCombo`] (`keycode` + `metastate`).
///
/// Editing shortcuts (`select_all`, `copy`, `paste`, `cut`, `undo`, `ctrl_*`/`cmd_*`) map to
/// `Ctrl+A/C/V/X/Z` (`META_CTRL_ON | META_CTRL_LEFT_ON = 0x3000`) which work universally across
/// Android `EditText`, WebViews, and WeChat `MMEditText`. Explicit `KEYCODE_COPY`/`KEYCODE_PASTE`/
/// `KEYCODE_CUT` tokens preserve their raw keycodes (`278`/`279`/`277`) with `AMETA_NONE`.
pub fn map_key_to_android_key_combo(key: &str) -> Option<AndroidKeyCombo> {
    let normalized = key.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "keycode_cut" => return Some(AndroidKeyCombo::plain(ANDROID_KEYCODE_CUT)),
        "keycode_copy" => return Some(AndroidKeyCombo::plain(ANDROID_KEYCODE_COPY)),
        "keycode_paste" => return Some(AndroidKeyCombo::plain(ANDROID_KEYCODE_PASTE)),
        "select_all" | "selectall" | "ctrl_a" | "cmd_a" => {
            return Some(AndroidKeyCombo::with_ctrl(ANDROID_KEYCODE_A));
        }
        "copy" | "ctrl_c" | "cmd_c" => {
            return Some(AndroidKeyCombo::with_ctrl(ANDROID_KEYCODE_C));
        }
        "paste" | "ctrl_v" | "cmd_v" => {
            return Some(AndroidKeyCombo::with_ctrl(ANDROID_KEYCODE_V));
        }
        "cut" | "ctrl_x" | "cmd_x" => {
            return Some(AndroidKeyCombo::with_ctrl(ANDROID_KEYCODE_X));
        }
        "undo" | "ctrl_z" | "cmd_z" => {
            return Some(AndroidKeyCombo::with_ctrl(ANDROID_KEYCODE_Z));
        }
        _ => {}
    }
    let code = map_key_to_android_keycode(&normalized);
    if code == 0 {
        None
    } else {
        Some(AndroidKeyCombo::plain(code))
    }
}

/// Parses `dumpsys power` / `dumpsys display` output to determine whether the Android screen
/// is currently interactive/awake (`Some(true)`) or asleep/off/dozing/dreaming (`Some(false)`).
///
/// Supports both legacy Android 8.x (`mWakefulness=...`, `Display Power: state=ON|OFF`) and
/// Android 12+ / OEM ROMs (e.g. ColorOS `mWakefulness=Asleep` where `Display Power:` prints a
/// Java object reference, plus `dumpsys display` `mScreenState=ON|OFF|DOZE`).
///
/// Returns `None` when output is empty or unrecognized so callers fail safe instead of falsely
/// assuming the screen is asleep.
pub fn parse_android_screen_awake(output: &str) -> Option<bool> {
    let mut display_power_state: Option<bool> = None;
    let mut screen_state: Option<bool> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(val) = line.strip_prefix("mWakefulness=").or_else(|| {
            line.find("mWakefulness=")
                .map(|i| &line[i + "mWakefulness=".len()..])
        }) {
            let token = val
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .next()
                .unwrap_or("")
                .trim();
            if token.eq_ignore_ascii_case("awake") {
                return Some(true);
            }
            if token.eq_ignore_ascii_case("asleep")
                || token.eq_ignore_ascii_case("dozing")
                || token.eq_ignore_ascii_case("dreaming")
            {
                return Some(false);
            }
        }
        if display_power_state.is_none()
            && let Some(idx) = line.find("Display Power: state=")
        {
            let token = line[idx + "Display Power: state=".len()..]
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .next()
                .unwrap_or("")
                .trim();
            display_power_state = parse_android_display_state_token(token);
        }
        if screen_state.is_none()
            && let Some(idx) = line.find("mScreenState=")
        {
            let token = line[idx + "mScreenState=".len()..]
                .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                .next()
                .unwrap_or("")
                .trim();
            screen_state = parse_android_display_state_token(token);
        }
    }

    display_power_state.or(screen_state)
}

fn parse_android_display_state_token(token: &str) -> Option<bool> {
    if token.eq_ignore_ascii_case("on") || token.eq_ignore_ascii_case("vr") {
        Some(true)
    } else if token.eq_ignore_ascii_case("off")
        || token.eq_ignore_ascii_case("doze")
        || token.eq_ignore_ascii_case("doze_suspend")
        || token.eq_ignore_ascii_case("suspend")
    {
        Some(false)
    } else {
        None
    }
}

/// Parses `adb devices -l` output and distinguishes `device` (Ready) vs `unauthorized` vs `offline`.
pub fn parse_adb_devices_output(stdout: &str) -> Vec<ParsedAdbDevice> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(raw_state) = parts.next() else {
            continue;
        };
        let state = match raw_state {
            "device" => ConnectionState::Ready,
            "unauthorized" => ConnectionState::Unauthorized,
            "offline" => ConnectionState::Offline,
            _ => ConnectionState::Unavailable,
        };
        let mut model = serial.to_string();
        for tok in parts {
            if let Some(m) = tok.strip_prefix("model:") {
                model = m.replace('_', " ");
            }
        }
        devices.push(ParsedAdbDevice {
            serial: serial.to_string(),
            state,
            model,
            raw_state: raw_state.to_string(),
        });
    }
    devices
}

/// Parses `uiautomator dump` XML `<node ... />` elements into structured `UiNode`s.
pub fn parse_uiautomator_xml(xml: &str) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<node ") {
        rest = &rest[pos + 6..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let attrs = &rest[..end];
        rest = &rest[end + 1..];

        let id = extract_xml_attr(attrs, "resource-id").unwrap_or_default();
        let raw_text = extract_xml_attr(attrs, "text").unwrap_or_default();
        let content_desc = extract_xml_attr(attrs, "content-desc").unwrap_or_default();
        let text = if !raw_text.is_empty() {
            raw_text
        } else {
            content_desc
        };
        let class_name = extract_xml_attr(attrs, "class").unwrap_or_default();
        let clickable = extract_xml_attr(attrs, "clickable")
            .map(|v| v == "true")
            .unwrap_or(false);
        let bounds = extract_xml_attr(attrs, "bounds")
            .and_then(|b| parse_android_bounds(&b))
            .unwrap_or([0, 0, 0, 0]);

        if !id.is_empty() || !text.is_empty() || clickable {
            nodes.push(UiNode {
                id,
                text,
                class_name,
                bounds,
                clickable,
            });
        }
    }
    nodes
}

fn extract_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let tail = &attrs[start..];
    let end = tail.find('"')?;
    Some(tail[..end].to_string())
}

fn parse_android_bounds(raw: &str) -> Option<[i32; 4]> {
    // Format: "[x1,y1][x2,y2]"
    let trimmed = raw.strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = trimmed.split_once("][")?;
    let (x1, y1) = a.split_once(',')?;
    let (x2, y2) = b.split_once(',')?;
    Some([
        x1.parse().ok()?,
        y1.parse().ok()?,
        x2.parse().ok()?,
        y2.parse().ok()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_states_truthfully() {
        let sample = "\
List of devices attached
emulator-5554          device product:sdk_gphone64 model:Pixel_8_Pro transport_id:1
R5CW10ABCD             unauthorized usb:1-1 transport_id:2
192.168.1.20:5555      offline transport_id:3
";
        let parsed = parse_adb_devices_output(sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].state, ConnectionState::Ready);
        assert_eq!(parsed[0].model, "Pixel 8 Pro");
        assert_eq!(parsed[1].state, ConnectionState::Unauthorized);
        assert_eq!(parsed[2].state, ConnectionState::Offline);
    }

    #[test]
    fn parses_scrcpy_501_session_and_frame_headers() {
        // SessionMeta: flags=0x80000001, width=1080, height=2400
        let mut h = [0u8; 12];
        h[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        h[4..8].copy_from_slice(&1080u32.to_be_bytes());
        h[8..12].copy_from_slice(&2400u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&h),
            VideoHeaderPacket::SessionMeta {
                width: 1080,
                height: 2400,
                flags: 0x8000_0001
            }
        );

        // Config packet: PACKET_FLAG_CONFIG (1 << 62)
        let mut c = [0u8; 12];
        c[0..8].copy_from_slice(&PACKET_FLAG_CONFIG.to_be_bytes());
        c[8..12].copy_from_slice(&42u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&c),
            VideoHeaderPacket::FrameMeta {
                pts: 0,
                is_config: true,
                is_keyframe: false,
                payload_size: 42
            }
        );

        // Keyframe packet: PACKET_FLAG_KEY_FRAME (1 << 61) | pts=12345
        let mut k = [0u8; 12];
        k[0..8].copy_from_slice(&(PACKET_FLAG_KEY_FRAME | 12345).to_be_bytes());
        k[8..12].copy_from_slice(&5000u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&k),
            VideoHeaderPacket::FrameMeta {
                pts: 12345,
                is_config: false,
                is_keyframe: true,
                payload_size: 5000
            }
        );
    }

    #[test]
    fn encodes_scrcpy_501_control_packets() {
        let touch = encode_inject_touch(
            AMOTION_EVENT_ACTION_DOWN,
            POINTER_ID_GENERIC_FINGER,
            120,
            340,
            1080,
            2400,
            0xffff,
            0,
            0,
        );
        assert_eq!(touch.len(), 32);
        assert_eq!(touch[0], CTRL_TYPE_INJECT_TOUCH_EVENT);

        let key = encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, 3, 0, 0);
        assert_eq!(key.len(), 14);
        assert_eq!(key[0], CTRL_TYPE_INJECT_KEYCODE);

        let clip = encode_set_clipboard(7, true, "hello");
        assert_eq!(clip[0], CTRL_TYPE_SET_CLIPBOARD);
        assert_eq!(u64::from_be_bytes(clip[1..9].try_into().unwrap()), 7);
        assert_eq!(clip[9], 1);
        assert_eq!(u32::from_be_bytes(clip[10..14].try_into().unwrap()), 5);
        assert_eq!(&clip[14..], b"hello");

        let scroll = encode_inject_scroll_event(100, 200, 1080, 2400, 0.5, -1.0, 0);
        assert_eq!(scroll.len(), 21);
        assert_eq!(scroll[0], CTRL_TYPE_INJECT_SCROLL_EVENT);
        assert_eq!(i16::from_be_bytes([scroll[13], scroll[14]]), 0x4000);
        assert_eq!(i16::from_be_bytes([scroll[15], scroll[16]]), i16::MIN);
    }

    #[test]
    fn parses_uiautomator_xml_nodes() {
        let xml = concat!(
            r#"<hierarchy>"#,
            r#"<node index="0" text="Submit" content-desc="Submit Button" resource-id="com.demo:id/btn" class="android.widget.Button" clickable="true" bounds="[10,20][110,80]" />"#,
            r#"<node index="1" text="" content-desc="Search" resource-id="" class="android.widget.ImageView" clickable="true" bounds="[975,75][1065,165]" />"#,
            r#"<node index="2" text="" content-desc="Settings Icon" resource-id="" class="android.widget.ImageView" clickable="false" bounds="[0,0][50,50]" />"#,
            r#"</hierarchy>"#,
        );
        let nodes = parse_uiautomator_xml(xml);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].text, "Submit");
        assert_eq!(nodes[0].bounds, [10, 20, 110, 80]);
        assert!(nodes[0].clickable);
        // Empty `text` falls back to `content-desc` so icon buttons remain visible to AI.
        assert_eq!(nodes[1].text, "Search");
        assert!(nodes[1].clickable);
        assert_eq!(nodes[2].text, "Settings Icon");
        assert!(!nodes[2].clickable);
    }

    #[test]
    fn builds_scrcpy_501_server_args_with_keyframe_and_repeat_options() {
        let args = build_scrcpy_server_args(0x1234_abcd, 1280, 60);
        assert!(args.iter().any(|a| a == "5.0.1"));
        assert!(args.iter().any(|a| a == "scid=1234abcd"));
        assert!(args.iter().any(|a| a == "max_size=1280"));
        assert!(args.iter().any(|a| a == "max_fps=60"));
        assert!(args.iter().any(|a| a == "cleanup=false"));
        assert!(args.iter().any(|a| a.contains(SCRCPY_REMOTE_JAR_PATH)));
        assert!(
            args.iter().any(|a| {
                a == "video_codec_options=i-frame-interval:int=2,repeat-previous-frame-after:long=5000000"
            })
        );
    }

    #[test]
    fn parses_android_stream_defaults_clamps_touch_and_detects_oem_permission_denial() {
        assert_eq!(parse_android_max_fps(None), 60);
        assert_eq!(parse_android_max_fps(Some("bad")), 60);
        assert_eq!(parse_android_max_fps(Some("0")), 60);
        assert_eq!(parse_android_max_fps(Some("30")), 30);
        assert_eq!(parse_android_max_fps(Some("240")), 120);

        assert_eq!(parse_android_max_size(None), 1280);
        assert_eq!(parse_android_max_size(Some("0")), 0);
        assert_eq!(parse_android_max_size(Some("100")), 240);
        assert_eq!(parse_android_max_size(Some("1440")), 1440);
        assert_eq!(parse_android_max_size(Some("9999")), 4096);

        assert_eq!(clamp_touch_point(-5, 2000, 576, 1280), (0, 1279));
        assert_eq!(clamp_touch_point(576, 1280, 576, 1280), (575, 1279));
        assert_eq!(clamp_touch_point(288, 640, 576, 1280), (288, 640));

        // Portrait scaling: 576x1280 stream -> 1080x2400 physical
        assert_eq!(
            scale_stream_to_physical_point(288, 640, 576, 1280, 1080, 2400),
            (540, 1200)
        );
        // Rotated landscape stream (1280x576) with portrait cached physical dims (1080x2400)
        assert_eq!(
            scale_stream_to_physical_point(640, 288, 1280, 576, 1080, 2400),
            (1200, 540)
        );

        assert!(detect_scrcpy_inject_permission_denied(
            "java.lang.SecurityException: Injecting to another application requires INJECT_EVENTS permission"
        ));
        assert!(detect_scrcpy_inject_permission_denied(
            "Make sure you have enabled \"USB debugging (Security Settings)\" and then rebooted your device."
        ));
        assert!(!detect_scrcpy_inject_permission_denied(
            "[server] DEBUG: Display: using SurfaceControl API"
        ));

        // Scrcpy target dimensions + corner-radius & UI-tree coordinate-space scaling
        assert_eq!(
            compute_scrcpy_target_dimensions(1080, 2400, 1280),
            (576, 1280)
        );
        assert_eq!(
            compute_scrcpy_target_dimensions(1080, 2160, 1280),
            (640, 1280)
        );
        assert_eq!(
            compute_scrcpy_target_dimensions(1080, 2400, 0),
            (1080, 2400)
        );
        assert_eq!(
            compute_scrcpy_target_dimensions(2400, 1080, 1280),
            (1280, 576)
        );

        let scaled_radii = scale_corner_radii_for_stream([102.0; 4], 1080, 2400, 576, 1280);
        for r in scaled_radii {
            assert!(
                ((r / 576.0) - (102.0 / 1080.0)).abs() < 1e-5,
                "scaled corner radius ratio must match physical ratio exactly: got {r}"
            );
        }

        let nodes = vec![UiNode {
            id: "com.demo:id/center".into(),
            text: "Center".into(),
            class_name: "android.widget.Button".into(),
            bounds: [440, 1100, 640, 1300],
            clickable: true,
        }];
        let scaled_nodes = scale_ui_nodes_to_space(nodes, 1080, 2400, 576, 1280);
        let [x1, y1, x2, y2] = scaled_nodes[0].bounds;
        assert_eq!((x1 + x2) / 2, 288);
        assert_eq!((y1 + y2) / 2, 640);
    }

    #[test]
    fn encodes_scrcpy_501_wakeup_back_or_screen_on_and_set_display_power() {
        let (down, up) = encode_wakeup_keycode_pair();
        assert_eq!(down.len(), 14);
        assert_eq!(up.len(), 14);
        assert_eq!(down[0], CTRL_TYPE_INJECT_KEYCODE);
        assert_eq!(down[1], AKEY_EVENT_ACTION_DOWN);
        assert_eq!(
            u32::from_be_bytes(down[2..6].try_into().unwrap()),
            ANDROID_KEYCODE_WAKEUP
        );
        assert_eq!(up[0], CTRL_TYPE_INJECT_KEYCODE);
        assert_eq!(up[1], AKEY_EVENT_ACTION_UP);
        assert_eq!(
            u32::from_be_bytes(up[2..6].try_into().unwrap()),
            ANDROID_KEYCODE_WAKEUP
        );

        assert_eq!(
            encode_back_or_screen_on(AKEY_EVENT_ACTION_DOWN),
            [CTRL_TYPE_BACK_OR_SCREEN_ON, AKEY_EVENT_ACTION_DOWN]
        );
        assert_eq!(
            encode_back_or_screen_on(AKEY_EVENT_ACTION_UP),
            [CTRL_TYPE_BACK_OR_SCREEN_ON, AKEY_EVENT_ACTION_UP]
        );
        assert_eq!(
            encode_set_display_power(true),
            [CTRL_TYPE_SET_DISPLAY_POWER, 1]
        );
        assert_eq!(
            encode_set_display_power(false),
            [CTRL_TYPE_SET_DISPLAY_POWER, 0]
        );

        for alias in ["Wake", "WakeUp", "wake_up", "KEYCODE_WAKEUP", "224"] {
            assert_eq!(
                map_key_to_android_keycode(alias),
                ANDROID_KEYCODE_WAKEUP,
                "alias {alias} must map to KEYCODE_WAKEUP (224)"
            );
        }
    }

    #[test]
    fn parses_android_screen_awake_across_smartisan_android8_and_oppo_android12() {
        // Real Smartisan OE106 (Android 8.1, SDK 27) awake & asleep outputs
        let smartisan_awake = "\
Power Manager State:
  mDirty=0x0
  mWakefulness=Awake
  mWakefulnessChanging=false
Display Power: state=ON
";
        assert_eq!(parse_android_screen_awake(smartisan_awake), Some(true));

        let smartisan_asleep = "\
Power Manager State:
  mWakefulness=Asleep
  mWakefulnessChanging=false
Display Power: state=OFF
";
        assert_eq!(parse_android_screen_awake(smartisan_asleep), Some(false));

        // Real OPPO PDYM20 (Android 12, SDK 31, ColorOS V12.1): Display Power prints Java object ref
        let oppo_asleep = "\
Power Manager State:
  mWakefulness=Asleep
  mWakefulnessChanging=false
Display Power: com.android.server.power.PowerManagerService$1@32c9687
";
        assert_eq!(parse_android_screen_awake(oppo_asleep), Some(false));

        let oppo_awake = "\
Power Manager State:
  mWakefulness=Awake
Display Power: com.android.server.power.PowerManagerService$1@32c9687
";
        assert_eq!(parse_android_screen_awake(oppo_awake), Some(true));

        // Dozing & Dreaming states must be treated as asleep so mirror click wakes cleanly
        assert_eq!(
            parse_android_screen_awake("  mWakefulness=Dozing\n"),
            Some(false)
        );
        assert_eq!(
            parse_android_screen_awake("  mWakefulness=Dreaming\n"),
            Some(false)
        );

        // Fallback to Display Power: state=... and dumpsys display mScreenState=...
        assert_eq!(
            parse_android_screen_awake("Display Power: state=OFF\n"),
            Some(false)
        );
        assert_eq!(
            parse_android_screen_awake("Display Power: state=DOZE\n"),
            Some(false)
        );
        assert_eq!(
            parse_android_screen_awake("Display Power: state=ON\n"),
            Some(true)
        );
        assert_eq!(
            parse_android_screen_awake("  mScreenState=OFF\n"),
            Some(false)
        );
        assert_eq!(
            parse_android_screen_awake("  mScreenState=DOZE_SUSPEND\n"),
            Some(false)
        );
        assert_eq!(
            parse_android_screen_awake("  mScreenState=ON\n"),
            Some(true)
        );

        // Unrecognized / empty / mWakefulnessChanging-only output must return None (fail safe)
        assert_eq!(parse_android_screen_awake(""), None);
        assert_eq!(
            parse_android_screen_awake(
                "  mWakefulnessChanging=false\nDisplay Power: com.android.server.power.PowerManagerService$1@32c9687\n"
            ),
            None
        );
    }

    #[test]
    fn encodes_ctrl_shortcut_metastate_editing_keycodes_and_paste_false_clipboard() {
        assert_eq!(AMETA_CTRL_LEFT_MASK, 0x3000);

        for (name, expected_code) in [
            ("SelectAll", ANDROID_KEYCODE_A),
            ("select_all", ANDROID_KEYCODE_A),
            ("ctrl_a", ANDROID_KEYCODE_A),
            ("cmd_a", ANDROID_KEYCODE_A),
            ("Copy", ANDROID_KEYCODE_C),
            ("ctrl_c", ANDROID_KEYCODE_C),
            ("Paste", ANDROID_KEYCODE_V),
            ("ctrl_v", ANDROID_KEYCODE_V),
            ("Cut", ANDROID_KEYCODE_X),
            ("ctrl_x", ANDROID_KEYCODE_X),
            ("Undo", ANDROID_KEYCODE_Z),
            ("ctrl_z", ANDROID_KEYCODE_Z),
        ] {
            let combo = map_key_to_android_key_combo(name).expect("ctrl shortcut combo");
            assert_eq!(
                combo,
                AndroidKeyCombo {
                    keycode: expected_code,
                    metastate: 0x3000,
                },
                "shortcut {name} must map to Ctrl+{expected_code} with metastate 0x3000"
            );
            let (down, up) = encode_ctrl_keycode_pair(expected_code);
            assert_eq!(down[0], CTRL_TYPE_INJECT_KEYCODE);
            assert_eq!(down[1], AKEY_EVENT_ACTION_DOWN);
            assert_eq!(
                u32::from_be_bytes(down[2..6].try_into().unwrap()),
                expected_code
            );
            assert_eq!(u32::from_be_bytes(down[6..10].try_into().unwrap()), 0);
            assert_eq!(u32::from_be_bytes(down[10..14].try_into().unwrap()), 0x3000);
            assert_eq!(up[0], CTRL_TYPE_INJECT_KEYCODE);
            assert_eq!(up[1], AKEY_EVENT_ACTION_UP);
            assert_eq!(
                u32::from_be_bytes(up[2..6].try_into().unwrap()),
                expected_code
            );
            assert_eq!(u32::from_be_bytes(up[10..14].try_into().unwrap()), 0x3000);
        }

        // Raw editing, navigation, and clipboard keycodes (metastate = 0)
        for (name, expected_code) in [
            ("KEYCODE_PASTE", 279),
            ("KEYCODE_COPY", 278),
            ("KEYCODE_CUT", 277),
            ("Backspace", 67),
            ("Del", 67),
            ("Delete", 112),
            ("ForwardDelete", 112),
            ("Enter", 66),
            ("Return", 66),
            ("Tab", 61),
            ("Escape", 111),
            ("Esc", 111),
            ("Up", 19),
            ("Down", 20),
            ("Left", 21),
            ("Right", 22),
            ("Back", 4),
        ] {
            let combo = map_key_to_android_key_combo(name).expect("plain key combo");
            assert_eq!(
                combo,
                AndroidKeyCombo::plain(expected_code),
                "key {name} must map to plain keycode {expected_code}"
            );
        }

        // SET_CLIPBOARD(seq=42, paste=false, "你好世界") wire framing
        let clip_no_paste = encode_set_clipboard(42, false, "你好世界");
        assert_eq!(clip_no_paste[0], CTRL_TYPE_SET_CLIPBOARD);
        assert_eq!(
            u64::from_be_bytes(clip_no_paste[1..9].try_into().unwrap()),
            42
        );
        assert_eq!(clip_no_paste[9], 0, "paste flag must be 0 when paste=false");
        assert_eq!(
            u32::from_be_bytes(clip_no_paste[10..14].try_into().unwrap()),
            "你好世界".len() as u32
        );
        assert_eq!(&clip_no_paste[14..], "你好世界".as_bytes());
    }
}
