use crate::android_protocol::{
    AMETA_CTRL_LEFT_MASK, AMETA_NONE, AMOTION_EVENT_ACTION_DOWN, AMOTION_EVENT_ACTION_MOVE,
    AMOTION_EVENT_ACTION_UP, ANDROID_KEYCODE_BACK, ANDROID_KEYCODE_C, ANDROID_KEYCODE_COPY,
    ANDROID_KEYCODE_CTRL_LEFT, ANDROID_KEYCODE_CUT, ANDROID_KEYCODE_HOME, ANDROID_KEYCODE_PASTE,
    ANDROID_KEYCODE_POWER, ANDROID_KEYCODE_SLEEP, ANDROID_KEYCODE_TAP_HOLD_MS, ANDROID_KEYCODE_V,
    ANDROID_KEYCODE_WAKEUP, ANDROID_KEYCODE_X, ANDROID_OEM_PERMISSION_HINT, AndroidKeyCombo,
    DEV_MSG_TYPE_ACK_CLIPBOARD, DEV_MSG_TYPE_CLIPBOARD, DEV_MSG_TYPE_UHID_OUTPUT,
    DEVICE_NAME_FIELD_LENGTH, INJECT_TEXT_MAX_LENGTH, POINTER_ID_GENERIC_FINGER,
    SAFE_CLIPBOARD_TEXT_MAX_BYTES, SCRCPY_REMOTE_JAR_PATH, VideoHeaderPacket,
    build_scrcpy_server_args, clamp_touch_point, compute_scrcpy_target_dimensions,
    detect_scrcpy_inject_permission_denied, encode_get_clipboard, encode_keycode_pair_with_meta,
    map_key_to_android_key_combo, parse_adb_devices_output, parse_android_max_fps,
    parse_android_max_size, parse_android_screen_awake, parse_device_meta_name,
    parse_uiautomator_xml, parse_video_packet_header, scale_corner_radii_for_stream,
    scale_stream_to_physical_point, scale_ui_nodes_to_space,
};
/// Verified `scrcpy 5.0.1` binary control wire encoders (verified against
/// `/opt/homebrew/share/scrcpy/scrcpy-server` `ControlMessageReader` + `Binary`):
/// - `INJECT_KEYCODE` (type 0, 14B): `action:u8 (DOWN=0/UP=1)`, `keycode:i32 BE`,
///   `repeat:i32 BE`, `metastate:i32 BE`
/// - `INJECT_TEXT` (type 1, 5+N B): `len:u32 BE`, `utf8:[u8; len]` (printable ASCII <= 300B)
/// - `INJECT_TOUCH_EVENT` (type 2, 32B): `action:u8`, `pointer_id:i64 BE`, `x:i32 BE`, `y:i32 BE`,
///   `w:u16 BE`, `h:u16 BE`, `pressure:u16 BE`, `action_btn:i32 BE`, `buttons:i32 BE`
/// - `INJECT_SCROLL_EVENT` (type 3, 21B): `x:i32 BE`, `y:i32 BE`, `screen_w:u16 BE`,
///   `screen_h:u16 BE`, `hscroll:i16 BE` (`[-1.0, 1.0]` fp, server `* 16.0`),
///   `vscroll:i16 BE` (same), `buttons:i32 BE`
/// - `BACK_OR_SCREEN_ON` (type 4, 2B): `action:u8 (DOWN=0/UP=1)`
/// - `SET_CLIPBOARD` (type 9, 14+N B): `sequence:u64 BE` (non-zero requests ACK),
///   `paste:u8 (0|1)`, `text_len:u32 BE`, `utf8:[u8; text_len]`
/// - `SET_DISPLAY_POWER` (type 10, 2B): `on:u8 (0=off/1=on)`
pub use crate::android_protocol::{
    encode_back_or_screen_on, encode_ctrl_keycode_pair, encode_inject_keycode,
    encode_inject_scroll_event, encode_inject_text, encode_inject_touch, encode_set_clipboard,
    encode_set_display_power, encode_wakeup_keycode_pair, float_to_i16_fixed_point,
};
use async_trait::async_trait;
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker, Platform,
    RgbaFrame, StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, now_ms,
    validate_app_id,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Notify, RwLock, broadcast};
use tokio::time::{Duration, Instant, sleep, timeout};
use tracing::{debug, warn};
use uuid::Uuid;

const MAX_GOP_PACKETS: usize = 120;
const MAX_INITIAL_PACKET_BYTES: usize = 16 * 1024 * 1024;
const MAX_PORT_ALLOC_ATTEMPTS: usize = 64;
const MAX_FORWARD_BIND_RETRIES: usize = 3;
const SCRCPY_VIDEO_SOCKET_TIMEOUT_MS: u64 = 15_000;
const SCRCPY_VIDEO_POLL_INTERVAL_MS: u64 = 100;
const SCRCPY_POST_ACTION_SETTLE_MS: u64 = 400;
const SCRCPY_FRESH_FRAME_WAIT_MS: u64 = 1_500;
const SCRCPY_BEFORE_MAX_AGE_MS: u64 = 1_500;
const CONTROL_WRITE_TIMEOUT_MS: u64 = 2_500;
const CLIPBOARD_ACK_TIMEOUT_MS: u64 = 1_500;
/// Brief settle window (ms) between `ACK_CLIPBOARD` and `Ctrl+V` paste injection, eliminating
/// the `scrcpy-server 5.0.1` 0ms `setClipboard` -> `KEYCODE_PASTE` race on WeChat `MMEditText`
/// and OEM ROMs (ColorOS/MIUI/OriginOS).
const ANDROID_CLIPBOARD_PASTE_SETTLE_MS: u64 = 40;
const ANDROID_DISPLAY_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const ANDROID_POWER_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const ANDROID_POWER_CACHE_TTL: Duration = Duration::from_millis(2_500);
const ANDROID_STREAM_QUIET_THRESHOLD_MS: u64 = 1_500;
const ANDROID_WAKE_COOLDOWN: Duration = Duration::from_millis(750);
const ANDROID_POST_WAKE_ACTION_DELAY: Duration = Duration::from_millis(250);
const ANDROID_DISMISS_KEYGUARD_TIMEOUT: Duration = Duration::from_millis(1_500);
const ANDROID_MAX_CORNER_RADIUS_PX: f32 = 400.0;
const ANDROID_MAX_CORNER_RADIUS_DIM_RATIO: f32 = 0.45;
const ANDROID_OEM_PROP_PREFIX: &str = "__MGO_PROP__";

/// Constant POSIX shell command (zero shell interpolation; serial passed via `-s <serial>`)
/// that extracts Android wakefulness / display power state in a single bounded ADB round-trip.
/// Verified on Smartisan OE106 (Android 8.1, SDK 27) and OPPO PDYM20 (Android 12, ColorOS V12.1).
const ANDROID_POWER_PROBE_SHELL_CMD: &str = concat!(
    "dumpsys power 2>/dev/null | grep -E 'mWakefulness=|Display Power: state=' ",
    "|| dumpsys display 2>/dev/null | grep -E 'mScreenState=|Display Power: state='"
);

/// Constant POSIX shell command (zero shell interpolation) that invokes Android's official
/// `wm dismiss-keyguard` ONLY when `KeyguardServiceDelegate` explicitly reports `secure=false`
/// (swipe-only non-secure lockscreen). Never attempts to bypass secure PIN/pattern/password/biometric locks.
const ANDROID_DISMISS_NON_SECURE_KEYGUARD_SHELL_CMD: &str = "if dumpsys window policy 2>/dev/null | grep -qE '^[[:space:]]*secure=false$'; then wm dismiss-keyguard >/dev/null 2>&1; fi";

#[derive(Debug, Clone, Copy)]
struct AndroidPowerState {
    awake: bool,
    last_checked: Instant,
    last_wake_sent: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerCheckDecision {
    /// Known awake (within TTL, wake cooldown, or live frames flowing): 0ms overhead.
    AssumeAwake,
    /// Known asleep (within TTL): emit `KEYCODE_WAKEUP` immediately without another probe.
    KnownAsleep,
    /// Stale cache or quiet video stream: run one bounded `dumpsys power` check.
    ProbeRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeOutcome {
    AlreadyAwake,
    WokeNow,
}

fn decide_power_check(
    cached: Option<AndroidPowerState>,
    has_stream: bool,
    stream_is_quiet: bool,
    now: Instant,
) -> PowerCheckDecision {
    if let Some(st) = cached {
        if st
            .last_wake_sent
            .is_some_and(|w| now.saturating_duration_since(w) < ANDROID_WAKE_COOLDOWN)
        {
            return PowerCheckDecision::AssumeAwake;
        }
        let fresh = now.saturating_duration_since(st.last_checked) < ANDROID_POWER_CACHE_TTL;
        if !st.awake {
            return if fresh {
                PowerCheckDecision::KnownAsleep
            } else {
                PowerCheckDecision::ProbeRequired
            };
        }
        if fresh {
            return PowerCheckDecision::AssumeAwake;
        }
        if has_stream && !stream_is_quiet {
            return PowerCheckDecision::AssumeAwake;
        }
        return PowerCheckDecision::ProbeRequired;
    }

    if has_stream && stream_is_quiet {
        PowerCheckDecision::ProbeRequired
    } else {
        PowerCheckDecision::AssumeAwake
    }
}

/// Explicit OEM corner-radius properties checked before the split top/bottom pair.
/// Only explicit rounded-corner radius properties are allowed (never notch/cutout properties).
const ANDROID_OEM_CORNER_RADIUS_PROPS_BEFORE_SPLIT: &[&str] = &[
    // OPPO / OnePlus / Realme (ColorOS / OxygenOS): 4-value [tl, tr, br, bl], 2-value [top, bottom], or 1-value
    "ro.oplus.display.rc.size",
    // Legacy OPPO
    "ro.oppo.screen.round",
    // Generic / AOSP OEM overlay
    "persist.sys.display.rounded_corner_radius",
];

/// Split top/bottom vendor corner-radius property pair.
const ANDROID_OEM_CORNER_RADIUS_TOP_PROP: &str = "ro.vendor.display.rounded_corner_radius_top";
const ANDROID_OEM_CORNER_RADIUS_BOTTOM_PROP: &str =
    "ro.vendor.display.rounded_corner_radius_bottom";

/// Explicit OEM corner-radius properties checked after the split top/bottom pair.
const ANDROID_OEM_CORNER_RADIUS_PROPS_AFTER_SPLIT: &[&str] = &[
    "ro.vendor.display.rounded_corner_radius",
    "ro.miui.rounded_corner_radius",
    "ro.vivo.display.round_corner_radius",
    "ro.vivo.screen.round_corner_radius",
    "hw.display.roundcorner",
];

/// Single fast POSIX shell probe executed under [`ANDROID_DISPLAY_PROBE_TIMEOUT`]:
/// runs `dumpsys window displays` and appends any non-empty explicit OEM corner-radius
/// plus device identity (`ro.product.brand`, `ro.product.manufacturer`, `ro.build.version.release`)
/// `getprop` keys in one ADB round-trip while preserving `dumpsys` exit status.
const ANDROID_DISPLAY_PROBE_SHELL_CMD: &str = concat!(
    "dumpsys window displays; rc=$?; ",
    "for k in ",
    "ro.oplus.display.rc.size ",
    "ro.oppo.screen.round ",
    "persist.sys.display.rounded_corner_radius ",
    "ro.vendor.display.rounded_corner_radius_top ",
    "ro.vendor.display.rounded_corner_radius_bottom ",
    "ro.vendor.display.rounded_corner_radius ",
    "ro.miui.rounded_corner_radius ",
    "ro.vivo.display.round_corner_radius ",
    "ro.vivo.screen.round_corner_radius ",
    "hw.display.roundcorner ",
    "ro.product.brand ",
    "ro.product.manufacturer ",
    "ro.build.version.release",
    "; do v=$(getprop \"$k\"); if [ -n \"$v\" ]; then echo \"__MGO_PROP__$k=$v\"; fi; done; ",
    "exit $rc"
);

/// Parsed display & device identity metadata from a single bounded `dumpsys window displays` + `getprop` probe.
#[derive(Debug, Clone, PartialEq)]
struct AndroidDisplayMeta {
    width: Option<u32>,
    height: Option<u32>,
    corner_radii_px: [f32; 4],
    brand: Option<String>,
    manufacturer: Option<String>,
    os_version: Option<String>,
}

/// Cached, zero-blocking live Android readiness snapshot published by [`AndroidBackend::discover`]
/// and updated immediately on live `INJECT_EVENTS` denials so `GET /api/v2/readiness` stays <1ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidProbeSnapshot {
    pub serial: String,
    pub model: String,
    pub brand: Option<String>,
    pub manufacturer: Option<String>,
    pub os_version: Option<String>,
    pub state: ConnectionState,
    pub raw_state: String,
    pub has_scrcpy_jar: bool,
    pub inject_events_denied: bool,
    pub awake: Option<bool>,
    pub stream_active: bool,
    pub updated_at_ms: u64,
}

static ANDROID_PROBE_CACHE: OnceLock<std::sync::RwLock<HashMap<String, AndroidProbeSnapshot>>> =
    OnceLock::new();

fn android_probe_cache() -> &'static std::sync::RwLock<HashMap<String, AndroidProbeSnapshot>> {
    ANDROID_PROBE_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()))
}

/// Returns the latest cached live probe snapshot for an Android serial (O(1), non-blocking).
pub fn cached_android_probe(serial: &str) -> Option<AndroidProbeSnapshot> {
    let key = serial.strip_prefix("android:").unwrap_or(serial);
    android_probe_cache()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(key)
        .cloned()
}

/// Records or updates a cached Android probe snapshot (used by [`AndroidBackend`] and tests).
pub fn record_android_probe_snapshot(snapshot: AndroidProbeSnapshot) {
    let key = snapshot
        .serial
        .strip_prefix("android:")
        .unwrap_or(&snapshot.serial)
        .to_string();
    android_probe_cache()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, snapshot);
}

/// Evicts disconnected serials from the cached Android probe snapshot table.
pub fn evict_android_probe_snapshots<'a>(serials: impl IntoIterator<Item = &'a str>) {
    let mut cache = android_probe_cache()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    for serial in serials {
        let key = serial.strip_prefix("android:").unwrap_or(serial);
        cache.remove(key);
    }
}

fn mark_android_probe_inject_denied(serial: &str) {
    let key = serial.strip_prefix("android:").unwrap_or(serial);
    if let Some(entry) = android_probe_cache()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .get_mut(key)
    {
        entry.inject_events_denied = true;
        entry.updated_at_ms = now_ms();
    }
}

fn parse_android_identity_props(
    probe_output: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut brand = None;
    let mut manufacturer = None;
    let mut os_version = None;
    for raw_line in probe_output.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix(ANDROID_OEM_PROP_PREFIX) else {
            continue;
        };
        let Some((k, v)) = rest.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "ro.product.brand" => brand = Some(val.to_string()),
            "ro.product.manufacturer" => manufacturer = Some(val.to_string()),
            "ro.build.version.release" => os_version = Some(val.to_string()),
            _ => {}
        }
    }
    (brand, manufacturer, os_version)
}

fn max_sane_corner_radius_px(dims: Option<(u32, u32)>) -> f32 {
    match dims {
        Some((w, h)) if w > 0 && h > 0 => {
            let dim_cap = (w.min(h) as f32) * ANDROID_MAX_CORNER_RADIUS_DIM_RATIO;
            ANDROID_MAX_CORNER_RADIUS_PX.min(dim_cap)
        }
        _ => ANDROID_MAX_CORNER_RADIUS_PX,
    }
}

fn is_known_oem_corner_prop(key: &str) -> bool {
    ANDROID_OEM_CORNER_RADIUS_PROPS_BEFORE_SPLIT.contains(&key)
        || ANDROID_OEM_CORNER_RADIUS_PROPS_AFTER_SPLIT.contains(&key)
        || key == ANDROID_OEM_CORNER_RADIUS_TOP_PROP
        || key == ANDROID_OEM_CORNER_RADIUS_BOTTOM_PROP
}

fn parse_aosp_rounded_corners_px(
    dumpsys_output: &str,
    dims: Option<(u32, u32)>,
) -> Option<[f32; 4]> {
    let start = dumpsys_output
        .find("mRoundedCorners=RoundedCorners{[")
        .map(|i| i + "mRoundedCorners=RoundedCorners{[".len())
        .or_else(|| {
            dumpsys_output
                .find("RoundedCorners{[")
                .map(|i| i + "RoundedCorners{[".len())
        })?;

    let tail = &dumpsys_output[start..];
    let block = tail
        .split("]}")
        .next()
        .or_else(|| tail.split(']').next())
        .unwrap_or(tail);

    let max_px = max_sane_corner_radius_px(dims);
    let mut radii = [0.0_f32; 4];
    for entry in block.split("RoundedCorner{").skip(1) {
        let segment = entry.split('}').next().unwrap_or(entry);
        let Some(pos_start) = segment.find("position=").map(|i| i + "position=".len()) else {
            continue;
        };
        let pos_token = segment[pos_start..]
            .split([',', ' ', '\t', '\r', '\n'])
            .next()
            .unwrap_or("")
            .trim();
        let idx = if pos_token.eq_ignore_ascii_case("TopLeft") {
            0
        } else if pos_token.eq_ignore_ascii_case("TopRight") {
            1
        } else if pos_token.eq_ignore_ascii_case("BottomRight") {
            2
        } else if pos_token.eq_ignore_ascii_case("BottomLeft") {
            3
        } else {
            continue;
        };

        let Some(rad_start) = segment.find("radius=").map(|i| i + "radius=".len()) else {
            continue;
        };
        let rad_token = segment[rad_start..]
            .split([',', ' ', '\t', '\r', '\n', '}'])
            .next()
            .unwrap_or("")
            .trim();
        if rad_token.starts_with('-') {
            return None;
        }
        let val = rad_token.parse::<f32>().ok()?;
        if !val.is_finite() || val < 0.0 || val > max_px {
            return None;
        }
        radii[idx] = val;
    }

    if radii.iter().any(|r| *r > 0.0) {
        Some(radii)
    } else {
        None
    }
}

fn parse_sane_corner_number(tok: &str, max_px: f32) -> Option<f32> {
    let tok = tok.trim();
    if tok.is_empty() || tok.starts_with('-') {
        return None;
    }
    let val = tok.parse::<f32>().ok()?;
    if val.is_finite() && val >= 0.0 && val <= max_px {
        Some(val)
    } else {
        None
    }
}

/// Parses an OEM corner-radius property value into `[top_left, top_right, bottom_right, bottom_left]`
/// in physical pixels.
///
/// Accepts 1 (`"96"` -> `[96; 4]`), 2 (`"96,112"` -> `[96, 96, 112, 112]`), or 4 clockwise
/// (`"102,102,102,102"` -> `[tl, tr, br, bl]`) finite non-negative numbers within sanity bounds,
/// requiring at least one positive corner radius. Rejects malformed, negative, NaN/infinite,
/// out-of-range, or wrong-arity values.
fn parse_oem_corner_radius_value(raw: &str, dims: Option<(u32, u32)>) -> Option<[f32; 4]> {
    let trimmed = raw.trim();
    let inner = if let Some(stripped) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
    {
        stripped.trim()
    } else {
        trimmed
    };
    if inner.is_empty() {
        return None;
    }

    let max_px = max_sane_corner_radius_px(dims);
    let parts: Vec<&str> = inner.split(',').collect();
    let radii = match parts.as_slice() {
        [single] => {
            let r = parse_sane_corner_number(single, max_px)?;
            [r, r, r, r]
        }
        [top, bottom] => {
            let t = parse_sane_corner_number(top, max_px)?;
            let b = parse_sane_corner_number(bottom, max_px)?;
            [t, t, b, b]
        }
        [tl, tr, br, bl] => [
            parse_sane_corner_number(tl, max_px)?,
            parse_sane_corner_number(tr, max_px)?,
            parse_sane_corner_number(br, max_px)?,
            parse_sane_corner_number(bl, max_px)?,
        ],
        _ => return None,
    };

    if radii.iter().any(|r| *r > 0.0) {
        Some(radii)
    } else {
        None
    }
}

fn parse_oem_top_bottom_corner_radii(
    top_raw: Option<&str>,
    bottom_raw: Option<&str>,
    dims: Option<(u32, u32)>,
) -> Option<[f32; 4]> {
    if top_raw.is_none() && bottom_raw.is_none() {
        return None;
    }
    let max_px = max_sane_corner_radius_px(dims);
    let top = match top_raw {
        Some(raw) => parse_sane_corner_number(raw, max_px)?,
        None => 0.0,
    };
    let bottom = match bottom_raw {
        Some(raw) => parse_sane_corner_number(raw, max_px)?,
        None => 0.0,
    };
    if top > 0.0 || bottom > 0.0 {
        Some([top, top, bottom, bottom])
    } else {
        None
    }
}

fn extract_oem_corner_props(output: &str) -> HashMap<&str, &str> {
    let mut props = HashMap::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        let parsed = if let Some(rest) = line.strip_prefix(ANDROID_OEM_PROP_PREFIX) {
            rest.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
        } else if let Some(rest) = line.strip_prefix('[') {
            rest.split_once("]: [")
                .and_then(|(k, v)| v.strip_suffix(']').map(|val| (k.trim(), val.trim())))
        } else {
            None
        };
        if let Some((key, val)) = parsed
            && !val.is_empty()
            && is_known_oem_corner_prop(key)
        {
            props.insert(key, val);
        }
    }
    props
}

fn parse_oem_corner_radii_from_output_px(
    probe_output: &str,
    dims: Option<(u32, u32)>,
) -> Option<[f32; 4]> {
    let props = extract_oem_corner_props(probe_output);
    if props.is_empty() {
        return None;
    }

    for key in ANDROID_OEM_CORNER_RADIUS_PROPS_BEFORE_SPLIT {
        if let Some(val) = props.get(key)
            && let Some(radii) = parse_oem_corner_radius_value(val, dims)
        {
            return Some(radii);
        }
    }

    if let Some(radii) = parse_oem_top_bottom_corner_radii(
        props.get(ANDROID_OEM_CORNER_RADIUS_TOP_PROP).copied(),
        props.get(ANDROID_OEM_CORNER_RADIUS_BOTTOM_PROP).copied(),
        dims,
    ) {
        return Some(radii);
    }

    for key in ANDROID_OEM_CORNER_RADIUS_PROPS_AFTER_SPLIT {
        if let Some(val) = props.get(key)
            && let Some(radii) = parse_oem_corner_radius_value(val, dims)
        {
            return Some(radii);
        }
    }

    None
}

fn parse_android_display_corner_radii_with_dims_px(
    probe_output: &str,
    dims: Option<(u32, u32)>,
) -> [f32; 4] {
    // Priority 1: Standard AOSP Android 12+ `mRoundedCorners` with at least one positive corner.
    if let Some(radii) = parse_aosp_rounded_corners_px(probe_output, dims) {
        return radii;
    }
    // Priority 2: Explicit OEM corner-radius system properties (e.g., OPPO ColorOS `ro.oplus.display.rc.size`).
    if let Some(radii) = parse_oem_corner_radii_from_output_px(probe_output, dims) {
        return radii;
    }
    // Priority 3: Zero-clipping fallback.
    [0.0, 0.0, 0.0, 0.0]
}

/// Parses exact hardware display corner radii `[top_left, top_right, bottom_right, bottom_left]`
/// in physical pixels from combined `dumpsys window displays` + OEM `getprop` probe output.
///
/// Resolution priority & zero-clipping rule:
/// 1. Standard AOSP Android 12+ `mRoundedCorners=RoundedCorners{[...]}` when at least one
///    corner radius is positive and within sanity bounds (`<= 400.0` px and `<= min(w, h) * 0.45`).
/// 2. Explicit OEM corner-radius `getprop` properties (e.g. OPPO/OnePlus/Realme
///    `ro.oplus.display.rc.size=102,102,102,102`) when AOSP reports all zeros or omits
///    `mRoundedCorners`.
/// 3. `[0.0, 0.0, 0.0, 0.0]` when neither source exposes a positive finite radius (e.g.
///    Smartisan OE106 / flat displays) so edge status-bar icons are NEVER clipped.
pub fn parse_android_display_corner_radii_px(dumpsys_output: &str) -> [f32; 4] {
    let dims = parse_android_display_dimensions_px(dumpsys_output);
    parse_android_display_corner_radii_with_dims_px(dumpsys_output, dims)
}

/// Parses primary display pixel dimensions `(width, height)` from `dumpsys window displays`
/// (`cur=WxH` preferred, falling back to `init=WxH`).
pub fn parse_android_display_dimensions_px(dumpsys_output: &str) -> Option<(u32, u32)> {
    for key in ["cur=", "init="] {
        if let Some(idx) = dumpsys_output.find(key) {
            let token = dumpsys_output[idx + key.len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if let Some((w_s, h_s)) = token.split_once('x')
                && let (Ok(w), Ok(h)) = (w_s.parse::<u32>(), h_s.parse::<u32>())
                && w > 0
                && h > 0
            {
                return Some((w, h));
            }
        }
    }
    None
}

/// Nearest-neighbor downscales an `RgbaFrame` into `(target_w, target_h)` (matching orientation)
/// so pre-stream `adb screencap` observations share the exact same canonical coordinate space as
/// active scrcpy H.264 streams, `ui_tree()`, `discover()`, and `Action::Tap`/`Swipe`.
fn resize_rgba_frame(frame: RgbaFrame, target_w: u32, target_h: u32) -> RgbaFrame {
    if target_w == 0 || target_h == 0 || frame.width == 0 || frame.height == 0 {
        return frame;
    }
    let (dst_w, dst_h) = if (frame.width > frame.height) != (target_w > target_h) {
        (target_h, target_w)
    } else {
        (target_w, target_h)
    };
    if frame.width == dst_w && frame.height == dst_h {
        return frame;
    }
    let expected_src = (frame.width as usize)
        .saturating_mul(frame.height as usize)
        .saturating_mul(4);
    let expected_dst = (dst_w as usize)
        .saturating_mul(dst_h as usize)
        .saturating_mul(4);
    if frame.rgba.len() < expected_src || expected_dst == 0 {
        return frame;
    }
    let mut out = vec![0u8; expected_dst];
    let sw = frame.width as usize;
    let sh = frame.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    for dy in 0..dh {
        let sy = ((dy * sh) / dh).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = dy * dw * 4;
        for dx in 0..dw {
            let sx = ((dx * sw) / dw).min(sw - 1);
            let s_off = src_row + sx * 4;
            let d_off = dst_row + dx * 4;
            out[d_off..d_off + 4].copy_from_slice(&frame.rgba[s_off..s_off + 4]);
        }
    }
    RgbaFrame {
        width: dst_w,
        height: dst_h,
        captured_at_ms: frame.captured_at_ms,
        rgba: out,
    }
}

/// Returns `true` iff `text` is safe for scrcpy 5.0.1 `TYPE_INJECT_TEXT`:
/// non-empty, `<= 300` bytes (`INJECT_TEXT_MAX_LENGTH`), and printable ASCII
/// (`0x20..=0x7e`; excludes `\n`, `\r`, `\t`, control chars, and non-ASCII UTF-8
/// which must route through `TYPE_SET_CLIPBOARD`).
fn is_scrcpy_injectable_ascii(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= INJECT_TEXT_MAX_LENGTH
        && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// Returns `true` when scrcpy text injection should use `SET_CLIPBOARD(paste=false)` + ACK +
/// settle + `Ctrl+V` instead of `TYPE_INJECT_TEXT`:
/// - Non-ASCII (Chinese/Unicode/Emoji), multiline/control (`\n`, `\r`, `\t`), or `> 300B`.
/// - Multi-character non-digit ASCII strings (`> 1` char, not all ASCII digits) so Chinese soft
///   IMEs never intercept ASCII words/URLs as Pinyin preedit.
/// - Single printable ASCII chars (`"a"`, `"5"`, `"@"`) and all-ASCII-digit strings (`"0".."9"`,
///   `"123456"`) stay on direct `TYPE_INJECT_TEXT` so lockscreen PIN pads and numeric OTP fields
///   work without clipboard access.
pub(crate) fn should_use_scrcpy_clipboard_paste(text: &str) -> bool {
    if !is_scrcpy_injectable_ascii(text) {
        return true;
    }
    if text.len() == 1 {
        return false;
    }
    !text.bytes().all(|b| b.is_ascii_digit())
}

/// Encodes printable ASCII text for fallback `adb shell input text <arg>` when no
/// scrcpy control stream is connected.
///
/// Fails closed for:
/// - empty text or payloads exceeding `SAFE_CLIPBOARD_TEXT_MAX_BYTES` (`InvalidInput`)
/// - non-ASCII / Unicode / Emoji, control characters (`\n`, `\r`, `\t`), `> 300B`,
///   or literal `%s` which Android's `input text` rewrites to space (`Unavailable`)
///
/// Escapes spaces as `%s` and wraps in POSIX single quotes (escaping `'` as `'\''`)
/// so Android `/system/bin/sh` performs zero command/variable/glob expansion.
fn encode_adb_shell_input_text(text: &str) -> Result<String, BackendError> {
    if text.is_empty() {
        return Err(BackendError::InvalidInput("text must not be empty".into()));
    }
    if text.len() > SAFE_CLIPBOARD_TEXT_MAX_BYTES {
        return Err(BackendError::InvalidInput(format!(
            "text exceeds maximum safe payload of {SAFE_CLIPBOARD_TEXT_MAX_BYTES} bytes"
        )));
    }
    if !is_scrcpy_injectable_ascii(text) || text.contains("%s") {
        return Err(BackendError::Unavailable(
            "non-ASCII, multiline, `%s`, or >300B text requires an active scrcpy control stream; start the Android stream first"
                .into(),
        ));
    }
    let mut quoted = String::with_capacity(text.len() + 8);
    quoted.push('\'');
    for ch in text.chars() {
        match ch {
            ' ' => quoted.push_str("%s"),
            '\'' => quoted.push_str("'\\''"),
            other => quoted.push(other),
        }
    }
    quoted.push('\'');
    Ok(quoted)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let bin = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    std::env::var_os("PATH").and_then(|pv| {
        std::env::split_paths(&pv)
            .map(|d| d.join(&bin))
            .find(|p| p.is_file())
    })
}

fn find_first_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

/// Builds deterministic candidate paths for `adb.exe` on Windows hosts.
pub fn windows_adb_candidate_paths(
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
    android_home: Option<&str>,
    android_sdk_root: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for sdk in [android_home, android_sdk_root].into_iter().flatten() {
        if !sdk.trim().is_empty() {
            out.push(PathBuf::from(sdk).join("platform-tools").join("adb.exe"));
        }
    }
    if let Some(lad) = local_app_data
        && !lad.trim().is_empty()
    {
        out.push(
            PathBuf::from(lad)
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe"),
        );
    }
    if let Some(up) = user_profile
        && !up.trim().is_empty()
    {
        out.push(
            PathBuf::from(up)
                .join("AppData")
                .join("Local")
                .join("Android")
                .join("Sdk")
                .join("platform-tools")
                .join("adb.exe"),
        );
        out.push(
            PathBuf::from(up)
                .join("scoop")
                .join("shims")
                .join("adb.exe"),
        );
    }
    out.push(PathBuf::from(r"C:\platform-tools\adb.exe"));
    out
}

/// Builds deterministic candidate paths for `scrcpy-server` on Windows hosts.
pub fn windows_scrcpy_server_candidate_paths(
    scrcpy_exe_dir: Option<&Path>,
    adb_exe_dir: Option<&Path>,
    user_profile: Option<&str>,
    program_files: Option<&str>,
    program_data: Option<&str>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = scrcpy_exe_dir {
        out.push(dir.join("scrcpy-server"));
        out.push(dir.join("scrcpy-server.jar"));
    }
    if let Some(dir) = adb_exe_dir {
        out.push(dir.join("scrcpy-server"));
        out.push(dir.join("scrcpy-server.jar"));
    }
    if let Some(up) = user_profile
        && !up.trim().is_empty()
    {
        out.push(
            PathBuf::from(up)
                .join("scoop")
                .join("apps")
                .join("scrcpy")
                .join("current")
                .join("scrcpy-server"),
        );
    }
    if let Some(pf) = program_files
        && !pf.trim().is_empty()
    {
        out.push(PathBuf::from(pf).join("scrcpy").join("scrcpy-server"));
    }
    if let Some(pd) = program_data
        && !pd.trim().is_empty()
    {
        out.push(
            PathBuf::from(pd)
                .join("chocolatey")
                .join("lib")
                .join("scrcpy")
                .join("tools")
                .join("scrcpy-server"),
        );
    }
    out
}

pub fn discover_adb_binary() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("ADB_BIN") {
        let p = PathBuf::from(v);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(p) = find_in_path("adb") {
        return Some(p);
    }
    #[cfg(target_os = "windows")]
    {
        let candidates = windows_adb_candidate_paths(
            std::env::var("LOCALAPPDATA").ok().as_deref(),
            std::env::var("USERPROFILE").ok().as_deref(),
            std::env::var("ANDROID_HOME").ok().as_deref(),
            std::env::var("ANDROID_SDK_ROOT").ok().as_deref(),
        );
        find_first_existing(&candidates)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut candidates = Vec::new();
        for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
            if let Ok(sdk) = std::env::var(env_key) {
                candidates.push(PathBuf::from(sdk).join("platform-tools/adb"));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(home);
            candidates.push(h.join("Library/Android/sdk/platform-tools/adb"));
            candidates.push(h.join("Android/Sdk/platform-tools/adb"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/adb"));
        candidates.push(PathBuf::from("/usr/local/bin/adb"));
        candidates.push(PathBuf::from("/usr/bin/adb"));
        find_first_existing(&candidates)
    }
}

pub fn discover_scrcpy_server_jar() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("MGO_SCRCPY_SERVER") {
        let p = PathBuf::from(v);
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let scrcpy_bin = find_in_path("scrcpy");
        let adb_bin = discover_adb_binary();
        let candidates = windows_scrcpy_server_candidate_paths(
            scrcpy_bin.as_deref().and_then(Path::parent),
            adb_bin.as_deref().and_then(Path::parent),
            std::env::var("USERPROFILE").ok().as_deref(),
            std::env::var("ProgramFiles").ok().as_deref(),
            std::env::var("ProgramData").ok().as_deref(),
        );
        find_first_existing(&candidates)
    }
    #[cfg(not(target_os = "windows"))]
    {
        find_first_existing(&[
            PathBuf::from("/opt/homebrew/share/scrcpy/scrcpy-server"),
            PathBuf::from("/usr/local/share/scrcpy/scrcpy-server"),
            PathBuf::from("/usr/share/scrcpy/scrcpy-server"),
        ])
    }
}

pub fn discover_ffmpeg_binary() -> Option<PathBuf> {
    if let Some(p) = find_in_path("ffmpeg") {
        return Some(p);
    }
    #[cfg(target_os = "windows")]
    {
        let mut candidates = Vec::new();
        if let Ok(up) = std::env::var("USERPROFILE") {
            candidates.push(
                PathBuf::from(up)
                    .join("scoop")
                    .join("shims")
                    .join("ffmpeg.exe"),
            );
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            candidates.push(
                PathBuf::from(pf)
                    .join("ffmpeg")
                    .join("bin")
                    .join("ffmpeg.exe"),
            );
        }
        find_first_existing(&candidates)
    }
    #[cfg(not(target_os = "windows"))]
    {
        find_first_existing(&[
            PathBuf::from("/opt/homebrew/bin/ffmpeg"),
            PathBuf::from("/usr/local/bin/ffmpeg"),
            PathBuf::from("/usr/bin/ffmpeg"),
        ])
    }
}

#[derive(Debug, Default)]
struct ActiveScidPorts {
    scids: HashSet<u32>,
    ports: HashSet<u16>,
}

/// Collision-free allocator for concurrent Android scrcpy streams.
/// Guarantees every active stream receives a unique 31-bit non-zero SCID
/// (`1..=0x7fff_ffff`) and a unique OS-assigned local TCP port.
struct ScidPortAllocator {
    active: std::sync::Mutex<ActiveScidPorts>,
    scid_seq: AtomicU32,
}

impl ScidPortAllocator {
    fn new() -> Self {
        Self {
            active: std::sync::Mutex::new(ActiveScidPorts::default()),
            scid_seq: AtomicU32::new(1),
        }
    }

    fn next_candidate_scid(&self) -> u32 {
        let rand_bits = u32::from_be_bytes(Uuid::new_v4().as_bytes()[0..4].try_into().unwrap());
        let seq = self.scid_seq.fetch_add(1, Ordering::Relaxed);
        let mixed = (rand_bits ^ seq.wrapping_mul(0x9e37_79b9)) & 0x7fff_ffff;
        if mixed == 0 { 1 } else { mixed }
    }

    fn allocate(self: &Arc<Self>) -> Result<ScidPortReservation, BackendError> {
        let mut guard = self
            .active
            .lock()
            .map_err(|_| BackendError::Internal("scid/port allocator lock poisoned".into()))?;

        // 1. Allocate a collision-free 31-bit non-zero SCID
        let mut scid = 0u32;
        for _ in 0..MAX_PORT_ALLOC_ATTEMPTS {
            let candidate = self.next_candidate_scid();
            if candidate != 0 && !guard.scids.contains(&candidate) {
                scid = candidate;
                break;
            }
        }
        if scid == 0 {
            return Err(BackendError::Internal(
                "failed to allocate unique 31-bit non-zero scrcpy SCID".into(),
            ));
        }

        // 2. Allocate a collision-free OS-assigned ephemeral local TCP port.
        // Hold any colliding temporary listeners until a fresh unused port is chosen so the OS
        // does not recycle the same port during retries.
        let mut held_listeners = Vec::new();
        let mut chosen_port = None;
        for _ in 0..MAX_PORT_ALLOC_ATTEMPTS {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")
                .map_err(|e| BackendError::Internal(format!("ephemeral port bind failed: {e}")))?;
            let port = listener
                .local_addr()
                .map_err(|e| BackendError::Internal(format!("ephemeral local_addr failed: {e}")))?
                .port();
            if port != 0 && !guard.ports.contains(&port) {
                chosen_port = Some(port);
                drop(listener);
                break;
            }
            held_listeners.push(listener);
        }
        drop(held_listeners);

        let local_port = chosen_port.ok_or_else(|| {
            BackendError::Unavailable(
                "failed to allocate collision-free local TCP port for adb forward".into(),
            )
        })?;

        guard.scids.insert(scid);
        guard.ports.insert(local_port);
        drop(guard);

        Ok(ScidPortReservation {
            allocator: Arc::clone(self),
            scid,
            local_port,
            released: AtomicBool::new(false),
        })
    }

    fn release(&self, scid: u32, local_port: u16) {
        if let Ok(mut guard) = self.active.lock() {
            guard.scids.remove(&scid);
            guard.ports.remove(&local_port);
        }
    }

    #[cfg(test)]
    fn active_counts(&self) -> (usize, usize) {
        let guard = self.active.lock().unwrap();
        (guard.scids.len(), guard.ports.len())
    }
}

struct ScidPortReservation {
    allocator: Arc<ScidPortAllocator>,
    scid: u32,
    local_port: u16,
    released: AtomicBool,
}

impl ScidPortReservation {
    fn release(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            self.allocator.release(self.scid, self.local_port);
        }
    }
}

impl Drop for ScidPortReservation {
    fn drop(&mut self) {
        self.release();
    }
}

/// RAII guard that removes `adb -s <serial> forward tcp:<local_port>` on drop if
/// `ensure_stream` fails or is cancelled mid-startup before ownership transfers to
/// [`ScrcpyStreamState`].
struct ForwardGuard {
    adb: Arc<dyn AdbRunner>,
    serial: String,
    local_port: u16,
    armed: bool,
}

impl ForwardGuard {
    fn new(adb: Arc<dyn AdbRunner>, serial: String, local_port: u16) -> Self {
        Self {
            adb,
            serial,
            local_port,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ForwardGuard {
    fn drop(&mut self) {
        if self.armed {
            self.adb.remove_forward_sync(&self.serial, self.local_port);
        }
    }
}

struct AdbOutput {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[async_trait]
trait ScrcpyProcess: Send + Sync {
    async fn kill(&mut self);
    fn try_kill_sync(&mut self);
    fn inject_events_denied_flag(&self) -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }
    fn last_server_diag(&self) -> Arc<std::sync::Mutex<Option<String>>> {
        Arc::new(std::sync::Mutex::new(None))
    }
}

struct SystemScrcpyProcess {
    child: Child,
    inject_events_denied: Arc<AtomicBool>,
    last_diag: Arc<std::sync::Mutex<Option<String>>>,
    drain_tasks: Vec<tokio::task::JoinHandle<()>>,
}

#[async_trait]
impl ScrcpyProcess for SystemScrcpyProcess {
    async fn kill(&mut self) {
        for t in &self.drain_tasks {
            t.abort();
        }
        let _ = self.child.kill().await;
    }

    fn try_kill_sync(&mut self) {
        for t in &self.drain_tasks {
            t.abort();
        }
        let _ = self.child.start_kill();
    }

    fn inject_events_denied_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inject_events_denied)
    }

    fn last_server_diag(&self) -> Arc<std::sync::Mutex<Option<String>>> {
        Arc::clone(&self.last_diag)
    }
}

fn spawn_scrcpy_output_drain<R>(
    reader: R,
    serial: String,
    stream_label: &'static str,
    inject_events_denied: Arc<AtomicBool>,
    last_diag: Arc<std::sync::Mutex<Option<String>>>,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if detect_scrcpy_inject_permission_denied(trimmed) {
                inject_events_denied.store(true, Ordering::Release);
                mark_android_probe_inject_denied(&serial);
                warn!(
                    serial = %serial,
                    stream = stream_label,
                    "scrcpy-server reported INJECT_EVENTS permission denial; enabling adb shell input fallback"
                );
                if let Ok(mut guard) = last_diag.lock() {
                    *guard = Some(ANDROID_OEM_PERMISSION_HINT.to_string());
                }
            } else {
                let lower = trimmed.to_ascii_lowercase();
                if lower.contains("error")
                    || lower.contains("exception")
                    || lower.contains("aborted")
                {
                    let redacted: String = trimmed.chars().take(240).collect();
                    warn!(
                        serial = %serial,
                        stream = stream_label,
                        diag = %redacted,
                        "scrcpy-server diagnostic"
                    );
                    if let Ok(mut guard) = last_diag.lock()
                        && guard.is_none()
                    {
                        *guard = Some(redacted);
                    }
                } else {
                    debug!(serial = %serial, stream = stream_label, line = %trimmed, "scrcpy-server");
                }
            }
        }
    })
}

#[async_trait]
trait AdbRunner: Send + Sync {
    fn is_available(&self) -> bool;

    async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError>;

    async fn spawn_scrcpy_server(
        &self,
        serial: &str,
        scid: u32,
        local_port: u16,
        server_args: &[String],
    ) -> Result<Box<dyn ScrcpyProcess>, BackendError>;

    fn remove_forward_sync(&self, serial: &str, local_port: u16);
}

struct SystemAdbRunner {
    adb_bin: Option<PathBuf>,
}

impl SystemAdbRunner {
    fn adb(&self) -> Result<&Path, BackendError> {
        self.adb_bin
            .as_deref()
            .ok_or_else(|| BackendError::Unavailable("adb binary not found".into()))
    }
}

#[async_trait]
impl AdbRunner for SystemAdbRunner {
    fn is_available(&self) -> bool {
        self.adb_bin.is_some()
    }

    async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError> {
        let out = Command::new(self.adb()?)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("adb command failed: {e}")))?;
        Ok(AdbOutput {
            success: out.status.success(),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    async fn spawn_scrcpy_server(
        &self,
        serial: &str,
        _scid: u32,
        _local_port: u16,
        server_args: &[String],
    ) -> Result<Box<dyn ScrcpyProcess>, BackendError> {
        let mut child = Command::new(self.adb()?)
            .args(["-s", serial, "shell"])
            .args(server_args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| BackendError::Internal(format!("spawn scrcpy-server failed: {e}")))?;
        let inject_events_denied = Arc::new(AtomicBool::new(false));
        let last_diag = Arc::new(std::sync::Mutex::new(None));
        let mut drain_tasks = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            drain_tasks.push(spawn_scrcpy_output_drain(
                stdout,
                serial.to_string(),
                "stdout",
                Arc::clone(&inject_events_denied),
                Arc::clone(&last_diag),
            ));
        }
        if let Some(stderr) = child.stderr.take() {
            drain_tasks.push(spawn_scrcpy_output_drain(
                stderr,
                serial.to_string(),
                "stderr",
                Arc::clone(&inject_events_denied),
                Arc::clone(&last_diag),
            ));
        }
        Ok(Box::new(SystemScrcpyProcess {
            child,
            inject_events_denied,
            last_diag,
            drain_tasks,
        }))
    }

    fn remove_forward_sync(&self, serial: &str, local_port: u16) {
        if let Some(adb) = self.adb_bin.as_deref() {
            let _ = std::process::Command::new(adb)
                .args([
                    "-s",
                    serial,
                    "forward",
                    "--remove",
                    &format!("tcp:{local_port}"),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AndroidPointerDragStart {
    x: i32,
    y: i32,
    started_at_ms: u64,
    fallback_mode: bool,
    consumed_for_wake: bool,
}

struct ScrcpyStreamState {
    serial: String,
    adb: Arc<dyn AdbRunner>,
    allocation: ScidPortReservation,
    width: Arc<RwLock<u32>>,
    height: Arc<RwLock<u32>>,
    /// Broadcast sender wrapped in `Option` so exiting `reader_task` can immediately drop the
    /// channel and wake every mirror WebSocket (`RecvError::Closed`) for instant auto-reconnect.
    tx: std::sync::Mutex<Option<broadcast::Sender<FramePacket>>>,
    cached_config: Arc<RwLock<Option<FramePacket>>>,
    /// Retains the current GOP (`[latest_keyframe, delta1, ...]`, capped at `MAX_GOP_PACKETS`)
    /// so `ffmpeg` can decode the genuinely latest frame rather than a stale keyframe.
    gop_frames: Arc<RwLock<Vec<FramePacket>>>,
    /// Epoch timestamp (ms) of the last non-config H.264 video frame (`0` if none yet).
    /// Lock-free signal used to keep awake input paths at 0ms overhead while detecting sleep silence.
    last_frame_at_ms: Arc<AtomicU64>,
    control_writer: Arc<Mutex<Option<tokio::net::tcp::OwnedWriteHalf>>>,
    inject_events_denied: Arc<AtomicBool>,
    last_clipboard: Arc<RwLock<Option<String>>>,
    last_clipboard_ack: Arc<AtomicU64>,
    clipboard_ack_notify: Arc<Notify>,
    clipboard_seq: Arc<AtomicU64>,
    /// Serializes `SET_CLIPBOARD(paste=false) -> ACK -> settle -> Ctrl+V` operations per stream
    /// so back-to-back pastes never overwrite each other's clipboard before `Ctrl+V` fires.
    clipboard_paste_lock: Mutex<()>,
    latency: Arc<Mutex<LatencyTracker>>,
    child: Mutex<Box<dyn ScrcpyProcess>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    control_reader_task: tokio::task::JoinHandle<()>,
    alive: Arc<AtomicBool>,
    cleaned_up: AtomicBool,
}

impl ScrcpyStreamState {
    fn subscribe(&self) -> Option<broadcast::Receiver<FramePacket>> {
        self.tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(broadcast::Sender::subscribe)
    }

    fn is_alive(&self) -> bool {
        if !self.alive.load(Ordering::Acquire) || self.cleaned_up.load(Ordering::Acquire) {
            return false;
        }
        self.reader_task
            .try_lock()
            .map_or(true, |g| g.as_ref().is_none_or(|h| !h.is_finished()))
    }

    fn is_control_usable(&self) -> bool {
        self.is_alive()
            && !self.control_reader_task.is_finished()
            && !self.inject_events_denied.load(Ordering::Acquire)
            && self
                .control_writer
                .try_lock()
                .map_or(true, |guard| guard.is_some())
    }

    fn is_video_quiet(&self, threshold_ms: u64) -> bool {
        let last_ms = self.last_frame_at_ms.load(Ordering::Acquire);
        if last_ms == 0 {
            return true;
        }
        now_ms().saturating_sub(last_ms) >= threshold_ms
    }

    async fn write_ctrl(&self, data: &[u8]) -> Result<(), BackendError> {
        self.write_ctrl_with_timeout(data, Duration::from_millis(CONTROL_WRITE_TIMEOUT_MS))
            .await
    }

    /// Writes a complete scrcpy control frame under a total bounded deadline covering
    /// both mutex acquisition and `write_all`.
    ///
    /// Cancellation & framing safety: takes `OwnedWriteHalf` out of `Option` before
    /// `write_all` and only restores it on `Ok(())`. On timeout, I/O error, or async
    /// cancellation mid-write, the socket half is dropped immediately so a partial
    /// frame can never desynchronize subsequent control messages.
    async fn write_ctrl_with_timeout(
        &self,
        data: &[u8],
        limit: Duration,
    ) -> Result<(), BackendError> {
        let deadline = Instant::now() + limit;
        let mut guard = timeout(limit, self.control_writer.lock())
            .await
            .map_err(|_| {
                BackendError::Unavailable("timed out waiting for scrcpy control writer lock".into())
            })?;
        Self::write_frame_locked(&mut guard, data, deadline).await
    }

    async fn write_frame_locked(
        writer_slot: &mut Option<tokio::net::tcp::OwnedWriteHalf>,
        data: &[u8],
        deadline: Instant,
    ) -> Result<(), BackendError> {
        let mut writer = writer_slot
            .take()
            .ok_or_else(|| BackendError::Unavailable("scrcpy control socket is closed".into()))?;
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            drop(writer);
            return Err(BackendError::Unavailable(
                "timed out writing scrcpy control frame".into(),
            ));
        };
        match timeout(remaining, writer.write_all(data)).await {
            Ok(Ok(())) => {
                *writer_slot = Some(writer);
                Ok(())
            }
            Ok(Err(e)) => {
                drop(writer);
                Err(BackendError::Unavailable(format!(
                    "scrcpy control write failed: {e}"
                )))
            }
            Err(_) => {
                drop(writer);
                Err(BackendError::Unavailable(
                    "timed out writing scrcpy control frame".into(),
                ))
            }
        }
    }

    /// Acquires `control_writer` under the bounded write timeout, allocates the next
    /// strictly monotonic non-zero `sequence`, encodes `TYPE_SET_CLIPBOARD`, and writes
    /// the frame while still holding the lock.
    ///
    /// Assigning `seq` AFTER acquiring `control_writer` guarantees wire transmission
    /// order is strictly monotonic with `seq`, so `last_clipboard_ack.fetch_max` can
    /// never prematurely acknowledge an out-of-order lower sequence.
    async fn write_clipboard_set(&self, paste: bool, text: &str) -> Result<u64, BackendError> {
        let limit = Duration::from_millis(CONTROL_WRITE_TIMEOUT_MS);
        let deadline = Instant::now() + limit;
        let mut guard = timeout(limit, self.control_writer.lock())
            .await
            .map_err(|_| {
                BackendError::Unavailable("timed out waiting for scrcpy control writer lock".into())
            })?;
        if guard.is_none() {
            return Err(BackendError::Unavailable(
                "scrcpy control socket is closed".into(),
            ));
        }
        let seq = self.next_clipboard_sequence();
        let pkt = encode_set_clipboard(seq, paste, text);
        Self::write_frame_locked(&mut guard, &pkt, deadline).await?;
        Ok(seq)
    }

    /// Per scrcpy 5.0.1 `POINTER_ID_GENERIC_FINGER`, `action_button` and `buttons` MUST be 0,
    /// and `width`/`height` MUST match the live scrcpy video stream dimensions (`SessionMeta`).
    async fn send_touch(&self, action: u8, x: i32, y: i32, down: bool) -> Result<(), BackendError> {
        let w = *self.width.read().await;
        let h = *self.height.read().await;
        let (cx, cy) = clamp_touch_point(x, y, w, h);
        let pressure = if down { 0xffff } else { 0 };
        let pkt = encode_inject_touch(
            action,
            POINTER_ID_GENERIC_FINGER,
            cx,
            cy,
            w as u16,
            h as u16,
            pressure,
            0,
            0,
        );
        self.write_ctrl(&pkt).await
    }

    async fn send_keycode_tap_with_meta(
        &self,
        keycode: u32,
        metastate: u32,
    ) -> Result<(), BackendError> {
        let (down, up) = encode_keycode_pair_with_meta(keycode, metastate);
        self.write_ctrl(&down).await?;
        sleep(Duration::from_millis(ANDROID_KEYCODE_TAP_HOLD_MS)).await;
        self.write_ctrl(&up).await
    }

    async fn send_keycode_tap(&self, keycode: u32) -> Result<(), BackendError> {
        self.send_keycode_tap_with_meta(keycode, AMETA_NONE).await
    }

    async fn paste_via_clipboard_and_ctrl_v(
        &self,
        text: &str,
    ) -> Result<ActionExecResult, BackendError> {
        let _paste_guard = self.clipboard_paste_lock.lock().await;
        let t0 = now_ms();
        // Send SET_CLIPBOARD(seq, paste=false, text) and await ACK_CLIPBOARD(seq) first so the
        // device clipboard is committed BEFORE triggering paste (eliminating scrcpy-server 5.0.1's
        // 0ms setClipboard -> KEYCODE_PASTE race in WeChat MMEditText & ColorOS/MIUI/OriginOS).
        let seq = self.write_clipboard_set(false, text).await?;
        let deadline = Instant::now() + Duration::from_millis(CLIPBOARD_ACK_TIMEOUT_MS);
        let mut acked = self.last_clipboard_ack.load(Ordering::SeqCst) >= seq;
        while !acked {
            let notified = self.clipboard_ack_notify.notified();
            if self.last_clipboard_ack.load(Ordering::SeqCst) >= seq {
                acked = true;
                break;
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if timeout(rem, notified).await.is_err() {
                break;
            }
        }
        if !acked {
            acked = self.last_clipboard_ack.load(Ordering::SeqCst) >= seq;
        }
        if !acked {
            let _ = self.last_clipboard.read().await;
            return Ok(ActionExecResult::unknown("clipboard paste ack timed out"));
        }

        sleep(Duration::from_millis(ANDROID_CLIPBOARD_PASTE_SETTLE_MS)).await;

        if self
            .send_keycode_tap_with_meta(ANDROID_KEYCODE_V, AMETA_CTRL_LEFT_MASK)
            .await
            .is_err()
        {
            self.send_keycode_tap(ANDROID_KEYCODE_PASTE).await?;
        }
        self.latency
            .lock()
            .await
            .record(now_ms().saturating_sub(t0));
        Ok(ActionExecResult::ok("scrcpy clipboard paste acked"))
    }

    async fn send_scroll(
        &self,
        x: i32,
        y: i32,
        hscroll: f32,
        vscroll: f32,
        buttons: i32,
    ) -> Result<(), BackendError> {
        let w = *self.width.read().await;
        let h = *self.height.read().await;
        let (cx, cy) = clamp_touch_point(x, y, w, h);
        let pkt = encode_inject_scroll_event(cx, cy, w as u16, h as u16, hscroll, vscroll, buttons);
        self.write_ctrl(&pkt).await
    }

    /// Allocates a monotonically increasing non-zero `sequence` for `SET_CLIPBOARD`
    /// (`0` is `ControlMessage.SEQUENCE_INVALID` in scrcpy 5.0.1 and suppresses ACK).
    fn next_clipboard_sequence(&self) -> u64 {
        loop {
            let seq = self.clipboard_seq.fetch_add(1, Ordering::SeqCst);
            if seq != 0 {
                return seq;
            }
        }
    }

    async fn shutdown_internal(&self, abort_reader: bool) {
        self.alive.store(false, Ordering::Release);
        if self.cleaned_up.swap(true, Ordering::SeqCst) {
            return;
        }
        // Drop the broadcast sender immediately so every WebSocket receiver wakes up with Closed.
        let _ = self.tx.lock().unwrap_or_else(|p| p.into_inner()).take();
        if abort_reader && let Some(handle) = self.reader_task.lock().await.take() {
            handle.abort();
        }
        self.control_reader_task.abort();
        if let Ok(mut writer) = self.control_writer.try_lock() {
            *writer = None;
        }
        self.child.lock().await.kill().await;
        let args = vec![
            "-s".to_string(),
            self.serial.clone(),
            "forward".to_string(),
            "--remove".to_string(),
            format!("tcp:{}", self.allocation.local_port),
        ];
        let _ = self.adb.run_adb(&args).await;
        self.allocation.release();
    }

    async fn shutdown(&self) {
        self.shutdown_internal(true).await;
    }

    async fn shutdown_from_reader(&self) {
        self.shutdown_internal(false).await;
    }
}

impl Drop for ScrcpyStreamState {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if self.cleaned_up.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.tx.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Ok(mut guard) = self.reader_task.try_lock()
            && let Some(handle) = guard.take()
        {
            handle.abort();
        }
        self.control_reader_task.abort();
        if let Ok(mut child) = self.child.try_lock() {
            child.try_kill_sync();
        }
        self.adb
            .remove_forward_sync(&self.serial, self.allocation.local_port);
        self.allocation.release();
    }
}

pub struct AndroidBackend {
    node_id: String,
    adb: Arc<dyn AdbRunner>,
    scrcpy_jar: Option<PathBuf>,
    ffmpeg_bin: Option<PathBuf>,
    startup_timeout: Duration,
    allocator: Arc<ScidPortAllocator>,
    streams: Arc<RwLock<HashMap<String, Arc<ScrcpyStreamState>>>>,
    serial_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    display_meta_cache: RwLock<HashMap<String, AndroidDisplayMeta>>,
    power_state_cache: RwLock<HashMap<String, AndroidPowerState>>,
    pointer_starts: std::sync::Mutex<HashMap<String, AndroidPointerDragStart>>,
    last_discovered_serials: std::sync::Mutex<HashSet<String>>,
}

impl AndroidBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            adb: Arc::new(SystemAdbRunner {
                adb_bin: discover_adb_binary(),
            }),
            scrcpy_jar: discover_scrcpy_server_jar(),
            ffmpeg_bin: discover_ffmpeg_binary(),
            startup_timeout: Duration::from_millis(SCRCPY_VIDEO_SOCKET_TIMEOUT_MS),
            allocator: Arc::new(ScidPortAllocator::new()),
            streams: Arc::new(RwLock::new(HashMap::new())),
            serial_locks: Mutex::new(HashMap::new()),
            display_meta_cache: RwLock::new(HashMap::new()),
            power_state_cache: RwLock::new(HashMap::new()),
            pointer_starts: std::sync::Mutex::new(HashMap::new()),
            last_discovered_serials: std::sync::Mutex::new(HashSet::new()),
        }
    }

    #[cfg(test)]
    fn with_adb_runner(
        node_id: impl Into<String>,
        adb: Arc<dyn AdbRunner>,
        scrcpy_jar: Option<PathBuf>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            adb,
            scrcpy_jar,
            ffmpeg_bin: None,
            startup_timeout: Duration::from_millis(SCRCPY_VIDEO_SOCKET_TIMEOUT_MS),
            allocator: Arc::new(ScidPortAllocator::new()),
            streams: Arc::new(RwLock::new(HashMap::new())),
            serial_locks: Mutex::new(HashMap::new()),
            display_meta_cache: RwLock::new(HashMap::new()),
            power_state_cache: RwLock::new(HashMap::new()),
            pointer_starts: std::sync::Mutex::new(HashMap::new()),
            last_discovered_serials: std::sync::Mutex::new(HashSet::new()),
        }
    }

    #[cfg(test)]
    fn with_startup_timeout(mut self, startup_timeout: Duration) -> Self {
        self.startup_timeout = startup_timeout;
        self
    }

    /// Returns active `(scid, local_port)` allocations keyed by Android serial.
    pub async fn active_stream_allocations(&self) -> HashMap<String, (u32, u16)> {
        self.streams
            .read()
            .await
            .iter()
            .map(|(serial, st)| {
                (
                    serial.clone(),
                    (st.allocation.scid, st.allocation.local_port),
                )
            })
            .collect()
    }

    fn parse_serial(device_id: &str) -> &str {
        device_id.strip_prefix("android:").unwrap_or(device_id)
    }

    async fn active_stream(&self, serial: &str) -> Option<Arc<ScrcpyStreamState>> {
        let candidate = self.streams.read().await.get(serial).cloned()?;
        if candidate.is_alive() {
            return Some(candidate);
        }
        let mut map = self.streams.write().await;
        if let Some(cur) = map.get(serial) {
            if cur.is_alive() {
                return Some(Arc::clone(cur));
            }
            if let Some(stale) = map.remove(serial) {
                drop(map);
                stale.shutdown().await;
            }
        }
        None
    }

    fn format_adb_input_error(op: &str, out: &AdbOutput) -> BackendError {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let combined = format!("{stderr} {stdout}");
        if detect_scrcpy_inject_permission_denied(&combined) {
            return BackendError::Unavailable(format!(
                "adb {op} failed: {ANDROID_OEM_PERMISSION_HINT}"
            ));
        }
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        BackendError::Unavailable(format!("adb {op} failed: {detail}"))
    }

    fn adb_output_denied(out: &AdbOutput) -> bool {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        detect_scrcpy_inject_permission_denied(&stderr)
            || detect_scrcpy_inject_permission_denied(&stdout)
    }

    fn configured_max_size() -> u32 {
        parse_android_max_size(std::env::var("MGO_ANDROID_MAX_SIZE").ok().as_deref())
    }

    fn configured_max_fps() -> u32 {
        parse_android_max_fps(std::env::var("MGO_ANDROID_MAX_FPS").ok().as_deref())
    }

    /// Resolves the single canonical coordinate space `(width, height)` for `serial`:
    /// - If a scrcpy stream is active, uses its live `SessionMeta` video dimensions.
    /// - Otherwise, if `scrcpy_jar` is available and `max_size > 0`, computes the exact target
    ///   stream dimensions (`compute_scrcpy_target_dimensions`) that `ensure_stream` will produce.
    /// - Otherwise (no scrcpy jar or `max_size == 0`), uses physical `(phys_w, phys_h)`.
    async fn canonical_space_dims(&self, serial: &str, phys_w: u32, phys_h: u32) -> (u32, u32) {
        if let Some(stream) = self.active_stream(serial).await {
            let sw = *stream.width.read().await;
            let sh = *stream.height.read().await;
            if sw > 0 && sh > 0 {
                return (sw, sh);
            }
        }
        if self.scrcpy_jar.is_some() {
            return compute_scrcpy_target_dimensions(phys_w, phys_h, Self::configured_max_size());
        }
        (phys_w, phys_h)
    }

    async fn stream_to_physical_coords(
        &self,
        serial: &str,
        x: i32,
        y: i32,
        stream_dims: Option<(u32, u32)>,
    ) -> (i32, i32) {
        let meta = self.probe_display_meta_cached(serial).await;
        let phys = match (meta.width, meta.height) {
            (Some(pw), Some(ph)) if pw > 0 && ph > 0 => Some((pw, ph)),
            _ => None,
        };
        let space = match stream_dims.filter(|&(w, h)| w > 0 && h > 0) {
            Some(s) => Some(s),
            None => match phys {
                Some((pw, ph)) => Some(self.canonical_space_dims(serial, pw, ph).await),
                None => None,
            },
        };
        match (space, phys) {
            (Some((sw, sh)), Some((pw, ph))) => {
                scale_stream_to_physical_point(x, y, sw, sh, pw, ph)
            }
            (Some((sw, sh)), None) => clamp_touch_point(x, y, sw, sh),
            _ => (x.max(0), y.max(0)),
        }
    }

    async fn adb_input_tap(&self, serial: &str, x: i32, y: i32) -> Result<(), BackendError> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            "input".to_string(),
            "tap".to_string(),
            x.max(0).to_string(),
            y.max(0).to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || Self::adb_output_denied(&out) {
            return Err(Self::format_adb_input_error("input tap", &out));
        }
        Ok(())
    }

    async fn adb_input_swipe(
        &self,
        serial: &str,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
    ) -> Result<(), BackendError> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            "input".to_string(),
            "swipe".to_string(),
            x1.max(0).to_string(),
            y1.max(0).to_string(),
            x2.max(0).to_string(),
            y2.max(0).to_string(),
            duration_ms.clamp(50, 2_000).to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || Self::adb_output_denied(&out) {
            return Err(Self::format_adb_input_error("input swipe", &out));
        }
        Ok(())
    }

    async fn inject_keycode_with_fallback(
        &self,
        serial: &str,
        combo: AndroidKeyCombo,
    ) -> Result<&'static str, BackendError> {
        if let Some(stream) = self.active_stream(serial).await
            && stream.is_control_usable()
        {
            let t0 = now_ms();
            if stream
                .send_keycode_tap_with_meta(combo.keycode, combo.metastate)
                .await
                .is_ok()
                && !stream.inject_events_denied.load(Ordering::Acquire)
            {
                stream
                    .latency
                    .lock()
                    .await
                    .record(now_ms().saturating_sub(t0));
                return Ok("scrcpy");
            }
        }
        if combo.metastate == AMETA_NONE {
            self.adb_input_keyevent(serial, combo.keycode).await?;
        } else if combo.metastate == AMETA_CTRL_LEFT_MASK {
            match combo.keycode {
                ANDROID_KEYCODE_C => {
                    self.adb_input_keyevent(serial, ANDROID_KEYCODE_COPY)
                        .await?
                }
                ANDROID_KEYCODE_V => {
                    self.adb_input_keyevent(serial, ANDROID_KEYCODE_PASTE)
                        .await?
                }
                ANDROID_KEYCODE_X => self.adb_input_keyevent(serial, ANDROID_KEYCODE_CUT).await?,
                other => {
                    self.adb_input_keycombination(serial, ANDROID_KEYCODE_CTRL_LEFT, other)
                        .await?;
                }
            }
        } else {
            self.adb_input_keyevent(serial, combo.keycode).await?;
        }
        Ok("adb")
    }

    /// Reads the latest phone clipboard text via scrcpy `TYPE_GET_CLIPBOARD` when a live control
    /// socket is usable (e.g. after `Copy`), returning `Ok(None)` if empty.
    pub async fn read_clipboard(&self, device_id: &str) -> Result<Option<String>, BackendError> {
        let serial = Self::parse_serial(device_id);
        let stream = self.active_stream(serial).await.ok_or_else(|| {
            BackendError::Unavailable(
                "clipboard readback requires an active scrcpy control stream".into(),
            )
        })?;
        if !stream.is_control_usable() {
            return Err(BackendError::Unavailable(
                "scrcpy control stream is not usable for clipboard readback".into(),
            ));
        }
        stream.write_ctrl(&encode_get_clipboard(0)).await?;
        sleep(Duration::from_millis(60)).await;
        Ok(stream.last_clipboard.read().await.clone())
    }

    /// Injects a verified scrcpy 5.0.1 `TYPE_INJECT_SCROLL_EVENT` (21B) over the
    /// active control socket for `device_id`. `hscroll`/`vscroll` are clamped to
    /// `[-1.0, 1.0]` fixed-point (server scales by `16.0f`).
    pub async fn inject_scroll(
        &self,
        device_id: &str,
        x: i32,
        y: i32,
        hscroll: f32,
        vscroll: f32,
        buttons: i32,
    ) -> Result<(), BackendError> {
        let serial = Self::parse_serial(device_id);
        self.check_device_ready(serial).await?;
        let stream = self.active_stream(serial).await.ok_or_else(|| {
            BackendError::Unavailable(
                "scroll requires an active scrcpy control stream; start the Android stream first"
                    .into(),
            )
        })?;
        if self.ensure_awake(serial, Some(&stream)).await? == WakeOutcome::WokeNow {
            return Ok(());
        }
        let t0 = now_ms();
        stream.send_scroll(x, y, hscroll, vscroll, buttons).await?;
        stream
            .latency
            .lock()
            .await
            .record(now_ms().saturating_sub(t0));
        Ok(())
    }

    async fn adb_input_keyevent(&self, serial: &str, keycode: u32) -> Result<(), BackendError> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            "input".to_string(),
            "keyevent".to_string(),
            keycode.to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || Self::adb_output_denied(&out) {
            return Err(Self::format_adb_input_error(
                &format!("input keyevent {keycode}"),
                &out,
            ));
        }
        Ok(())
    }

    async fn adb_input_keycombination(
        &self,
        serial: &str,
        mod_keycode: u32,
        keycode: u32,
    ) -> Result<(), BackendError> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            "input".to_string(),
            "keycombination".to_string(),
            mod_keycode.to_string(),
            keycode.to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || Self::adb_output_denied(&out) {
            return Err(Self::format_adb_input_error(
                &format!("input keycombination {mod_keycode} {keycode}"),
                &out,
            ));
        }
        Ok(())
    }

    async fn adb_input_text(&self, serial: &str, text: &str) -> Result<(), BackendError> {
        let encoded = encode_adb_shell_input_text(text)?;
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            "input".to_string(),
            "text".to_string(),
            encoded,
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || Self::adb_output_denied(&out) {
            return Err(Self::format_adb_input_error("input text", &out));
        }
        Ok(())
    }

    async fn serial_lock(&self, serial: &str) -> Arc<Mutex<()>> {
        let mut guard = self.serial_locks.lock().await;
        Arc::clone(
            guard
                .entry(serial.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    async fn remove_forward(&self, serial: &str, local_port: u16) {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "forward".to_string(),
            "--remove".to_string(),
            format!("tcp:{local_port}"),
        ];
        let _ = self.adb.run_adb(&args).await;
    }

    async fn check_device_ready(&self, serial: &str) -> Result<(), BackendError> {
        let args = vec!["devices".to_string(), "-l".to_string()];
        let out = self.adb.run_adb(&args).await?;
        let parsed = parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout));
        let dev = parsed
            .into_iter()
            .find(|d| d.serial == serial)
            .ok_or_else(|| BackendError::DeviceNotFound(format!("android:{serial}")))?;
        match dev.state {
            ConnectionState::Ready => Ok(()),
            ConnectionState::Unauthorized => Err(BackendError::Unauthorized(format!(
                "android device {serial} is unauthorized"
            ))),
            _ => Err(BackendError::Unavailable(format!(
                "android device {serial} is {}",
                dev.raw_state
            ))),
        }
    }

    async fn ensure_stream(&self, device_id: &str) -> Result<Arc<ScrcpyStreamState>, BackendError> {
        let serial = Self::parse_serial(device_id).to_string();
        let existing_fast = { self.streams.read().await.get(&serial).cloned() };
        if let Some(existing) = existing_fast
            && existing.is_alive()
        {
            return Ok(existing);
        }

        // Per-serial mutex prevents duplicate startup for the same phone while keeping
        // 10+ distinct Android serials 100% parallel.
        let serial_lock = self.serial_lock(&serial).await;
        let _serial_guard = serial_lock.lock().await;
        let existing = { self.streams.read().await.get(&serial).cloned() };
        if let Some(existing) = existing {
            if existing.is_alive() {
                return Ok(existing);
            }
            let stale = { self.streams.write().await.remove(&serial) };
            if let Some(stale) = stale {
                stale.shutdown().await;
            }
        }

        self.check_device_ready(&serial).await?;

        let jar = self
            .scrcpy_jar
            .clone()
            .ok_or_else(|| BackendError::Unavailable("scrcpy-server jar not found".into()))?;

        let push_args = vec![
            "-s".to_string(),
            serial.clone(),
            "push".to_string(),
            jar.to_string_lossy().into_owned(),
            SCRCPY_REMOTE_JAR_PATH.to_string(),
        ];
        let push = self.adb.run_adb(&push_args).await?;
        if !push.success {
            return Err(BackendError::Unavailable(format!(
                "adb push failed: {}",
                String::from_utf8_lossy(&push.stderr).trim()
            )));
        }

        // Allocate a guaranteed-unique (31-bit non-zero SCID, ephemeral local TCP port) pair
        // and bind `adb -s <serial> forward`. Retry port allocation if an external process raced.
        let mut reservation_opt = None;
        let mut last_fwd_err = String::new();
        for _ in 0..MAX_FORWARD_BIND_RETRIES {
            let candidate = self.allocator.allocate()?;
            let fwd_args = vec![
                "-s".to_string(),
                serial.clone(),
                "forward".to_string(),
                format!("tcp:{}", candidate.local_port),
                format!("localabstract:scrcpy_{:08x}", candidate.scid),
            ];
            match self.adb.run_adb(&fwd_args).await {
                Ok(fwd) if fwd.success => {
                    reservation_opt = Some(candidate);
                    break;
                }
                Ok(fwd) => {
                    last_fwd_err = String::from_utf8_lossy(&fwd.stderr).trim().to_string();
                }
                Err(err) => {
                    last_fwd_err = err.to_string();
                }
            }
            // `candidate` drops here and releases its (scid, local_port)
        }
        let allocation = reservation_opt.ok_or_else(|| {
            BackendError::Unavailable(format!("adb forward failed: {last_fwd_err}"))
        })?;
        let scid = allocation.scid;
        let local_port = allocation.local_port;
        let mut fwd_guard = ForwardGuard::new(Arc::clone(&self.adb), serial.clone(), local_port);

        let max_size = Self::configured_max_size();
        let max_fps = Self::configured_max_fps();
        let server_args = build_scrcpy_server_args(scid, max_size, max_fps);
        let mut child = match self
            .adb
            .spawn_scrcpy_server(&serial, scid, local_port, &server_args)
            .await
        {
            Ok(c) => c,
            Err(err) => {
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(err);
            }
        };
        let inject_events_denied = child.inject_events_denied_flag();
        let server_diag = child.last_server_diag();

        let mut video_stream = None;
        let connect_deadline = Instant::now() + self.startup_timeout;
        while Instant::now() < connect_deadline {
            let remaining = connect_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if let Ok(Ok(mut s)) = timeout(
                remaining.min(Duration::from_millis(250)),
                TcpStream::connect(("127.0.0.1", local_port)),
            )
            .await
            {
                let read_rem = connect_deadline.saturating_duration_since(Instant::now());
                let mut dummy = [0u8; 1];
                if timeout(
                    read_rem.min(Duration::from_millis(300)),
                    s.read_exact(&mut dummy),
                )
                .await
                .is_ok_and(|r| r.is_ok())
                {
                    video_stream = Some(s);
                    break;
                }
            }
            let sleep_rem = connect_deadline.saturating_duration_since(Instant::now());
            if sleep_rem.is_zero() {
                break;
            }
            sleep(sleep_rem.min(Duration::from_millis(SCRCPY_VIDEO_POLL_INTERVAL_MS))).await;
        }
        let mut video_stream = match video_stream {
            Some(s) => s,
            None => {
                let diag = server_diag.lock().ok().and_then(|g| g.clone());
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                let suffix = diag.map(|d| format!(" ({d})")).unwrap_or_default();
                return Err(BackendError::Unavailable(format!(
                    "timed out waiting for scrcpy-server video socket after {}ms{suffix}",
                    self.startup_timeout.as_millis()
                )));
            }
        };

        let control_stream = match timeout(
            Duration::from_secs(3),
            TcpStream::connect(("127.0.0.1", local_port)),
        )
        .await
        {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                s
            }
            Ok(Err(e)) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(e.to_string()));
            }
            Err(_) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(
                    "control socket connect timeout".into(),
                ));
            }
        };

        // Read 64B device meta + 4B video codec id + initial SessionMeta/SPS-PPS/IDR under a
        // single bounded handshake deadline and strict packet payload size cap.
        let init_deadline = Instant::now() + Duration::from_secs(3);

        let mut dev_meta = [0u8; DEVICE_NAME_FIELD_LENGTH];
        match timeout(
            init_deadline.saturating_duration_since(Instant::now()),
            video_stream.read_exact(&mut dev_meta),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(e.to_string()));
            }
            Err(_) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(
                    "timed out reading scrcpy device metadata".into(),
                ));
            }
        }

        let mut codec_buf = [0u8; 4];
        match timeout(
            init_deadline.saturating_duration_since(Instant::now()),
            video_stream.read_exact(&mut codec_buf),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(e.to_string()));
            }
            Err(_) => {
                child.kill().await;
                fwd_guard.disarm();
                self.remove_forward(&serial, local_port).await;
                return Err(BackendError::Unavailable(
                    "timed out reading scrcpy video codec header".into(),
                ));
            }
        }

        // Synchronously read initial SessionMeta + Config (SPS/PPS) + first IDR keyframe
        // before returning StreamHandle so `width`/`height` match `scrcpy-server 5.0.1`'s
        // `videoSize` and both `initial_config` and `initial_keyframe` are ready immediately
        // for cold-start and late-joining mirror clients (even on a static screen).
        let mut init_w = 1080u32;
        let mut init_h = 2400u32;
        let mut init_cfg: Option<FramePacket> = None;
        let mut init_gop: Vec<FramePacket> = Vec::new();
        let mut init_seq = 0u32;

        for _ in 0..6 {
            if init_cfg.is_some() && !init_gop.is_empty() {
                break;
            }
            let remaining = init_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let mut hdr = [0u8; 12];
            let read_res = timeout(
                remaining.min(Duration::from_secs(2)),
                video_stream.read_exact(&mut hdr),
            )
            .await;
            let Ok(Ok(_)) = read_res else {
                break;
            };
            match parse_video_packet_header(&hdr) {
                VideoHeaderPacket::SessionMeta { width, height, .. } => {
                    init_w = width;
                    init_h = height;
                }
                VideoHeaderPacket::FrameMeta {
                    is_config,
                    is_keyframe,
                    payload_size,
                    ..
                } => {
                    let size = payload_size as usize;
                    if size > MAX_INITIAL_PACKET_BYTES {
                        child.kill().await;
                        fwd_guard.disarm();
                        self.remove_forward(&serial, local_port).await;
                        return Err(BackendError::Unavailable(format!(
                            "scrcpy initial packet payload_size {payload_size} exceeds maximum {MAX_INITIAL_PACKET_BYTES} bytes"
                        )));
                    }
                    let payload_rem = init_deadline.saturating_duration_since(Instant::now());
                    if payload_rem.is_zero() {
                        child.kill().await;
                        fwd_guard.disarm();
                        self.remove_forward(&serial, local_port).await;
                        return Err(BackendError::Unavailable(
                            "timed out reading scrcpy initial packet payload".into(),
                        ));
                    }
                    let mut payload = vec![0u8; size];
                    match timeout(payload_rem, video_stream.read_exact(&mut payload)).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => {
                            child.kill().await;
                            fwd_guard.disarm();
                            self.remove_forward(&serial, local_port).await;
                            return Err(BackendError::Unavailable(e.to_string()));
                        }
                        Err(_) => {
                            child.kill().await;
                            fwd_guard.disarm();
                            self.remove_forward(&serial, local_port).await;
                            return Err(BackendError::Unavailable(
                                "timed out reading scrcpy initial packet payload".into(),
                            ));
                        }
                    }
                    init_seq = init_seq.wrapping_add(1);
                    let pkt = FramePacket {
                        seq: init_seq,
                        timestamp_ms: now_ms(),
                        codec: VideoCodecKind::H264,
                        is_config,
                        is_keyframe,
                        width: init_w,
                        height: init_h,
                        payload: Bytes::from(payload),
                    };
                    if is_config {
                        init_cfg = Some(pkt);
                    } else {
                        if is_keyframe {
                            init_gop.clear();
                        }
                        init_gop.push(pkt);
                    }
                }
            }
        }

        debug!(
            serial = %serial,
            scid = format_args!("{scid:08x}"),
            local_port = local_port,
            device = %parse_device_meta_name(&dev_meta),
            codec = ?codec_buf,
            width = init_w,
            height = init_h,
            has_config = init_cfg.is_some(),
            "scrcpy 5.0.1 stream initialized"
        );

        let (tx, _) = broadcast::channel(64);
        let width = Arc::new(RwLock::new(init_w));
        let height = Arc::new(RwLock::new(init_h));
        let cached_config = Arc::new(RwLock::new(init_cfg));
        let initial_last_frame_ms = init_gop.last().map(|p| p.timestamp_ms).unwrap_or(0);
        let gop_frames = Arc::new(RwLock::new(init_gop));
        let last_frame_at_ms = Arc::new(AtomicU64::new(initial_last_frame_ms));
        let latency = Arc::new(Mutex::new(LatencyTracker::new(256)));
        let last_clipboard = Arc::new(RwLock::new(None));
        let last_clipboard_ack = Arc::new(AtomicU64::new(0));
        let clipboard_ack_notify = Arc::new(Notify::new());
        let alive = Arc::new(AtomicBool::new(true));

        let (mut ctrl_read, ctrl_write) = control_stream.into_split();
        let (clip_store, clip_ack, clip_notify) = (
            Arc::clone(&last_clipboard),
            Arc::clone(&last_clipboard_ack),
            Arc::clone(&clipboard_ack_notify),
        );
        let control_reader_task = tokio::spawn(async move {
            let mut msg_type = [0u8; 1];
            while ctrl_read.read_exact(&mut msg_type).await.is_ok() {
                match msg_type[0] {
                    DEV_MSG_TYPE_CLIPBOARD => {
                        let mut lb = [0u8; 4];
                        if ctrl_read.read_exact(&mut lb).await.is_err() {
                            break;
                        }
                        let len = u32::from_be_bytes(lb) as usize;
                        if len > 262_144 {
                            break;
                        }
                        let mut data = vec![0u8; len];
                        if ctrl_read.read_exact(&mut data).await.is_err() {
                            break;
                        }
                        *clip_store.write().await = Some(String::from_utf8_lossy(&data).into());
                    }
                    DEV_MSG_TYPE_ACK_CLIPBOARD => {
                        let mut sb = [0u8; 8];
                        if ctrl_read.read_exact(&mut sb).await.is_err() {
                            break;
                        }
                        clip_ack.fetch_max(u64::from_be_bytes(sb), Ordering::SeqCst);
                        clip_notify.notify_waiters();
                    }
                    DEV_MSG_TYPE_UHID_OUTPUT => {
                        let mut hdr = [0u8; 4];
                        if ctrl_read.read_exact(&mut hdr).await.is_err() {
                            break;
                        }
                        let mut sink = vec![0u8; u16::from_be_bytes([hdr[2], hdr[3]]) as usize];
                        if ctrl_read.read_exact(&mut sink).await.is_err() {
                            break;
                        }
                    }
                    other => {
                        warn!(msg_type = other, "unknown scrcpy device message type");
                        break;
                    }
                }
            }
        });

        fwd_guard.disarm();
        let state = Arc::new(ScrcpyStreamState {
            serial: serial.clone(),
            adb: Arc::clone(&self.adb),
            allocation,
            width: Arc::clone(&width),
            height: Arc::clone(&height),
            tx: std::sync::Mutex::new(Some(tx.clone())),
            cached_config: Arc::clone(&cached_config),
            gop_frames: Arc::clone(&gop_frames),
            last_frame_at_ms: Arc::clone(&last_frame_at_ms),
            control_writer: Arc::new(Mutex::new(Some(ctrl_write))),
            inject_events_denied,
            last_clipboard,
            last_clipboard_ack,
            clipboard_ack_notify,
            clipboard_seq: Arc::new(AtomicU64::new(1)),
            clipboard_paste_lock: Mutex::new(()),
            latency: Arc::clone(&latency),
            child: Mutex::new(child),
            reader_task: Mutex::new(None),
            control_reader_task,
            alive: Arc::clone(&alive),
            cleaned_up: AtomicBool::new(false),
        });

        // Insert into the active stream map before starting `reader_task` so an immediate EOF
        // still prunes its exact `scid` slot cleanly without leaving a dead/zombie stream behind.
        self.streams
            .write()
            .await
            .insert(serial.clone(), Arc::clone(&state));

        let (tx_c, w_c, h_c, cfg_c, gop_c, last_frame_c, lat_c) = (
            tx,
            Arc::clone(&width),
            Arc::clone(&height),
            Arc::clone(&cached_config),
            Arc::clone(&gop_frames),
            Arc::clone(&last_frame_at_ms),
            Arc::clone(&latency),
        );
        let streams_c = Arc::clone(&self.streams);
        let state_weak = Arc::downgrade(&state);
        let serial_c = serial;
        let reader_handle = tokio::spawn(async move {
            let mut seq = init_seq;
            let mut hdr = [0u8; 12];
            while video_stream.read_exact(&mut hdr).await.is_ok() {
                match parse_video_packet_header(&hdr) {
                    VideoHeaderPacket::SessionMeta {
                        width: w,
                        height: h,
                        ..
                    } => {
                        if w > 0 && h > 0 {
                            *w_c.write().await = w;
                            *h_c.write().await = h;
                        }
                    }
                    VideoHeaderPacket::FrameMeta {
                        is_config,
                        is_keyframe,
                        payload_size,
                        ..
                    } => {
                        let size = payload_size as usize;
                        if size > MAX_INITIAL_PACKET_BYTES {
                            warn!(
                                payload_size = payload_size,
                                max = MAX_INITIAL_PACKET_BYTES,
                                "scrcpy video packet exceeds maximum allowed size; closing reader"
                            );
                            break;
                        }
                        let t0 = now_ms();
                        let mut payload = vec![0u8; size];
                        if video_stream.read_exact(&mut payload).await.is_err() {
                            break;
                        }
                        seq = seq.wrapping_add(1);
                        let pkt = FramePacket {
                            seq,
                            timestamp_ms: now_ms(),
                            codec: VideoCodecKind::H264,
                            is_config,
                            is_keyframe,
                            width: *w_c.read().await,
                            height: *h_c.read().await,
                            payload: Bytes::from(payload),
                        };
                        if is_config {
                            *cfg_c.write().await = Some(pkt.clone());
                        } else {
                            last_frame_c.store(pkt.timestamp_ms, Ordering::Release);
                            let mut gop = gop_c.write().await;
                            if is_keyframe {
                                gop.clear();
                                gop.push(pkt.clone());
                            } else if !gop.is_empty() && gop.len() < MAX_GOP_PACKETS {
                                gop.push(pkt.clone());
                            }
                        }
                        lat_c.lock().await.record(now_ms().saturating_sub(t0));
                        let _ = tx_c.send(pkt);
                    }
                }
            }
            // P0-1 fix: immediately drop local broadcast sender, remove our matching SCID slot
            // from `streams`, reap child, and remove stale adb forward so any mirror WebSocket
            // receives `RecvError::Closed` immediately and triggers auto-reconnect instead of
            // freezing permanently!
            drop(tx_c);
            alive.store(false, Ordering::Release);
            let removed = {
                let mut map = streams_c.write().await;
                if map
                    .get(&serial_c)
                    .is_some_and(|s| s.allocation.scid == scid)
                {
                    map.remove(&serial_c)
                } else {
                    None
                }
            };
            if let Some(dead) = removed.or_else(|| state_weak.upgrade()) {
                dead.shutdown_from_reader().await;
            }
        });
        *state.reader_task.lock().await = Some(reader_handle);
        Ok(state)
    }

    /// Decodes the full retained GOP (`SPS/PPS + keyframe + deltas`) and extracts the LAST
    /// decoded RGBA frame, preserving the genuine `captured_at_ms` of the last packet.
    ///
    /// Concurrently streams `annex_b` into `ffmpeg` stdin while draining raw RGBA frames from
    /// stdout into a bounded single-frame buffer, preventing Unix pipe deadlocks when the GOP
    /// exceeds the OS pipe buffer (~64 KiB) and bounding peak memory to `2 * frame_bytes`.
    async fn decode_gop_latest_rgba(
        &self,
        annex_b: &[u8],
        width: u32,
        height: u32,
        captured_at_ms: u64,
    ) -> Option<RgbaFrame> {
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if frame_bytes == 0 || annex_b.is_empty() {
            return None;
        }
        let mut child = Command::new(self.ffmpeg_bin.as_ref()?)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;

        let mut stdin = child.stdin.take()?;
        let mut stdout = child.stdout.take()?;

        let write_fut = async {
            let _ = stdin.write_all(annex_b).await;
            let _ = stdin.shutdown().await;
            drop(stdin);
        };

        let read_fut = async {
            let mut latest: Option<Vec<u8>> = None;
            let mut cur = vec![0u8; frame_bytes];
            loop {
                let mut filled = 0usize;
                while filled < frame_bytes {
                    match stdout.read(&mut cur[filled..]).await {
                        Ok(0) => break,
                        Ok(n) => filled += n,
                        Err(_) => return None,
                    }
                }
                if filled == frame_bytes {
                    let prev = latest.get_or_insert_with(|| vec![0u8; frame_bytes]);
                    std::mem::swap(prev, &mut cur);
                } else {
                    break;
                }
            }
            latest
        };

        let decoded = timeout(Duration::from_secs(4), async {
            let (_, last_frame) = tokio::join!(write_fut, read_fut);
            let status = child.wait().await.ok()?;
            if !status.success() {
                return None;
            }
            last_frame
        })
        .await
        .ok()
        .flatten()?;

        Some(RgbaFrame {
            width,
            height,
            captured_at_ms,
            rgba: decoded,
        })
    }

    async fn adb_screencap_rgba(&self, serial: &str) -> Result<RgbaFrame, BackendError> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "exec-out".to_string(),
            "screencap".to_string(),
            "-p".to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        if !out.success || out.stdout.is_empty() {
            return Err(BackendError::Unavailable("adb screencap empty".into()));
        }
        let raw_frame =
            decode_png_to_rgba(&out.stdout, now_ms()).map_err(BackendError::Internal)?;
        let (target_w, target_h) = self
            .canonical_space_dims(serial, raw_frame.width, raw_frame.height)
            .await;
        Ok(resize_rgba_frame(raw_frame, target_w, target_h))
    }

    async fn capture_rgba_internal(
        &self,
        device_id: &str,
        min_timestamp_ms: Option<u64>,
    ) -> Result<RgbaFrame, BackendError> {
        let serial = Self::parse_serial(device_id);
        self.check_device_ready(serial).await?;

        let stream_opt = self.active_stream(serial).await;
        if let Some(stream) = stream_opt
            && stream.is_alive()
        {
            if let Some(min_ts) = min_timestamp_ms {
                let target_ts = now_ms()
                    .max(min_ts)
                    .saturating_add(SCRCPY_POST_ACTION_SETTLE_MS);
                if let Some(mut rx) = stream.subscribe() {
                    let deadline =
                        Instant::now() + Duration::from_millis(SCRCPY_FRESH_FRAME_WAIT_MS);
                    loop {
                        let latest_ts = {
                            stream
                                .gop_frames
                                .read()
                                .await
                                .last()
                                .map(|p| p.timestamp_ms)
                                .unwrap_or(0)
                        };
                        if latest_ts >= target_ts {
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        match timeout(remaining, rx.recv()).await {
                            Ok(Ok(pkt)) if !pkt.is_config && pkt.timestamp_ms >= target_ts => {
                                break;
                            }
                            Ok(Ok(_))
                            | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                                continue;
                            }
                            _ => break,
                        }
                    }
                }
            } else {
                let is_stale = {
                    stream.gop_frames.read().await.last().is_none_or(|p| {
                        now_ms().saturating_sub(p.timestamp_ms) > SCRCPY_BEFORE_MAX_AGE_MS
                    })
                };
                if is_stale && let Some(mut rx) = stream.subscribe() {
                    let deadline = Instant::now() + Duration::from_millis(750);
                    while Instant::now() < deadline {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        match timeout(remaining, rx.recv()).await {
                            Ok(Ok(pkt)) if !pkt.is_config => break,
                            Ok(Ok(_))
                            | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                                continue;
                            }
                            _ => break,
                        }
                    }
                }
            }

            let config_copy = { stream.cached_config.read().await.clone() };
            if let Some(cfg) = config_copy {
                let gop = { stream.gop_frames.read().await.clone() };
                if let Some(last_pkt) = gop.last() {
                    let is_fresh_enough =
                        min_timestamp_ms.is_none_or(|min_ts| last_pkt.timestamp_ms >= min_ts);
                    if is_fresh_enough {
                        let total_len: usize =
                            cfg.payload.len() + gop.iter().map(|p| p.payload.len()).sum::<usize>();
                        let mut annex_b = Vec::with_capacity(total_len);
                        annex_b.extend_from_slice(&cfg.payload);
                        for p in &gop {
                            annex_b.extend_from_slice(&p.payload);
                        }
                        if let Some(frame) = self
                            .decode_gop_latest_rgba(
                                &annex_b,
                                last_pkt.width,
                                last_pkt.height,
                                last_pkt.timestamp_ms,
                            )
                            .await
                        {
                            return Ok(frame);
                        }
                    }
                }
            }
        }

        // Fall back to live adb screencap whenever stream GOP is unavailable or predates `min_timestamp_ms`.
        self.adb_screencap_rgba(serial).await
    }

    async fn probe_power_state_and_cache(&self, serial: &str) -> Option<bool> {
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            ANDROID_POWER_PROBE_SHELL_CMD.to_string(),
        ];
        match timeout(ANDROID_POWER_PROBE_TIMEOUT, self.adb.run_adb(&args)).await {
            Ok(Ok(out)) if out.success => {
                let text = String::from_utf8_lossy(&out.stdout);
                let awake = parse_android_screen_awake(&text)?;
                let now = Instant::now();
                let mut cache = self.power_state_cache.write().await;
                let prev_wake = cache.get(serial).and_then(|s| s.last_wake_sent);
                cache.insert(
                    serial.to_string(),
                    AndroidPowerState {
                        awake,
                        last_checked: now,
                        last_wake_sent: prev_wake,
                    },
                );
                Some(awake)
            }
            _ => None,
        }
    }

    async fn refresh_power_state_if_stale(&self, serial: &str) {
        let now = Instant::now();
        let cached = self.power_state_cache.read().await.get(serial).copied();
        if let Some(st) = cached {
            if st
                .last_wake_sent
                .is_some_and(|w| now.saturating_duration_since(w) < ANDROID_WAKE_COOLDOWN)
            {
                return;
            }
            if now.saturating_duration_since(st.last_checked) < ANDROID_POWER_CACHE_TTL {
                return;
            }
        }
        if let Some(stream) = self.active_stream(serial).await
            && !stream.is_video_quiet(ANDROID_STREAM_QUIET_THRESHOLD_MS)
            && cached.is_none_or(|st| st.awake)
        {
            return;
        }
        let _ = self.probe_power_state_and_cache(serial).await;
    }

    async fn send_wakeup_keycode(
        &self,
        serial: &str,
        stream_opt: Option<&Arc<ScrcpyStreamState>>,
    ) -> Result<&'static str, BackendError> {
        if let Some(stream) = stream_opt
            && stream.is_control_usable()
        {
            let t0 = now_ms();
            if stream
                .send_keycode_tap(ANDROID_KEYCODE_WAKEUP)
                .await
                .is_ok()
                && !stream.inject_events_denied.load(Ordering::Acquire)
            {
                stream
                    .latency
                    .lock()
                    .await
                    .record(now_ms().saturating_sub(t0));
                return Ok("scrcpy");
            }
        }
        self.adb_input_keyevent(serial, ANDROID_KEYCODE_WAKEUP)
            .await?;
        Ok("adb")
    }

    fn spawn_dismiss_non_secure_keyguard(&self, serial: &str) {
        let adb = Arc::clone(&self.adb);
        let serial = serial.to_string();
        tokio::spawn(async move {
            let args = vec![
                "-s".to_string(),
                serial.clone(),
                "shell".to_string(),
                ANDROID_DISMISS_NON_SECURE_KEYGUARD_SHELL_CMD.to_string(),
            ];
            match timeout(ANDROID_DISMISS_KEYGUARD_TIMEOUT, adb.run_adb(&args)).await {
                Ok(Ok(_)) => {
                    debug!(
                        serial = %serial,
                        "checked/dismissed non-secure Android keyguard after wake"
                    );
                }
                Ok(Err(err)) => {
                    debug!(
                        serial = %serial,
                        error = %err,
                        "best-effort non-secure keyguard dismiss failed"
                    );
                }
                Err(_) => {
                    debug!(
                        serial = %serial,
                        "best-effort non-secure keyguard dismiss timed out"
                    );
                }
            }
        });
    }

    async fn ensure_awake(
        &self,
        serial: &str,
        stream_opt: Option<&Arc<ScrcpyStreamState>>,
    ) -> Result<WakeOutcome, BackendError> {
        let cached = self.power_state_cache.read().await.get(serial).copied();
        let (has_stream, stream_is_quiet) = match stream_opt {
            Some(s) if s.is_alive() => (true, s.is_video_quiet(ANDROID_STREAM_QUIET_THRESHOLD_MS)),
            _ => (false, false),
        };
        let is_asleep =
            match decide_power_check(cached, has_stream, stream_is_quiet, Instant::now()) {
                PowerCheckDecision::AssumeAwake => false,
                PowerCheckDecision::KnownAsleep => true,
                PowerCheckDecision::ProbeRequired => {
                    matches!(self.probe_power_state_and_cache(serial).await, Some(false))
                }
            };
        if !is_asleep {
            return Ok(WakeOutcome::AlreadyAwake);
        }

        let transport = self.send_wakeup_keycode(serial, stream_opt).await?;
        let now = Instant::now();
        self.power_state_cache.write().await.insert(
            serial.to_string(),
            AndroidPowerState {
                awake: true,
                last_checked: now,
                last_wake_sent: Some(now),
            },
        );
        self.spawn_dismiss_non_secure_keyguard(serial);
        debug!(
            serial = %serial,
            transport = transport,
            "auto-woke asleep Android screen with KEYCODE_WAKEUP"
        );
        Ok(WakeOutcome::WokeNow)
    }

    async fn inject_key_with_auto_wake(
        &self,
        serial: &str,
        combo: AndroidKeyCombo,
    ) -> Result<&'static str, BackendError> {
        if combo.metastate == AMETA_NONE && combo.keycode == ANDROID_KEYCODE_WAKEUP {
            let was_known_asleep = self
                .power_state_cache
                .read()
                .await
                .get(serial)
                .is_some_and(|st| !st.awake);
            let transport = self.inject_keycode_with_fallback(serial, combo).await?;
            let now = Instant::now();
            self.power_state_cache.write().await.insert(
                serial.to_string(),
                AndroidPowerState {
                    awake: true,
                    last_checked: now,
                    last_wake_sent: Some(now),
                },
            );
            if was_known_asleep {
                self.spawn_dismiss_non_secure_keyguard(serial);
            }
            return Ok(transport);
        }
        if combo.metastate == AMETA_NONE && combo.keycode == ANDROID_KEYCODE_SLEEP {
            let transport = self.inject_keycode_with_fallback(serial, combo).await?;
            self.power_state_cache.write().await.insert(
                serial.to_string(),
                AndroidPowerState {
                    awake: false,
                    last_checked: Instant::now(),
                    last_wake_sent: None,
                },
            );
            return Ok(transport);
        }
        if combo.metastate == AMETA_NONE && combo.keycode == ANDROID_KEYCODE_POWER {
            let transport = self.inject_keycode_with_fallback(serial, combo).await?;
            self.power_state_cache.write().await.remove(serial);
            return Ok(transport);
        }

        let stream_opt = self.active_stream(serial).await;
        if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
            sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
        }
        self.inject_keycode_with_fallback(serial, combo).await
    }

    async fn execute_text_internal(
        &self,
        device_id: &str,
        text: &str,
        skip_ready_when_stream_usable: bool,
    ) -> Result<ActionExecResult, BackendError> {
        if text.is_empty() {
            return Err(BackendError::InvalidInput("text must not be empty".into()));
        }
        if text.len() > SAFE_CLIPBOARD_TEXT_MAX_BYTES {
            return Err(BackendError::InvalidInput(format!(
                "text exceeds maximum safe payload of {SAFE_CLIPBOARD_TEXT_MAX_BYTES} bytes"
            )));
        }

        let serial = Self::parse_serial(device_id);
        let active = self.active_stream(serial).await;
        let has_usable_control = active.as_ref().is_some_and(|s| s.is_control_usable());
        if !(skip_ready_when_stream_usable && has_usable_control) {
            self.check_device_ready(serial).await?;
        }

        let requires_scrcpy_stream = !is_scrcpy_injectable_ascii(text) || text.contains("%s");
        if let Some(ref s) = active
            && s.inject_events_denied.load(Ordering::Acquire)
        {
            if requires_scrcpy_stream {
                return Err(BackendError::Unavailable(
                    ANDROID_OEM_PERMISSION_HINT.to_string(),
                ));
            }
            if self.ensure_awake(serial, active.as_ref()).await? == WakeOutcome::WokeNow {
                sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
            }
            self.adb_input_text(serial, text).await?;
            return Ok(ActionExecResult::ok("adb shell ascii text injected"));
        }

        let stream_opt = match active {
            Some(s) if s.is_control_usable() => Some(s),
            _ if requires_scrcpy_stream => {
                // Auto-start scrcpy stream for non-ASCII/Chinese/multiline/%s/>300B text
                // so AI / REST callers succeed even before opening a mirror window.
                Some(self.ensure_stream(device_id).await?)
            }
            _ => None,
        };
        if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
            sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
        }
        if let Some(stream) = stream_opt {
            if should_use_scrcpy_clipboard_paste(text) {
                stream.paste_via_clipboard_and_ctrl_v(text).await
            } else {
                let t0 = now_ms();
                stream.write_ctrl(&encode_inject_text(text)).await?;
                stream
                    .latency
                    .lock()
                    .await
                    .record(now_ms().saturating_sub(t0));
                Ok(ActionExecResult::ok("scrcpy ascii text injected"))
            }
        } else {
            // Fallback ONLY when no scrcpy control stream is connected; fails closed
            // for non-ASCII, multiline, `%s`, or >300B text.
            self.adb_input_text(serial, text).await?;
            Ok(ActionExecResult::ok("adb shell ascii text injected"))
        }
    }

    async fn probe_display_meta_cached(&self, serial: &str) -> AndroidDisplayMeta {
        if let Some(cached) = self.display_meta_cache.read().await.get(serial).cloned() {
            return cached;
        }
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "shell".to_string(),
            ANDROID_DISPLAY_PROBE_SHELL_CMD.to_string(),
        ];
        match timeout(ANDROID_DISPLAY_PROBE_TIMEOUT, self.adb.run_adb(&args)).await {
            Ok(Ok(out)) if out.success => {
                let text = String::from_utf8_lossy(&out.stdout);
                let dims = parse_android_display_dimensions_px(&text);
                let (brand, manufacturer, os_version) = parse_android_identity_props(&text);
                let meta = AndroidDisplayMeta {
                    width: dims.map(|(w, _)| w),
                    height: dims.map(|(_, h)| h),
                    corner_radii_px: parse_android_display_corner_radii_with_dims_px(&text, dims),
                    brand,
                    manufacturer,
                    os_version,
                };
                self.display_meta_cache
                    .write()
                    .await
                    .insert(serial.to_string(), meta.clone());
                meta
            }
            _ => AndroidDisplayMeta {
                width: None,
                height: None,
                corner_radii_px: [0.0, 0.0, 0.0, 0.0],
                brand: None,
                manufacturer: None,
                os_version: None,
            },
        }
    }
}

#[async_trait]
impl ControlBackend for AndroidBackend {
    fn name(&self) -> &'static str {
        "android"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        if !self.adb.is_available() {
            self.display_meta_cache.write().await.clear();
            self.power_state_cache.write().await.clear();
            let prev: Vec<String> = {
                let mut guard = self
                    .last_discovered_serials
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                guard.drain().collect()
            };
            evict_android_probe_snapshots(prev.iter().map(String::as_str));
            return Vec::new();
        }
        let args = vec!["devices".to_string(), "-l".to_string()];
        let Ok(out) = self.adb.run_adb(&args).await else {
            return Vec::new();
        };
        let has_scrcpy = self.scrcpy_jar.is_some();
        let parsed = parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout));

        // Evict cached display metadata, power state, and probe snapshots for disconnected serials immediately.
        let present_serials: HashSet<String> = parsed.iter().map(|d| d.serial.clone()).collect();
        let disconnected_serials: Vec<String> = {
            let mut guard = self
                .last_discovered_serials
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let gone: Vec<String> = guard.difference(&present_serials).cloned().collect();
            *guard = present_serials;
            gone
        };
        evict_android_probe_snapshots(disconnected_serials.iter().map(String::as_str));

        let ready_serials: HashSet<&str> = parsed
            .iter()
            .filter(|d| d.state == ConnectionState::Ready)
            .map(|d| d.serial.as_str())
            .collect();
        {
            let mut cache = self.display_meta_cache.write().await;
            cache.retain(|serial, _| ready_serials.contains(serial.as_str()));
        }
        {
            let mut cache = self.power_state_cache.write().await;
            cache.retain(|serial, _| ready_serials.contains(serial.as_str()));
        }

        // Probe cold ready devices concurrently (cached steady-state hits are O(1) with zero adb exec).
        let futs = parsed.into_iter().map(|d| async move {
            let ready = d.state == ConnectionState::Ready;
            let meta = if ready {
                let (m, _) = tokio::join!(
                    self.probe_display_meta_cached(&d.serial),
                    self.refresh_power_state_if_stale(&d.serial)
                );
                Some(m)
            } else {
                None
            };
            let phys_w = meta.as_ref().and_then(|m| m.width).unwrap_or(1080);
            let phys_h = meta.as_ref().and_then(|m| m.height).unwrap_or(2400);
            let (width, height) = if ready {
                self.canonical_space_dims(&d.serial, phys_w, phys_h).await
            } else {
                (phys_w, phys_h)
            };
            let display_corner_radii_px = meta.as_ref().map(|m| {
                scale_corner_radii_for_stream(m.corner_radii_px, phys_w, phys_h, width, height)
            });
            let (stream_active, inject_events_denied) = if ready {
                let streams = self.streams.read().await;
                match streams.get(&d.serial) {
                    Some(s) => (s.is_alive(), s.inject_events_denied.load(Ordering::Acquire)),
                    None => (false, false),
                }
            } else {
                (false, false)
            };
            let awake = if ready {
                self.power_state_cache
                    .read()
                    .await
                    .get(&d.serial)
                    .map(|p| p.awake)
            } else {
                None
            };
            record_android_probe_snapshot(AndroidProbeSnapshot {
                serial: d.serial.clone(),
                model: d.model.clone(),
                brand: meta.as_ref().and_then(|m| m.brand.clone()),
                manufacturer: meta.as_ref().and_then(|m| m.manufacturer.clone()),
                os_version: meta.as_ref().and_then(|m| m.os_version.clone()),
                state: d.state,
                raw_state: d.raw_state.clone(),
                has_scrcpy_jar: has_scrcpy,
                inject_events_denied,
                awake,
                stream_active,
                updated_at_ms: now_ms(),
            });
            DeviceDescriptor {
                id: format!("android:{}", d.serial),
                name: d.model,
                platform: Platform::Android,
                target_kind: TargetKind::AttachedPhone,
                state: d.state,
                is_mock: false,
                width,
                height,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: ready && has_scrcpy,
                    screenshot_rgba: ready,
                    ui_tree: ready,
                    touch: ready && has_scrcpy,
                    pointer: ready && has_scrcpy,
                    keyboard: ready && has_scrcpy,
                    text_input: ready && has_scrcpy,
                    launch_app: ready,
                    clipboard_readback: ready && has_scrcpy,
                    human_preemption: true,
                },
                detail: if !ready {
                    Some(format!("adb state: {}", d.raw_state))
                } else if !has_scrcpy {
                    Some("scrcpy-server jar not found".into())
                } else if inject_events_denied {
                    Some(ANDROID_OEM_PERMISSION_HINT.to_string())
                } else {
                    None
                },
                display_corner_radii_px,
            }
        });
        futures_util::future::join_all(futs).await
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let stream = self.ensure_stream(device_id).await?;
        let rx = stream.subscribe().ok_or_else(|| {
            BackendError::Unavailable(format!(
                "scrcpy stream for {device_id} closed during startup"
            ))
        })?;
        let initial_config = stream.cached_config.read().await.clone();
        let initial_keyframe = stream.gop_frames.read().await.first().cloned();
        Ok(StreamHandle {
            rx,
            width: *stream.width.read().await,
            height: *stream.height.read().await,
            codec: VideoCodecKind::H264,
            initial_config,
            initial_keyframe,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        let serial = Self::parse_serial(device_id);
        self.pointer_starts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(serial);
        let serial_lock = self.serial_lock(serial).await;
        let _guard = serial_lock.lock().await;
        let stream = { self.streams.write().await.remove(serial) };
        if let Some(stream) = stream {
            stream.shutdown().await;
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        self.pointer_starts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        let streams: Vec<_> = { self.streams.write().await.drain().map(|(_, s)| s).collect() };
        let count = streams.len();
        for stream in streams {
            stream.shutdown().await;
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        self.capture_rgba_internal(device_id, None).await
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        self.capture_rgba_internal(device_id, Some(min_timestamp_ms))
            .await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        let serial = Self::parse_serial(device_id);
        self.check_device_ready(serial).await?;
        let args = vec![
            "-s".to_string(),
            serial.to_string(),
            "exec-out".to_string(),
            "uiautomator".to_string(),
            "dump".to_string(),
            "/dev/tty".to_string(),
        ];
        let out = self.adb.run_adb(&args).await?;
        let nodes = parse_uiautomator_xml(&String::from_utf8_lossy(&out.stdout));
        let meta = self.probe_display_meta_cached(serial).await;
        if let (Some(phys_w), Some(phys_h)) = (meta.width, meta.height) {
            let (target_w, target_h) = self.canonical_space_dims(serial, phys_w, phys_h).await;
            return Ok(scale_ui_nodes_to_space(
                nodes, phys_w, phys_h, target_w, target_h,
            ));
        }
        Ok(nodes)
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let serial = Self::parse_serial(device_id);
        let t0 = now_ms();
        match event {
            HumanInputEvent::KeyPress { key } => {
                let combo = map_key_to_android_key_combo(key).ok_or_else(|| {
                    BackendError::InvalidInput(format!("unsupported android key: {key}"))
                })?;
                self.inject_key_with_auto_wake(serial, combo).await?;
                Ok(())
            }
            HumanInputEvent::PointerDown { x, y } => {
                let stream_opt = match self.active_stream(serial).await {
                    Some(s) => Some(s),
                    None => self.ensure_stream(device_id).await.ok(),
                };
                if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
                    // Consume the blind wake-up click cleanly so we never ghost-tap an unseen app
                    // behind the black screen; subsequent Move/Up for this gesture are also ignored.
                    self.pointer_starts
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(
                            serial.to_string(),
                            AndroidPointerDragStart {
                                x: *x,
                                y: *y,
                                started_at_ms: now_ms(),
                                fallback_mode: false,
                                consumed_for_wake: true,
                            },
                        );
                    return Ok(());
                }
                let mut used_scrcpy = false;
                if let Some(ref stream) = stream_opt
                    && stream.is_control_usable()
                    && stream
                        .send_touch(AMOTION_EVENT_ACTION_DOWN, *x, *y, true)
                        .await
                        .is_ok()
                {
                    used_scrcpy = true;
                    stream
                        .latency
                        .lock()
                        .await
                        .record(now_ms().saturating_sub(t0));
                }
                if !used_scrcpy {
                    self.check_device_ready(serial).await?;
                }
                self.pointer_starts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(
                        serial.to_string(),
                        AndroidPointerDragStart {
                            x: *x,
                            y: *y,
                            started_at_ms: now_ms(),
                            fallback_mode: !used_scrcpy,
                            consumed_for_wake: false,
                        },
                    );
                Ok(())
            }
            HumanInputEvent::PointerMove { x, y } => {
                let pointer_state = self
                    .pointer_starts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(serial)
                    .copied();
                if pointer_state.is_some_and(|st| st.consumed_for_wake || st.fallback_mode) {
                    return Ok(());
                }
                if let Some(stream) = self.active_stream(serial).await
                    && stream.is_control_usable()
                {
                    if stream
                        .send_touch(AMOTION_EVENT_ACTION_MOVE, *x, *y, true)
                        .await
                        .is_ok()
                    {
                        stream
                            .latency
                            .lock()
                            .await
                            .record(now_ms().saturating_sub(t0));
                        return Ok(());
                    }
                    // Control socket dropped mid-drag: switch cleanly to adb fallback on PointerUp.
                    if let Some(st) = self
                        .pointer_starts
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get_mut(serial)
                    {
                        st.fallback_mode = true;
                    }
                    return Ok(());
                }
                Ok(())
            }
            HumanInputEvent::PointerUp { x, y } => {
                let start = self
                    .pointer_starts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(serial);
                if start.is_some_and(|st| st.consumed_for_wake) {
                    return Ok(());
                }
                let stream_opt = self.active_stream(serial).await;
                let fallback_needed = start.is_some_and(|st| st.fallback_mode);
                if !fallback_needed
                    && let Some(ref stream) = stream_opt
                    && stream.is_control_usable()
                    && stream
                        .send_touch(AMOTION_EVENT_ACTION_UP, *x, *y, false)
                        .await
                        .is_ok()
                {
                    stream
                        .latency
                        .lock()
                        .await
                        .record(now_ms().saturating_sub(t0));
                    return Ok(());
                }
                let stream_dims = match stream_opt {
                    Some(ref s) => Some((*s.width.read().await, *s.height.read().await)),
                    None => None,
                };
                let (px2, py2) = self
                    .stream_to_physical_coords(serial, *x, *y, stream_dims)
                    .await;
                if let Some(st) = start
                    && (st.x - *x).abs() + (st.y - *y).abs() >= 18
                {
                    let (px1, py1) = self
                        .stream_to_physical_coords(serial, st.x, st.y, stream_dims)
                        .await;
                    let dur = now_ms().saturating_sub(st.started_at_ms).clamp(80, 600) as u32;
                    self.adb_input_swipe(serial, px1, py1, px2, py2, dur)
                        .await?;
                } else {
                    self.adb_input_tap(serial, px2, py2).await?;
                }
                Ok(())
            }
        }
    }

    async fn inject_human_text(&self, device_id: &str, text: &str) -> Result<(), BackendError> {
        let res = self.execute_text_internal(device_id, text, true).await?;
        if res.unknown_outcome {
            return Err(BackendError::Unavailable(format!(
                "android text injection outcome unknown: {}",
                res.detail
            )));
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let serial = Self::parse_serial(device_id);
        if let Action::Text { text } = action {
            return self.execute_text_internal(device_id, text, false).await;
        }
        self.check_device_ready(serial).await?;

        match action {
            Action::LaunchApp { app_id } => {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid package name: {app_id}"
                    )));
                }
                let stream_opt = self.active_stream(serial).await;
                if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
                    sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
                }
                let args = vec![
                    "-s".to_string(),
                    serial.to_string(),
                    "shell".to_string(),
                    "monkey".to_string(),
                    "-p".to_string(),
                    app_id.clone(),
                    "-c".to_string(),
                    "android.intent.category.LAUNCHER".to_string(),
                    "1".to_string(),
                ];
                let out = self.adb.run_adb(&args).await?;
                if !out.success {
                    return Err(BackendError::Unavailable(format!(
                        "launch_app failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    )));
                }
                Ok(ActionExecResult::ok(format!("launched {app_id}")))
            }
            Action::Key { key } => {
                let combo = map_key_to_android_key_combo(key).ok_or_else(|| {
                    BackendError::InvalidInput(format!("unsupported android key: {key}"))
                })?;
                let transport = self.inject_key_with_auto_wake(serial, combo).await?;
                if transport == "scrcpy" {
                    Ok(ActionExecResult::ok(format!(
                        "scrcpy keycode {} injected",
                        combo.keycode
                    )))
                } else {
                    Ok(ActionExecResult::ok(format!(
                        "adb keyevent {} injected",
                        combo.keycode
                    )))
                }
            }
            Action::Home => {
                let transport = self
                    .inject_key_with_auto_wake(serial, AndroidKeyCombo::plain(ANDROID_KEYCODE_HOME))
                    .await?;
                if transport == "scrcpy" {
                    Ok(ActionExecResult::ok("scrcpy home injected"))
                } else {
                    Ok(ActionExecResult::ok("adb home injected"))
                }
            }
            Action::Back => {
                let transport = self
                    .inject_key_with_auto_wake(serial, AndroidKeyCombo::plain(ANDROID_KEYCODE_BACK))
                    .await?;
                if transport == "scrcpy" {
                    Ok(ActionExecResult::ok("scrcpy back injected"))
                } else {
                    Ok(ActionExecResult::ok("adb back injected"))
                }
            }
            Action::Text { .. } => unreachable!("handled above"),
            Action::Tap { x, y } => {
                let stream_opt = match self.active_stream(serial).await {
                    Some(s) => Some(s),
                    None => self.ensure_stream(device_id).await.ok(),
                };
                if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
                    sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
                }
                if let Some(ref stream) = stream_opt
                    && stream.is_control_usable()
                    && stream
                        .send_touch(AMOTION_EVENT_ACTION_DOWN, *x, *y, true)
                        .await
                        .is_ok()
                {
                    sleep(Duration::from_millis(25)).await;
                    if stream
                        .send_touch(AMOTION_EVENT_ACTION_UP, *x, *y, false)
                        .await
                        .is_ok()
                        && !stream.inject_events_denied.load(Ordering::Acquire)
                    {
                        return Ok(ActionExecResult::ok("scrcpy tap injected"));
                    }
                }
                let stream_dims = match stream_opt {
                    Some(ref s) => Some((*s.width.read().await, *s.height.read().await)),
                    None => None,
                };
                let (px, py) = self
                    .stream_to_physical_coords(serial, *x, *y, stream_dims)
                    .await;
                self.adb_input_tap(serial, px, py).await?;
                Ok(ActionExecResult::ok("adb tap injected"))
            }
            Action::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => {
                let stream_opt = match self.active_stream(serial).await {
                    Some(s) => Some(s),
                    None => self.ensure_stream(device_id).await.ok(),
                };
                if self.ensure_awake(serial, stream_opt.as_ref()).await? == WakeOutcome::WokeNow {
                    sleep(ANDROID_POST_WAKE_ACTION_DELAY).await;
                }
                if let Some(ref stream) = stream_opt
                    && stream.is_control_usable()
                {
                    let steps = ((*duration_ms / 16).clamp(4, 30)) as i32;
                    let delay = Duration::from_millis((*duration_ms as u64 / steps as u64).max(5));
                    let mut ok = stream
                        .send_touch(AMOTION_EVENT_ACTION_DOWN, *x1, *y1, true)
                        .await
                        .is_ok();
                    if ok {
                        for i in 1..=steps {
                            sleep(delay).await;
                            let nx = x1 + (x2 - x1) * i / steps;
                            let ny = y1 + (y2 - y1) * i / steps;
                            if stream
                                .send_touch(AMOTION_EVENT_ACTION_MOVE, nx, ny, true)
                                .await
                                .is_err()
                            {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok
                        && stream
                            .send_touch(AMOTION_EVENT_ACTION_UP, *x2, *y2, false)
                            .await
                            .is_ok()
                        && !stream.inject_events_denied.load(Ordering::Acquire)
                    {
                        return Ok(ActionExecResult::ok("scrcpy swipe injected"));
                    }
                }
                let stream_dims = match stream_opt {
                    Some(ref s) => Some((*s.width.read().await, *s.height.read().await)),
                    None => None,
                };
                let (px1, py1) = self
                    .stream_to_physical_coords(serial, *x1, *y1, stream_dims)
                    .await;
                let (px2, py2) = self
                    .stream_to_physical_coords(serial, *x2, *y2, stream_dims)
                    .await;
                self.adb_input_swipe(serial, px1, py1, px2, py2, *duration_ms)
                    .await?;
                Ok(ActionExecResult::ok("adb swipe injected"))
            }
        }
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        let serial = Self::parse_serial(device_id);
        if let Some(stream) = self.streams.read().await.get(serial).cloned() {
            stream.latency.lock().await.stats()
        } else {
            LatencyStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android_protocol::{
        AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP, ANDROID_KEYCODE_A, ANDROID_KEYCODE_X,
        ANDROID_KEYCODE_Z, map_key_to_android_keycode,
    };

    #[test]
    fn builds_windows_adb_and_scrcpy_candidate_paths() {
        let adb_paths = windows_adb_candidate_paths(
            Some(r"C:\Users\dev\AppData\Local"),
            Some(r"C:\Users\dev"),
            Some(r"D:\AndroidSdk"),
            None,
        );
        assert!(adb_paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("Android") && s.contains("Sdk") && s.ends_with("adb.exe")
        }));
        assert!(adb_paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("D:") && s.contains("platform-tools") && s.ends_with("adb.exe")
        }));

        let scrcpy_paths = windows_scrcpy_server_candidate_paths(
            Some(Path::new(r"C:\tools\scrcpy")),
            Some(Path::new(
                r"C:\Users\dev\AppData\Local\Android\Sdk\platform-tools",
            )),
            Some(r"C:\Users\dev"),
            Some(r"C:\Program Files"),
            Some(r"C:\ProgramData"),
        );
        assert!(scrcpy_paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("scrcpy") && s.ends_with("scrcpy-server")
        }));
        assert!(scrcpy_paths.iter().any(|p| {
            let s = p.to_string_lossy();
            s.contains("scoop") && s.ends_with("scrcpy-server")
        }));
    }

    #[test]
    fn scid_port_allocator_guarantees_unique_nonzero_31bit_scids_and_ports() {
        let alloc = Arc::new(ScidPortAllocator::new());
        let mut reservations = Vec::new();
        let mut scids = HashSet::new();
        let mut ports = HashSet::new();
        for _ in 0..32 {
            let r = alloc.allocate().expect("allocate unique scid+port");
            assert_ne!(r.scid, 0, "SCID must be non-zero");
            assert!(r.scid <= 0x7fff_ffff, "SCID must fit in 31 bits");
            assert_ne!(r.local_port, 0, "local port must be non-zero");
            assert!(scids.insert(r.scid), "SCID collision detected");
            assert!(ports.insert(r.local_port), "port collision detected");
            reservations.push(r);
        }
        assert_eq!(alloc.active_counts(), (32, 32));
        drop(reservations);
        assert_eq!(alloc.active_counts(), (0, 0));
    }

    struct MockScrcpyProcess {
        killed: Arc<AtomicBool>,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
    }

    #[async_trait]
    impl ScrcpyProcess for MockScrcpyProcess {
        async fn kill(&mut self) {
            self.killed.store(true, Ordering::SeqCst);
            let _ = self.shutdown_tx.send(true);
        }

        fn try_kill_sync(&mut self) {
            self.killed.store(true, Ordering::SeqCst);
            let _ = self.shutdown_tx.send(true);
        }
    }

    impl Drop for MockScrcpyProcess {
        fn drop(&mut self) {
            self.try_kill_sync();
        }
    }

    #[derive(Clone, Debug)]
    struct ForwardRecord {
        serial: String,
        local_port: u16,
        abstract_socket: String,
    }

    #[derive(Clone, Debug)]
    struct SpawnRecord {
        serial: String,
        scid: u32,
        local_port: u16,
        killed: Arc<AtomicBool>,
        control_bytes_received: Arc<AtomicU64>,
        control_frames: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    struct MockAdbRunner {
        serials: Vec<String>,
        accept_delay: Duration,
        oversized_initial_payload_size: Option<u32>,
        forwards: Mutex<Vec<ForwardRecord>>,
        removals: Mutex<Vec<Vec<String>>>,
        sync_removals: std::sync::Mutex<Vec<(String, u16)>>,
        shell_commands: Mutex<Vec<Vec<String>>>,
        listeners: Mutex<HashMap<(String, u16), tokio::net::TcpListener>>,
        spawns: Mutex<HashMap<String, SpawnRecord>>,
        power_dumpsys_stdout: Mutex<HashMap<String, String>>,
        pause_video: Arc<AtomicBool>,
        devices_list_calls: AtomicU64,
    }

    impl MockAdbRunner {
        fn new(serials: Vec<String>) -> Self {
            Self {
                serials,
                accept_delay: Duration::ZERO,
                oversized_initial_payload_size: None,
                forwards: Mutex::new(Vec::new()),
                removals: Mutex::new(Vec::new()),
                sync_removals: std::sync::Mutex::new(Vec::new()),
                shell_commands: Mutex::new(Vec::new()),
                listeners: Mutex::new(HashMap::new()),
                spawns: Mutex::new(HashMap::new()),
                power_dumpsys_stdout: Mutex::new(HashMap::new()),
                pause_video: Arc::new(AtomicBool::new(false)),
                devices_list_calls: AtomicU64::new(0),
            }
        }

        fn with_accept_delay(mut self, accept_delay: Duration) -> Self {
            self.accept_delay = accept_delay;
            self
        }

        fn with_oversized_initial_payload_size(mut self, size: u32) -> Self {
            self.oversized_initial_payload_size = Some(size);
            self
        }
    }

    fn build_fake_scrcpy_session_meta(width: u32, height: u32) -> [u8; 12] {
        let mut h = [0u8; 12];
        h[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        h[4..8].copy_from_slice(&width.to_be_bytes());
        h[8..12].copy_from_slice(&height.to_be_bytes());
        h
    }

    fn build_fake_scrcpy_frame(flags: u64, pts: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&(flags | pts).to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[async_trait]
    impl AdbRunner for MockAdbRunner {
        fn is_available(&self) -> bool {
            true
        }

        async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError> {
            // `adb devices -l`
            if args.first().map(String::as_str) == Some("devices") {
                self.devices_list_calls.fetch_add(1, Ordering::SeqCst);
                let mut out = String::from("List of devices attached\n");
                for (idx, s) in self.serials.iter().enumerate() {
                    out.push_str(&format!(
                        "{s}\tdevice product:mock model:Android_Phone_{} transport_id:{}\n",
                        idx + 1,
                        idx + 1
                    ));
                }
                return Ok(AdbOutput {
                    success: true,
                    stdout: out.into_bytes(),
                    stderr: Vec::new(),
                });
            }

            // `adb -s <serial> <subcmd> ...`
            if args.len() >= 3 && args[0] == "-s" {
                let serial = &args[1];
                match args[2].as_str() {
                    "push" => {
                        return Ok(AdbOutput {
                            success: true,
                            stdout: b"pushed\n".to_vec(),
                            stderr: Vec::new(),
                        });
                    }
                    "shell" => {
                        self.shell_commands.lock().await.push(args.to_vec());
                        if args.get(3).map(String::as_str) == Some(ANDROID_POWER_PROBE_SHELL_CMD)
                            && let Some(stdout) =
                                self.power_dumpsys_stdout.lock().await.get(serial).cloned()
                        {
                            return Ok(AdbOutput {
                                success: true,
                                stdout: stdout.into_bytes(),
                                stderr: Vec::new(),
                            });
                        }
                        return Ok(AdbOutput {
                            success: true,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                    "forward" if args.get(3).map(String::as_str) == Some("--remove") => {
                        self.removals.lock().await.push(args.to_vec());
                        if let Some(port_str) = args.get(4).and_then(|s| s.strip_prefix("tcp:"))
                            && let Ok(port) = port_str.parse::<u16>()
                        {
                            self.listeners.lock().await.remove(&(serial.clone(), port));
                        }
                        return Ok(AdbOutput {
                            success: true,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                    "forward" if args.len() >= 5 => {
                        let port: u16 = args[3]
                            .strip_prefix("tcp:")
                            .and_then(|p| p.parse().ok())
                            .ok_or_else(|| {
                            BackendError::InvalidInput(format!("bad forward arg: {}", args[3]))
                        })?;
                        let abstract_socket = args[4].clone();
                        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
                            .await
                            .map_err(|e| {
                                BackendError::Unavailable(format!(
                                    "mock adb forward bind failed on port {port}: {e}"
                                ))
                            })?;
                        self.listeners
                            .lock()
                            .await
                            .insert((serial.clone(), port), listener);
                        self.forwards.lock().await.push(ForwardRecord {
                            serial: serial.clone(),
                            local_port: port,
                            abstract_socket,
                        });
                        return Ok(AdbOutput {
                            success: true,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        });
                    }
                    _ => {}
                }
            }

            Ok(AdbOutput {
                success: false,
                stdout: Vec::new(),
                stderr: format!("unsupported mock adb args: {args:?}").into_bytes(),
            })
        }

        async fn spawn_scrcpy_server(
            &self,
            serial: &str,
            scid: u32,
            local_port: u16,
            server_args: &[String],
        ) -> Result<Box<dyn ScrcpyProcess>, BackendError> {
            let expected_scid_arg = format!("scid={scid:08x}");
            assert!(
                server_args.iter().any(|a| a == &expected_scid_arg),
                "server_args missing {expected_scid_arg}: {server_args:?}"
            );

            let listener = self
                .listeners
                .lock()
                .await
                .remove(&(serial.to_string(), local_port))
                .ok_or_else(|| {
                    BackendError::Unavailable(format!(
                        "missing mock forward listener for {serial}:{local_port}"
                    ))
                })?;

            let killed = Arc::new(AtomicBool::new(false));
            let control_bytes_received = Arc::new(AtomicU64::new(0));
            let control_frames = Arc::new(Mutex::new(Vec::new()));
            let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

            self.spawns.lock().await.insert(
                serial.to_string(),
                SpawnRecord {
                    serial: serial.to_string(),
                    scid,
                    local_port,
                    killed: Arc::clone(&killed),
                    control_bytes_received: Arc::clone(&control_bytes_received),
                    control_frames: Arc::clone(&control_frames),
                },
            );

            let serial_owned = serial.to_string();
            let ctrl_counter = Arc::clone(&control_bytes_received);
            let ctrl_frames = Arc::clone(&control_frames);
            let accept_delay = self.accept_delay;
            let oversized_payload = self.oversized_initial_payload_size;
            let pause_video = Arc::clone(&self.pause_video);
            tokio::spawn(async move {
                use crate::android_protocol::{
                    PACKET_FLAG_CONFIG, PACKET_FLAG_KEY_FRAME, VIDEO_CODEC_ID_H264,
                };

                if !accept_delay.is_zero() {
                    let ready_at = Instant::now() + accept_delay;
                    while Instant::now() < ready_at {
                        let rem = ready_at.saturating_duration_since(Instant::now());
                        tokio::select! {
                            res = shutdown_rx.changed() => {
                                if res.is_err() || *shutdown_rx.borrow() {
                                    return;
                                }
                            }
                            accepted = listener.accept() => {
                                // Simulate adb forward closing early before scrcpy-server binds
                                drop(accepted);
                            }
                            _ = sleep(rem) => break,
                        }
                    }
                }

                let Ok((mut video, _)) = listener.accept().await else {
                    return;
                };
                // Dummy byte + 64B device meta + 4B "h264" codec id
                if video.write_all(&[0u8]).await.is_err() {
                    return;
                }
                let Ok((mut control, _)) = listener.accept().await else {
                    return;
                };
                let mut dev_meta = [0u8; DEVICE_NAME_FIELD_LENGTH];
                let label = format!("Mock-{serial_owned}");
                let n = label.len().min(DEVICE_NAME_FIELD_LENGTH);
                dev_meta[..n].copy_from_slice(&label.as_bytes()[..n]);
                if video.write_all(&dev_meta).await.is_err() {
                    return;
                }
                if video
                    .write_all(&VIDEO_CODEC_ID_H264.to_be_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
                if video
                    .write_all(&build_fake_scrcpy_session_meta(1080, 2400))
                    .await
                    .is_err()
                {
                    return;
                }
                if let Some(bad_size) = oversized_payload {
                    // Emit only the 12-byte FrameMeta header advertising an oversized payload
                    // (zero body bytes written) so ensure_stream MUST reject before allocation.
                    let mut hdr = [0u8; 12];
                    hdr[0..8].copy_from_slice(&PACKET_FLAG_CONFIG.to_be_bytes());
                    hdr[8..12].copy_from_slice(&bad_size.to_be_bytes());
                    let _ = video.write_all(&hdr).await;
                    let _ = shutdown_rx.changed().await;
                    return;
                }
                let cfg_payload = format!("CFG:{serial_owned}:{scid:08x}");
                if video
                    .write_all(&build_fake_scrcpy_frame(
                        PACKET_FLAG_CONFIG,
                        0,
                        cfg_payload.as_bytes(),
                    ))
                    .await
                    .is_err()
                {
                    return;
                }

                // Spawn scrcpy 5.0.1 ControlMessageReader loopback parser & ACK responder
                let mut ctrl_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    use crate::android_protocol::{
                        CTRL_TYPE_BACK_OR_SCREEN_ON, CTRL_TYPE_GET_CLIPBOARD,
                        CTRL_TYPE_INJECT_KEYCODE, CTRL_TYPE_INJECT_SCROLL_EVENT,
                        CTRL_TYPE_INJECT_TEXT, CTRL_TYPE_INJECT_TOUCH_EVENT,
                        CTRL_TYPE_SET_CLIPBOARD, CTRL_TYPE_SET_DISPLAY_POWER,
                    };

                    async fn read_one_control_frame(
                        stream: &mut TcpStream,
                    ) -> std::io::Result<Vec<u8>> {
                        let mut ty = [0u8; 1];
                        stream.read_exact(&mut ty).await?;
                        let mut frame = vec![ty[0]];
                        match ty[0] {
                            CTRL_TYPE_INJECT_KEYCODE => {
                                let mut rest = [0u8; 13];
                                stream.read_exact(&mut rest).await?;
                                frame.extend_from_slice(&rest);
                            }
                            CTRL_TYPE_INJECT_TEXT => {
                                let mut len_buf = [0u8; 4];
                                stream.read_exact(&mut len_buf).await?;
                                frame.extend_from_slice(&len_buf);
                                let len = u32::from_be_bytes(len_buf) as usize;
                                let mut body = vec![0u8; len];
                                stream.read_exact(&mut body).await?;
                                frame.extend_from_slice(&body);
                            }
                            CTRL_TYPE_INJECT_TOUCH_EVENT => {
                                let mut rest = [0u8; 31];
                                stream.read_exact(&mut rest).await?;
                                frame.extend_from_slice(&rest);
                            }
                            CTRL_TYPE_INJECT_SCROLL_EVENT => {
                                let mut rest = [0u8; 20];
                                stream.read_exact(&mut rest).await?;
                                frame.extend_from_slice(&rest);
                            }
                            CTRL_TYPE_BACK_OR_SCREEN_ON
                            | CTRL_TYPE_SET_DISPLAY_POWER
                            | CTRL_TYPE_GET_CLIPBOARD => {
                                let mut rest = [0u8; 1];
                                stream.read_exact(&mut rest).await?;
                                frame.extend_from_slice(&rest);
                            }
                            CTRL_TYPE_SET_CLIPBOARD => {
                                let mut hdr = [0u8; 13]; // seq(8) + paste(1) + len(4)
                                stream.read_exact(&mut hdr).await?;
                                frame.extend_from_slice(&hdr);
                                let len = u32::from_be_bytes([hdr[9], hdr[10], hdr[11], hdr[12]])
                                    as usize;
                                let mut body = vec![0u8; len];
                                stream.read_exact(&mut body).await?;
                                frame.extend_from_slice(&body);
                            }
                            other => {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    format!("unexpected control message type: {other}"),
                                ));
                            }
                        }
                        Ok(frame)
                    }

                    loop {
                        tokio::select! {
                            res = ctrl_shutdown.changed() => {
                                if res.is_err() || *ctrl_shutdown.borrow() {
                                    break;
                                }
                            }
                            frame_res = read_one_control_frame(&mut control) => match frame_res {
                                Err(_) => break,
                                Ok(frame) => {
                                    ctrl_counter.fetch_add(frame.len() as u64, Ordering::SeqCst);
                                    if frame[0] == CTRL_TYPE_SET_CLIPBOARD && frame.len() >= 14 {
                                        let seq = u64::from_be_bytes(
                                            frame[1..9].try_into().unwrap(),
                                        );
                                        if seq != 0 {
                                            let mut ack = [0u8; 9];
                                            ack[0] = DEV_MSG_TYPE_ACK_CLIPBOARD;
                                            ack[1..9].copy_from_slice(&seq.to_be_bytes());
                                            if control.write_all(&ack).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                    ctrl_frames.lock().await.push(frame);
                                }
                            }
                        }
                    }
                });

                // Stream tagged keyframes until killed (pauses when `pause_video` is set to simulate sleep)
                let mut frame_idx = 0u64;
                loop {
                    if pause_video.load(Ordering::Acquire) {
                        tokio::select! {
                            res = shutdown_rx.changed() => {
                                if res.is_err() || *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                            _ = sleep(Duration::from_millis(15)) => continue,
                        }
                    }
                    frame_idx += 1;
                    let payload = format!("KF:{serial_owned}:{frame_idx}");
                    let frame = build_fake_scrcpy_frame(
                        PACKET_FLAG_KEY_FRAME,
                        frame_idx,
                        payload.as_bytes(),
                    );
                    tokio::select! {
                        res = shutdown_rx.changed() => {
                            if res.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        write_res = video.write_all(&frame) => {
                            if write_res.is_err() {
                                break;
                            }
                        }
                    }
                    tokio::select! {
                        res = shutdown_rx.changed() => {
                            if res.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = sleep(Duration::from_millis(25)) => {}
                    }
                }
            });

            Ok(Box::new(MockScrcpyProcess {
                killed,
                shutdown_tx,
            }))
        }

        fn remove_forward_sync(&self, serial: &str, local_port: u16) {
            if let Ok(mut guard) = self.sync_removals.lock() {
                guard.push((serial.to_string(), local_port));
            }
        }
    }

    /// Deterministic 10-concurrent-Android harness (pure Rust, zero physical devices, Ubuntu/macOS/Windows):
    /// - Starts 10 Android serials simultaneously
    /// - Proves 10 collision-free distinct `(scid, local_port)` pairs & abstract sockets
    /// - Proves each stream delivers only its own serial's H.264 packets
    /// - Tears down serial #3 and proves ONLY serial #3's forward is removed and child killed,
    ///   while the other 9 concurrent Android streams continue streaming and accepting touch input!
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ten_concurrent_android_streams_unique_scid_port_and_isolated_teardown() {
        let serials: Vec<String> = (1..=10).map(|i| format!("ANDROID-SER-{i:02}")).collect();
        let runner = Arc::new(MockAdbRunner::new(serials.clone()));
        let backend = Arc::new(AndroidBackend::with_adb_runner(
            "node-10android",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        ));

        // Discover all 10 Android devices
        let discovered = backend.discover().await;
        assert_eq!(discovered.len(), 10);
        assert!(discovered.iter().all(|d| d.capabilities.video_stream));

        // Start all 10 Android streams CONCURRENTLY
        let start_futs = serials.iter().map(|s| {
            let b = Arc::clone(&backend);
            let dev_id = format!("android:{s}");
            async move {
                let handle = b.start_stream(&dev_id).await.expect("start_stream ok");
                (dev_id, handle)
            }
        });
        let mut handles: Vec<(String, StreamHandle)> = futures_util::future::join_all(start_futs)
            .await
            .into_iter()
            .collect();
        assert_eq!(handles.len(), 10);

        // Verify 10 distinct non-zero 31-bit SCIDs & 10 distinct local TCP ports
        let allocs = backend.active_stream_allocations().await;
        assert_eq!(allocs.len(), 10);
        assert_eq!(backend.allocator.active_counts(), (10, 10));

        let mut seen_scids = HashSet::new();
        let mut seen_ports = HashSet::new();
        for s in &serials {
            let &(scid, port) = allocs.get(s).expect("serial allocation present");
            assert_ne!(scid, 0, "SCID for {s} must be non-zero");
            assert!(scid <= 0x7fff_ffff, "SCID for {s} must be 31-bit");
            assert_ne!(port, 0, "port for {s} must be non-zero");
            assert!(seen_scids.insert(scid), "duplicate SCID {scid:08x} for {s}");
            assert!(seen_ports.insert(port), "duplicate port {port} for {s}");
        }

        // Verify `adb -s <S_k> forward tcp:<port_k> localabstract:scrcpy_<scid_k>` used 10 distinct abstract sockets
        let forwards = runner.forwards.lock().await.clone();
        assert_eq!(forwards.len(), 10);
        let abstract_sockets: HashSet<String> =
            forwards.iter().map(|f| f.abstract_socket.clone()).collect();
        assert_eq!(abstract_sockets.len(), 10);
        for f in &forwards {
            let &(scid, port) = allocs.get(&f.serial).unwrap();
            assert_eq!(f.local_port, port);
            assert_eq!(
                f.abstract_socket,
                format!("localabstract:scrcpy_{scid:08x}")
            );
        }

        // Verify every stream delivers its own serial's config & keyframes (zero cross-talk)
        for (dev_id, handle) in &mut handles {
            let serial = AndroidBackend::parse_serial(dev_id);
            let cfg = handle.initial_config.as_ref().expect("initial config");
            let cfg_str = String::from_utf8_lossy(&cfg.payload);
            assert!(
                cfg_str.starts_with(&format!("CFG:{serial}:")),
                "expected config for {serial}, got {cfg_str}"
            );
            let kf = timeout(Duration::from_secs(2), handle.rx.recv())
                .await
                .expect("keyframe timeout")
                .expect("keyframe ok");
            let kf_str = String::from_utf8_lossy(&kf.payload);
            assert!(
                kf_str.starts_with(&format!("KF:{serial}:")),
                "expected keyframe for {serial}, got {kf_str}"
            );
        }

        // Tear down ONLY serial #3 (`ANDROID-SER-03`)
        let target_serial = &serials[2];
        let target_dev_id = format!("android:{target_serial}");
        let (_, target_port) = allocs[target_serial];
        backend.stop_stream(&target_dev_id).await.unwrap();

        // Assert ONLY serial #3's `adb -s ANDROID-SER-03 forward --remove tcp:<port_3>` was executed!
        let removals = runner.removals.lock().await.clone();
        assert_eq!(
            removals.len(),
            1,
            "expected exactly 1 forward removal, got {removals:?}"
        );
        assert_eq!(
            removals[0],
            vec![
                "-s".to_string(),
                target_serial.clone(),
                "forward".to_string(),
                "--remove".to_string(),
                format!("tcp:{target_port}"),
            ]
        );

        // Assert ONLY serial #3's child process was killed; the other 9 remain alive!
        let spawns = runner.spawns.lock().await;
        for s in &serials {
            let rec = &spawns[s];
            assert_eq!(rec.serial, *s);
            assert_eq!(rec.scid, allocs[s].0);
            assert_eq!(rec.local_port, allocs[s].1);
            if s == target_serial {
                assert!(
                    rec.killed.load(Ordering::SeqCst),
                    "serial #3 child process MUST be killed"
                );
            } else {
                assert!(
                    !rec.killed.load(Ordering::SeqCst),
                    "other serial {s} child process MUST remain alive"
                );
            }
        }
        drop(spawns);

        // Assert active allocations retain the exact other 9 serials and released serial #3
        let remaining_allocs = backend.active_stream_allocations().await;
        assert_eq!(remaining_allocs.len(), 9);
        assert!(!remaining_allocs.contains_key(target_serial));
        assert_eq!(backend.allocator.active_counts(), (9, 9));

        // Prove the other 9 concurrent Android streams continue delivering frames & accepting touch input!
        for (dev_id, handle) in &mut handles {
            let serial = AndroidBackend::parse_serial(dev_id);
            if serial == target_serial {
                continue;
            }
            // Drain any buffered frame and wait for a fresh live frame after #3's teardown
            let mut live_ok = false;
            for _ in 0..5 {
                match timeout(Duration::from_secs(2), handle.rx.recv()).await {
                    Ok(Ok(pkt)) => {
                        let s = String::from_utf8_lossy(&pkt.payload);
                        assert!(s.starts_with(&format!("KF:{serial}:")));
                        live_ok = true;
                        break;
                    }
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    other => panic!("stream {serial} unexpectedly failed: {other:?}"),
                }
            }
            assert!(
                live_ok,
                "stream {serial} must remain live after #3 teardown"
            );

            // Control channel still operational on all 9 surviving phones
            backend
                .execute_action(dev_id, &Action::Tap { x: 100, y: 200 }, false)
                .await
                .expect("tap on surviving Android stream");
        }

        // Verify control packets actually reached all 9 surviving mock scrcpy servers
        sleep(Duration::from_millis(50)).await;
        let spawns = runner.spawns.lock().await;
        for s in &serials {
            if s != target_serial {
                assert!(
                    spawns[s].control_bytes_received.load(Ordering::SeqCst) >= 64,
                    "expected DOWN+UP touch packets (64B) on surviving phone {s}"
                );
            }
        }
        drop(spawns);

        // Clean up the remaining 9 streams and confirm zero leaked SCIDs, ports, or forwards
        for s in &serials {
            if s != target_serial {
                backend.stop_stream(&format!("android:{s}")).await.unwrap();
            }
        }
        assert!(backend.active_stream_allocations().await.is_empty());
        assert_eq!(backend.allocator.active_counts(), (0, 0));
        assert_eq!(runner.removals.lock().await.len(), 10);
    }

    #[test]
    fn verifies_scrcpy_501_inject_keycode_wire_bytes_and_key_mappings() {
        use crate::android_protocol::CTRL_TYPE_INJECT_KEYCODE;

        // Verified against scrcpy 5.0.1 ControlMessageReader.parseInjectKeycode:
        // [type=0:u8][action:u8][keycode:i32 BE][repeat:i32 BE][metastate:i32 BE] (14B)
        let down = encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, 66, 2, 0x0000_0001);
        assert_eq!(
            down,
            [
                CTRL_TYPE_INJECT_KEYCODE,
                AKEY_EVENT_ACTION_DOWN,
                0x00,
                0x00,
                0x00,
                66,
                0x00,
                0x00,
                0x00,
                2,
                0x00,
                0x00,
                0x00,
                1,
            ]
        );
        let up = encode_inject_keycode(AKEY_EVENT_ACTION_UP, 66, 0, 0);
        assert_eq!(
            up,
            [
                CTRL_TYPE_INJECT_KEYCODE,
                AKEY_EVENT_ACTION_UP,
                0x00,
                0x00,
                0x00,
                66,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ]
        );

        let expected_mappings = [
            ("Enter", 66),
            ("Return", 66),
            ("Backspace", 67),
            ("Escape", 111),
            ("Back", 4),
            ("Home", 3),
            ("Tab", 61),
            ("Delete", 112),
            ("ForwardDelete", 112),
            ("ArrowUp", 19),
            ("ArrowDown", 20),
            ("ArrowLeft", 21),
            ("ArrowRight", 22),
            ("Copy", 278),
            ("Paste", 279),
            ("Cut", 277),
            ("VolumeUp", 24),
            ("volume_up", 24),
            ("VolumeDown", 25),
            ("volume_down", 25),
            ("Power", 26),
            ("Wake", 224),
            ("WakeUp", 224),
            ("KEYCODE_ENTER", 66),
            ("AppSwitch", 187),
            ("appswitch", 187),
            ("app_switch", 187),
            ("KEYCODE_APP_SWITCH", 187),
            ("AppSwitcher", 187),
            ("app_switcher", 187),
            ("Recents", 187),
            ("recents", 187),
            ("RecentApps", 187),
            ("recent_apps", 187),
            ("Overview", 187),
            ("overview", 187),
            ("Multitask", 187),
            ("187", 187),
        ];
        for (name, code) in expected_mappings {
            assert_eq!(
                map_key_to_android_keycode(name),
                code,
                "key {name} must map to Android KEYCODE {code}"
            );
        }
        assert_eq!(map_key_to_android_keycode("UnknownKeyName"), 0);
        assert_eq!(map_key_to_android_keycode("0"), 0);
    }

    #[test]
    fn verifies_scrcpy_501_inject_text_and_set_clipboard_wire_bytes() {
        use crate::android_protocol::{CTRL_TYPE_INJECT_TEXT, CTRL_TYPE_SET_CLIPBOARD};

        // TYPE_INJECT_TEXT (1): [type=1:u8][len:u32 BE][utf8 bytes]
        let txt = encode_inject_text("mgo-5.0.1");
        assert_eq!(txt.len(), 5 + 9);
        assert_eq!(txt[0], CTRL_TYPE_INJECT_TEXT);
        assert_eq!(&txt[1..5], &9u32.to_be_bytes());
        assert_eq!(&txt[5..], b"mgo-5.0.1");

        // TYPE_SET_CLIPBOARD (9): [type=9:u8][sequence:u64 BE][paste:u8][len:u32 BE][utf8 bytes]
        let unicode = "你好世界 🚀";
        let utf8 = unicode.as_bytes();
        assert_eq!(utf8.len(), 17); // 4*3 CJK bytes + 1 space + 4 emoji bytes
        let seq = 0x0102_0304_0506_0708u64;
        let clip = encode_set_clipboard(seq, true, unicode);
        assert_eq!(clip.len(), 14 + utf8.len());
        assert_eq!(clip[0], CTRL_TYPE_SET_CLIPBOARD);
        assert_eq!(&clip[1..9], &seq.to_be_bytes());
        assert_eq!(clip[9], 1); // paste = true
        assert_eq!(&clip[10..14], &(utf8.len() as u32).to_be_bytes());
        assert_eq!(&clip[14..], utf8);

        let clip_no_paste = encode_set_clipboard(9, false, "abc");
        assert_eq!(clip_no_paste[9], 0);

        // Routing boundary checks: printable ASCII <= 300B vs newlines / non-ASCII / >300B
        assert!(is_scrcpy_injectable_ascii("Hello, mgo 5.0.1!"));
        assert!(is_scrcpy_injectable_ascii(&"a".repeat(300)));
        assert!(!is_scrcpy_injectable_ascii(&"a".repeat(301)));
        assert!(!is_scrcpy_injectable_ascii("line1\nline2"));
        assert!(!is_scrcpy_injectable_ascii("col1\tcol2"));
        assert!(!is_scrcpy_injectable_ascii("你好世界 🚀"));
        assert!(!is_scrcpy_injectable_ascii(""));
    }

    #[test]
    fn verifies_scrcpy_501_inject_scroll_event_wire_bytes_and_clamping() {
        use crate::android_protocol::CTRL_TYPE_INJECT_SCROLL_EVENT;

        // Mirror of scrcpy 5.0.1 Binary.i16FixedPointToFloat(short)
        let decode_i16fp = |raw: i16| -> f32 {
            if raw == 0x7fff {
                1.0
            } else {
                (raw as f32) / 32768.0
            }
        };

        // Clamping & fixed-point edge values
        assert_eq!(float_to_i16_fixed_point(0.0), 0);
        assert_eq!(float_to_i16_fixed_point(0.5), 0x4000);
        assert_eq!(float_to_i16_fixed_point(-0.5), -0x4000);
        assert_eq!(float_to_i16_fixed_point(1.0), i16::MAX);
        assert_eq!(float_to_i16_fixed_point(-1.0), i16::MIN);
        assert_eq!(float_to_i16_fixed_point(2.75), i16::MAX);
        assert_eq!(float_to_i16_fixed_point(-4.5), i16::MIN);
        assert_eq!(float_to_i16_fixed_point(f32::NAN), 0);
        assert_eq!(float_to_i16_fixed_point(f32::INFINITY), i16::MAX);
        assert_eq!(float_to_i16_fixed_point(f32::NEG_INFINITY), i16::MIN);
        assert_eq!(decode_i16fp(float_to_i16_fixed_point(1.0)), 1.0);
        assert_eq!(decode_i16fp(float_to_i16_fixed_point(-1.0)), -1.0);
        assert_eq!(decode_i16fp(float_to_i16_fixed_point(0.5)), 0.5);

        // Verified 21-byte layout against ControlMessageReader.parseInjectScrollEvent
        let pkt = encode_inject_scroll_event(540, 1200, 1080, 2400, 2.0, -2.0, 0x0000_0001);
        assert_eq!(pkt.len(), 21);
        assert_eq!(pkt[0], CTRL_TYPE_INJECT_SCROLL_EVENT);
        assert_eq!(&pkt[1..5], &540i32.to_be_bytes());
        assert_eq!(&pkt[5..9], &1200i32.to_be_bytes());
        assert_eq!(&pkt[9..11], &1080u16.to_be_bytes());
        assert_eq!(&pkt[11..13], &2400u16.to_be_bytes());
        assert_eq!(&pkt[13..15], &i16::MAX.to_be_bytes()); // clamped +1.0 -> 0x7fff
        assert_eq!(&pkt[15..17], &i16::MIN.to_be_bytes()); // clamped -1.0 -> -0x8000
        assert_eq!(&pkt[17..21], &1i32.to_be_bytes());
    }

    #[test]
    fn verifies_adb_shell_input_text_safety_and_fail_closed() {
        assert_eq!(
            encode_adb_shell_input_text("hello world").unwrap(),
            "'hello%sworld'"
        );
        assert_eq!(encode_adb_shell_input_text("a'b").unwrap(), "'a'\\''b'");
        // Shell metacharacters stay inside POSIX single quotes (zero execution)
        assert_eq!(
            encode_adb_shell_input_text("$(id); rm -rf /").unwrap(),
            "'$(id);%srm%s-rf%s/'"
        );
        // Fail closed for non-ASCII, multiline, >300B, %s, empty, and >64 KiB
        assert!(matches!(
            encode_adb_shell_input_text("你好世界 🚀"),
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            encode_adb_shell_input_text("line1\nline2"),
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            encode_adb_shell_input_text("100%s"),
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            encode_adb_shell_input_text(&"a".repeat(301)),
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            encode_adb_shell_input_text(""),
            Err(BackendError::InvalidInput(_))
        ));
        assert!(matches!(
            encode_adb_shell_input_text(&"a".repeat(SAFE_CLIPBOARD_TEXT_MAX_BYTES + 1)),
            Err(BackendError::InvalidInput(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_control_socket_routes_unicode_text_ascii_text_keys_and_scroll() {
        let serial = "ANDROID-CTRL-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-ctrl-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        // Open live loopback scrcpy stream (1080x2400)
        let _handle = backend
            .start_stream(&dev_id)
            .await
            .expect("start_stream ok");

        // 1. Chinese / Unicode text -> SET_CLIPBOARD(seq=1, paste=0) + ACK + settle + Ctrl+V
        let r1 = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "你好mgo".into(),
                },
                false,
            )
            .await
            .expect("unicode text ok");
        assert!(!r1.unknown_outcome, "expected ACKed clipboard paste");
        assert_eq!(r1.detail, "scrcpy clipboard paste acked");

        // 2. Emoji + newline text -> SET_CLIPBOARD(seq=2, paste=0) + ACK + settle + Ctrl+V
        let emoji_text = "你好世界 🚀\nline2";
        let r2 = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: emoji_text.into(),
                },
                false,
            )
            .await
            .expect("emoji multiline text ok");
        assert!(!r2.unknown_outcome);

        // 3a. Single printable ASCII char / digits -> direct INJECT_TEXT (PIN-pad safe)
        let r3a = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "123456".into(),
                },
                false,
            )
            .await
            .expect("digits text ok");
        assert_eq!(r3a.detail, "scrcpy ascii text injected");

        // 3b. Multi-char non-digit ASCII string -> SET_CLIPBOARD(seq=3, paste=0) + ACK + Ctrl+V
        //     (prevents Chinese soft IME from intercepting ASCII words as Pinyin preedit)
        let r3b = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "hello scrcpy".into(),
                },
                false,
            )
            .await
            .expect("multi-char ascii text ok");
        assert_eq!(r3b.detail, "scrcpy clipboard paste acked");

        // 4. ASCII > 300B -> SET_CLIPBOARD(seq=4, paste=0) + ACK + settle + Ctrl+V
        let long_ascii = "x".repeat(301);
        let r4 = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: long_ascii.clone(),
                },
                false,
            )
            .await
            .expect("long ascii text ok");
        assert!(!r4.unknown_outcome);

        // 5. Keys -> INJECT_KEYCODE (DOWN + UP) over active control socket
        for key in [
            "Enter",
            "Backspace",
            "ArrowLeft",
            "Delete",
            "VolumeUp",
            "Wake",
            "AppSwitch",
        ] {
            let res = backend
                .execute_action(&dev_id, &Action::Key { key: key.into() }, false)
                .await
                .expect("key action ok");
            assert!(
                res.detail.starts_with("scrcpy keycode "),
                "expected scrcpy route for {key}, got {}",
                res.detail
            );
        }
        backend
            .execute_action(&dev_id, &Action::Home, false)
            .await
            .expect("home ok");
        backend
            .execute_action(&dev_id, &Action::Back, false)
            .await
            .expect("back ok");
        backend
            .inject_human_input(
                &dev_id,
                &HumanInputEvent::KeyPress {
                    key: "RecentApps".into(),
                },
            )
            .await
            .expect("human RecentApps key press ok");

        // 6. Scroll -> INJECT_SCROLL_EVENT (21B) using live 1080x2400 stream size
        backend
            .inject_scroll(&dev_id, 540, 1200, 0.5, -1.5, 0)
            .await
            .expect("scroll ok");

        // 7. Oversized >64 KiB text fails closed without sending any frame
        let oversized = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "z".repeat(SAFE_CLIPBOARD_TEXT_MAX_BYTES + 1),
                },
                false,
            )
            .await;
        assert!(matches!(oversized, Err(BackendError::InvalidInput(_))));

        // Wait briefly for loopback TCP reader to record all frames:
        // 4 clipboard pastes (4 * 3 frames: SET_CLIPBOARD + Ctrl+V DOWN/UP) + 1 INJECT_TEXT ("123456")
        // + 10 key taps (20 frames) + 1 scroll = 34 frames.
        let expected_frame_count = (4 * 3) + 1 + (10 * 2) + 1;
        let mut frames = Vec::new();
        for _ in 0..40 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= expected_frame_count {
                frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            frames.len(),
            expected_frame_count,
            "expected {expected_frame_count} framed scrcpy 5.0.1 control packets"
        );

        let (ctrl_v_down, ctrl_v_up) = encode_ctrl_keycode_pair(ANDROID_KEYCODE_V);
        // Verify exact byte-for-byte wire frames received by the fake scrcpy server
        assert_eq!(frames[0], encode_set_clipboard(1, false, "你好mgo"));
        assert_eq!(frames[1], ctrl_v_down);
        assert_eq!(frames[2], ctrl_v_up);
        assert_eq!(frames[3], encode_set_clipboard(2, false, emoji_text));
        assert_eq!(frames[4], ctrl_v_down);
        assert_eq!(frames[5], ctrl_v_up);
        assert_eq!(frames[6], encode_inject_text("123456"));
        assert_eq!(frames[7], encode_set_clipboard(3, false, "hello scrcpy"));
        assert_eq!(frames[8], ctrl_v_down);
        assert_eq!(frames[9], ctrl_v_up);
        assert_eq!(frames[10], encode_set_clipboard(4, false, &long_ascii));
        assert_eq!(frames[11], ctrl_v_down);
        assert_eq!(frames[12], ctrl_v_up);

        let expected_keycodes = [66u32, 67, 21, 112, 24, 224, 187, 3, 4, 187];
        for (idx, code) in expected_keycodes.iter().enumerate() {
            let base = 13 + idx * 2;
            assert_eq!(
                frames[base],
                encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, *code, 0, 0)
            );
            assert_eq!(
                frames[base + 1],
                encode_inject_keycode(AKEY_EVENT_ACTION_UP, *code, 0, 0)
            );
        }
        assert_eq!(
            frames[33],
            encode_inject_scroll_event(540, 1200, 1080, 2400, 0.5, -1.5, 0)
        );

        // Zero adb shell input fallback commands executed while scrcpy stream was open
        assert!(
            runner.shell_commands.lock().await.is_empty(),
            "expected zero adb shell fallback calls while scrcpy control socket is connected"
        );

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_stream_fallback_uses_adb_for_safe_ascii_and_keys_and_fails_closed_for_unicode() {
        let serial = "ANDROID-FALLBACK-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-fallback-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            None,
        );

        // Keys fall back cleanly to `adb -s <serial> shell input keyevent <code>`
        let enter_res = backend
            .execute_action(
                &dev_id,
                &Action::Key {
                    key: "Enter".into(),
                },
                false,
            )
            .await
            .expect("adb enter fallback ok");
        assert_eq!(enter_res.detail, "adb keyevent 66 injected");

        let wake_res = backend
            .execute_action(&dev_id, &Action::Key { key: "Wake".into() }, false)
            .await
            .expect("adb wake fallback ok");
        assert_eq!(wake_res.detail, "adb keyevent 224 injected");

        backend
            .execute_action(&dev_id, &Action::Home, false)
            .await
            .expect("adb home fallback ok");
        backend
            .execute_action(&dev_id, &Action::Back, false)
            .await
            .expect("adb back fallback ok");

        // Unknown key fails closed without running adb
        let bad_key = backend
            .execute_action(
                &dev_id,
                &Action::Key {
                    key: "NotARealKey;id".into(),
                },
                false,
            )
            .await;
        assert!(matches!(bad_key, Err(BackendError::InvalidInput(_))));

        // Safe ASCII falls back to single-quoted `adb shell input text`
        let ascii_res = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "hello world".into(),
                },
                false,
            )
            .await
            .expect("adb ascii text fallback ok");
        assert_eq!(ascii_res.detail, "adb shell ascii text injected");

        // Non-ASCII / multiline / >300B fail closed with actionable error (never leaking text)
        for blocked in ["你好世界 🚀", "line1\nline2", &"a".repeat(301)] {
            let err = backend
                .execute_action(
                    &dev_id,
                    &Action::Text {
                        text: blocked.into(),
                    },
                    false,
                )
                .await
                .expect_err("must fail closed without scrcpy stream");
            assert!(matches!(err, BackendError::Unavailable(_)));
            let msg = err.to_string();
            assert!(
                !msg.contains("你好"),
                "error message must never persist/echo raw user text: {msg}"
            );
        }

        // Scroll without active stream fails closed
        let scroll_err = backend.inject_scroll(&dev_id, 100, 100, 0.0, -0.5, 0).await;
        assert!(matches!(scroll_err, Err(BackendError::Unavailable(_))));

        // Verify exact recorded adb shell commands
        let cmds = runner.shell_commands.lock().await.clone();
        assert_eq!(
            cmds,
            vec![
                vec!["-s", &serial, "shell", "input", "keyevent", "66"],
                vec!["-s", &serial, "shell", "input", "keyevent", "224"],
                vec!["-s", &serial, "shell", "input", "keyevent", "3"],
                vec!["-s", &serial, "shell", "input", "keyevent", "4"],
                vec!["-s", &serial, "shell", "input", "text", "'hello%sworld'"],
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stalled_control_socket_times_out_within_bound_and_closes_writer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback listener");
        let addr = listener.local_addr().expect("listener addr");

        let client_fut = TcpStream::connect(addr);
        let accept_fut = listener.accept();
        let (client, (_server_peer, _)) =
            tokio::try_join!(client_fut, accept_fut).expect("connect loopback control socket");
        let (_read_half, write_half) = client.into_split();

        let alloc = Arc::new(ScidPortAllocator::new());
        let reservation = alloc.allocate().expect("allocate reservation");
        let (tx, _) = broadcast::channel(4);
        let (shutdown_tx, _) = tokio::sync::watch::channel(false);
        let stream = ScrcpyStreamState {
            serial: "STALL-SER-01".to_string(),
            adb: Arc::new(MockAdbRunner::new(vec!["STALL-SER-01".to_string()])),
            allocation: reservation,
            width: Arc::new(RwLock::new(1080)),
            height: Arc::new(RwLock::new(2400)),
            tx: std::sync::Mutex::new(Some(tx)),
            cached_config: Arc::new(RwLock::new(None)),
            gop_frames: Arc::new(RwLock::new(Vec::new())),
            last_frame_at_ms: Arc::new(AtomicU64::new(0)),
            control_writer: Arc::new(Mutex::new(Some(write_half))),
            inject_events_denied: Arc::new(AtomicBool::new(false)),
            last_clipboard: Arc::new(RwLock::new(None)),
            last_clipboard_ack: Arc::new(AtomicU64::new(0)),
            clipboard_ack_notify: Arc::new(Notify::new()),
            clipboard_seq: Arc::new(AtomicU64::new(1)),
            clipboard_paste_lock: Mutex::new(()),
            latency: Arc::new(Mutex::new(LatencyTracker::new(16))),
            child: Mutex::new(Box::new(MockScrcpyProcess {
                killed: Arc::new(AtomicBool::new(false)),
                shutdown_tx,
            })),
            reader_task: Mutex::new(Some(tokio::spawn(async {}))),
            control_reader_task: tokio::spawn(async {}),
            alive: Arc::new(AtomicBool::new(true)),
            cleaned_up: AtomicBool::new(false),
        };

        // 1. Bounded timeout on mutex lock contention (must not hang if another caller holds lock)
        let held_guard = stream.control_writer.lock().await;
        let lock_t0 = Instant::now();
        let lock_err = stream
            .write_ctrl_with_timeout(b"ping", Duration::from_millis(80))
            .await
            .expect_err("must time out waiting for held writer lock");
        assert!(
            lock_t0.elapsed() < Duration::from_secs(2),
            "lock timeout exceeded bound: {:?}",
            lock_t0.elapsed()
        );
        assert!(
            matches!(&lock_err, BackendError::Unavailable(m) if m.contains("timed out")),
            "expected timeout error on lock contention, got {lock_err:?}"
        );
        drop(held_guard);
        assert!(
            stream.control_writer.lock().await.is_some(),
            "lock contention timeout must not close a healthy socket"
        );

        // 2. Real kernel TCP backpressure stall: peer `_server_peer` never reads, so loopback
        //    send/recv buffers fill and `write_all` blocks until our 120ms deadline expires.
        let chunk = vec![0x55u8; 256 * 1024];
        let mut timed_out_err = None;
        let mut stalled_elapsed = Duration::ZERO;
        for _ in 0..128 {
            let t0 = Instant::now();
            match stream
                .write_ctrl_with_timeout(&chunk, Duration::from_millis(120))
                .await
            {
                Ok(()) => continue,
                Err(e) => {
                    stalled_elapsed = t0.elapsed();
                    timed_out_err = Some(e);
                    break;
                }
            }
        }
        let err = timed_out_err.expect("backpressured loopback socket must time out");
        assert!(
            stalled_elapsed < Duration::from_secs(2),
            "stalled write must return promptly within bound, took {stalled_elapsed:?}"
        );
        assert!(
            matches!(&err, BackendError::Unavailable(m) if m.contains("timed out")),
            "expected write timeout error, got {err:?}"
        );

        // 3. Dead/partial-frame writer MUST have been dropped so subsequent frames fail closed
        //    immediately rather than desyncing the control stream.
        assert!(
            stream.control_writer.lock().await.is_none(),
            "timed-out control writer must be dropped/closed"
        );
        let closed_t0 = Instant::now();
        let closed_err = stream
            .write_ctrl_with_timeout(b"after-timeout", Duration::from_millis(120))
            .await
            .expect_err("subsequent write on closed control writer must fail immediately");
        assert!(
            closed_t0.elapsed() < Duration::from_millis(100),
            "closed writer check must fail immediately, took {:?}",
            closed_t0.elapsed()
        );
        assert!(
            matches!(&closed_err, BackendError::Unavailable(m) if m.contains("closed")),
            "expected closed-socket error, got {closed_err:?}"
        );

        stream.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_clipboard_calls_preserve_strictly_increasing_wire_sequence_order() {
        use crate::android_protocol::CTRL_TYPE_SET_CLIPBOARD;

        let serial = "ANDROID-CLIP-CONC-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = Arc::new(AndroidBackend::with_adb_runner(
            "node-clip-conc",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        ));

        let _handle = backend
            .start_stream(&dev_id)
            .await
            .expect("start_stream ok");

        // Fire 12 concurrent Unicode clipboard injections simultaneously
        let count = 12usize;
        let futs = (0..count).map(|i| {
            let b = Arc::clone(&backend);
            let id = dev_id.clone();
            async move {
                let res = b
                    .execute_action(
                        &id,
                        &Action::Text {
                            text: format!("你好并发-{i:02}"),
                        },
                        false,
                    )
                    .await
                    .expect("concurrent clipboard text ok");
                assert!(
                    !res.unknown_outcome,
                    "expected ACKed clipboard paste for {i}"
                );
                assert_eq!(res.detail, "scrcpy clipboard paste acked");
            }
        });
        futures_util::future::join_all(futs).await;

        // Collect all 12 * 3 frames (SET_CLIPBOARD + Ctrl+V DOWN + Ctrl+V UP) in exact wire order
        let expected_total_frames = count * 3;
        let mut frames = Vec::new();
        for _ in 0..80 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= expected_total_frames {
                frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(frames.len(), expected_total_frames);

        // Each serialized paste MUST be `[SET_CLIPBOARD(seq=idx+1, paste=0), Ctrl+V DOWN, Ctrl+V UP]`
        // with strictly monotonic wire sequences 1..=12 and zero interleaved clipboard clobbering!
        let (ctrl_v_down, ctrl_v_up) = encode_ctrl_keycode_pair(ANDROID_KEYCODE_V);
        let mut seen_payloads = HashSet::new();
        for idx in 0..count {
            let clip_frame = &frames[idx * 3];
            assert_eq!(clip_frame[0], CTRL_TYPE_SET_CLIPBOARD);
            let seq = u64::from_be_bytes(clip_frame[1..9].try_into().unwrap());
            assert_eq!(
                seq,
                (idx as u64) + 1,
                "wire sequence at index {idx} must be strictly monotonic"
            );
            assert_eq!(
                clip_frame[9], 0,
                "paste flag must be 0 (explicit Ctrl+V follows settle)"
            );
            let text_len = u32::from_be_bytes(clip_frame[10..14].try_into().unwrap()) as usize;
            assert_eq!(clip_frame.len(), 14 + text_len);
            let text = std::str::from_utf8(&clip_frame[14..]).expect("valid utf8 payload");
            assert!(
                seen_payloads.insert(text.to_string()),
                "duplicate payload {text}"
            );
            assert_eq!(frames[idx * 3 + 1], ctrl_v_down);
            assert_eq!(frames[idx * 3 + 2], ctrl_v_up);
        }
        assert_eq!(seen_payloads.len(), count);

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_stream_delivers_initial_config_and_keyframe_to_cold_and_late_subscribers() {
        let serial = "ANDROID-INIT-KF-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = Arc::new(AndroidBackend::with_adb_runner(
            "node-init-kf",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        ));

        let cold = backend
            .start_stream(&dev_id)
            .await
            .expect("cold start_stream ok");
        let cfg = cold
            .initial_config
            .as_ref()
            .expect("cold initial_config present");
        let kf = cold
            .initial_keyframe
            .as_ref()
            .expect("cold initial_keyframe present");
        assert!(cfg.is_config);
        assert!(kf.is_keyframe && !kf.is_config);
        assert!(String::from_utf8_lossy(&kf.payload).starts_with(&format!("KF:{serial}:")));

        // Late-joining mirror subscriber (e.g. mgo-desktop joining a static screen)
        // must also receive both initial_config and initial_keyframe immediately.
        let late = backend
            .start_stream(&dev_id)
            .await
            .expect("late start_stream ok");
        assert!(late.initial_config.is_some());
        let late_kf = late
            .initial_keyframe
            .as_ref()
            .expect("late initial_keyframe present");
        assert!(late_kf.is_keyframe && !late_kf.is_config);

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_scrcpy_startup_respects_startup_timeout_and_cleans_up_on_timeout() {
        let serial = "ANDROID-SLOW-ART-01".to_string();
        let dev_id = format!("android:{serial}");

        // 1. Succeeds when delayed scrcpy-server binds within startup_timeout
        let ok_runner = Arc::new(
            MockAdbRunner::new(vec![serial.clone()]).with_accept_delay(Duration::from_millis(250)),
        );
        let ok_backend = AndroidBackend::with_adb_runner(
            "node-slow-ok",
            Arc::clone(&ok_runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        )
        .with_startup_timeout(Duration::from_millis(2_000));
        let handle = ok_backend
            .start_stream(&dev_id)
            .await
            .expect("delayed scrcpy-server within startup_timeout must succeed");
        assert!(handle.initial_config.is_some());
        assert!(handle.initial_keyframe.is_some());
        ok_backend.stop_stream(&dev_id).await.unwrap();

        // 2. Fails closed and cleans up child + adb forward when exceeding startup_timeout
        let timeout_runner = Arc::new(
            MockAdbRunner::new(vec![serial.clone()]).with_accept_delay(Duration::from_secs(2)),
        );
        let timeout_backend = AndroidBackend::with_adb_runner(
            "node-slow-timeout",
            Arc::clone(&timeout_runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        )
        .with_startup_timeout(Duration::from_millis(180));
        let err = timeout_backend
            .start_stream(&dev_id)
            .await
            .err()
            .expect("startup exceeding timeout must fail closed");
        assert!(
            matches!(&err, BackendError::Unavailable(m) if m.contains("timed out waiting for scrcpy-server")),
            "unexpected error: {err:?}"
        );
        assert_eq!(timeout_backend.allocator.active_counts(), (0, 0));
        assert_eq!(timeout_runner.removals.lock().await.len(), 1);
        assert!(
            timeout_runner.spawns.lock().await[&serial]
                .killed
                .load(Ordering::SeqCst),
            "timed-out scrcpy child must be killed"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dead_stream_recovery_removes_and_restarts_without_deadlock() {
        let serial = "ANDROID-DEAD-RECOV-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = Arc::new(AndroidBackend::with_adb_runner(
            "node-dead-recov",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        ));

        // 1. Start initial live stream and capture its allocation + child record
        let first = backend
            .start_stream(&dev_id)
            .await
            .expect("first start_stream ok");
        assert!(first.initial_config.is_some());
        let first_alloc = backend.active_stream_allocations().await[&serial];
        let first_killed = Arc::clone(&runner.spawns.lock().await[&serial].killed);

        // 2. Simulate an abrupt video reader exit so the cached stream is dead
        let cached = { backend.streams.read().await.get(&serial).cloned().unwrap() };
        if let Some(handle) = cached.reader_task.lock().await.as_ref() {
            handle.abort();
        }
        for _ in 0..50 {
            let finished = cached
                .reader_task
                .lock()
                .await
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished);
            if finished {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert!(
            cached
                .reader_task
                .lock()
                .await
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished),
            "reader_task must be finished before recovery"
        );
        drop(cached);

        // 3. Re-calling start_stream MUST prune & shut down the dead stream without deadlocking
        //    and establish a fresh live stream with a new allocation.
        let recovered = timeout(Duration::from_secs(3), backend.start_stream(&dev_id))
            .await
            .expect("dead-stream recovery must not deadlock")
            .expect("recovered start_stream ok");
        assert!(recovered.initial_config.is_some());
        assert!(recovered.initial_keyframe.is_some());
        assert!(
            first_killed.load(Ordering::SeqCst),
            "stale stream child must be killed during recovery"
        );
        assert_eq!(
            runner.removals.lock().await.len(),
            1,
            "stale stream adb forward must be removed during recovery"
        );
        let second_alloc = backend.active_stream_allocations().await[&serial];
        assert_ne!(
            first_alloc, second_alloc,
            "recovered stream must receive a fresh (scid, local_port) allocation"
        );
        assert_eq!(backend.allocator.active_counts(), (1, 1));

        backend.stop_stream(&dev_id).await.unwrap();
        assert_eq!(backend.allocator.active_counts(), (0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn oversized_initial_packet_payload_rejected_fail_closed_before_allocation() {
        let serial = "ANDROID-OVERSIZE-01".to_string();
        let dev_id = format!("android:{serial}");
        // Advertise 4 GiB-1 (`u32::MAX`) in the 12B FrameMeta header; if ensure_stream tried to
        // allocate before validating `MAX_INITIAL_PACKET_BYTES`, this test would OOM or stall.
        let runner = Arc::new(
            MockAdbRunner::new(vec![serial.clone()]).with_oversized_initial_payload_size(u32::MAX),
        );
        let backend = AndroidBackend::with_adb_runner(
            "node-oversize",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let err = timeout(Duration::from_secs(3), backend.start_stream(&dev_id))
            .await
            .expect("oversized payload rejection must return promptly")
            .err()
            .expect("oversized initial payload must fail closed");
        assert!(
            matches!(&err, BackendError::Unavailable(m) if m.contains("exceeds maximum")),
            "expected max-size rejection error, got {err:?}"
        );
        assert_eq!(backend.allocator.active_counts(), (0, 0));
        assert_eq!(runner.removals.lock().await.len(), 1);
        assert!(
            runner.spawns.lock().await[&serial]
                .killed
                .load(Ordering::SeqCst),
            "child must be killed when initial packet exceeds max size"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_startup_removes_adb_forward_via_raii_guard() {
        let serial = "ANDROID-CANCEL-FWD-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(
            MockAdbRunner::new(vec![serial.clone()]).with_accept_delay(Duration::from_secs(5)),
        );
        let backend = Arc::new(
            AndroidBackend::with_adb_runner(
                "node-cancel-fwd",
                Arc::clone(&runner) as Arc<dyn AdbRunner>,
                Some(PathBuf::from("/fake/scrcpy-server")),
            )
            .with_startup_timeout(Duration::from_secs(10)),
        );

        let b = Arc::clone(&backend);
        let id = dev_id.clone();
        let task = tokio::spawn(async move { b.start_stream(&id).await });

        // Wait until adb forward + spawn_scrcpy_server have succeeded and task is polling socket
        for _ in 0..50 {
            if !runner.forwards.lock().await.is_empty()
                && runner.spawns.lock().await.contains_key(&serial)
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let fwd = runner
            .forwards
            .lock()
            .await
            .first()
            .cloned()
            .expect("forward created");

        // Cancel mid-startup
        task.abort();
        let _ = task.await;

        assert_eq!(
            backend.allocator.active_counts(),
            (0, 0),
            "cancelled startup must release SCID/port reservation"
        );
        let sync_removals = runner.sync_removals.lock().unwrap().clone();
        assert_eq!(
            sync_removals,
            vec![(serial.clone(), fwd.local_port)],
            "ForwardGuard Drop must call remove_forward_sync on mid-startup cancellation"
        );
        assert!(
            runner.spawns.lock().await[&serial]
                .killed
                .load(Ordering::SeqCst),
            "cancelled startup must kill scrcpy child on drop"
        );
    }

    #[test]
    fn parses_real_android_dumpsys_rounded_corners_for_pixel_samsung_xiaomi_oppo_and_smartisan() {
        // 1. Pixel / Android 14 uniform non-zero 4 corners (120px)
        let pixel = r#"
  Display: mDisplayId=0
    init=1080x2400 420dpi cur=1080x2400 app=1080x2200
    mRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=120, center=Point(120, 120)}, RoundedCorner{position=TopRight, radius=120, center=Point(960, 120)}, RoundedCorner{position=BottomRight, radius=120, center=Point(960, 2280)}, RoundedCorner{position=BottomLeft, radius=120, center=Point(120, 2280)}]}
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(pixel),
            [120.0, 120.0, 120.0, 120.0]
        );
        assert_eq!(
            parse_android_display_dimensions_px(pixel),
            Some((1080, 2400))
        );

        // 2. Xiaomi / Samsung asymmetric 4 corners (e.g. top=132px, bottom=96px)
        let xiaomi = r#"
    init=1200x2670 480dpi cur=1200x2670
    mRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=132, center=Point(132, 132)}, RoundedCorner{position=TopRight, radius=132, center=Point(1068, 132)}, RoundedCorner{position=BottomRight, radius=96, center=Point(1104, 2574)}, RoundedCorner{position=BottomLeft, radius=96, center=Point(96, 2574)}]}
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(xiaomi),
            [132.0, 132.0, 96.0, 96.0]
        );
        assert_eq!(
            parse_android_display_dimensions_px(xiaomi),
            Some((1200, 2670))
        );

        // 3. Real OPPO PDYM20 (Android 12, SDK 31): mRoundedCorners explicitly reports radius=0 -> exact [0.0; 4]
        let oppo_pdym20 = r#"
    init=1080x2400 480dpi cur=1080x2400 app=1080x2158 rng=1080x970-2158x2158
      mRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=0, center=Point(0, 0)}, RoundedCorner{position=TopRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomLeft, radius=0, center=Point(0, 0)}]}
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(oppo_pdym20),
            [0.0, 0.0, 0.0, 0.0]
        );

        // 4. Real Smartisan OE106 (Android 8.1, SDK 27): NO mRoundedCorners field -> exact [0.0; 4] (zero clipping!)
        let smartisan_oe106 = r#"
  Display: mDisplayId=0
    init=1080x2160 400dpi cur=1080x2160 app=1080x2070 rng=1080x1020-2160x2010
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(smartisan_oe106),
            [0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            parse_android_display_dimensions_px(smartisan_oe106),
            Some((1080, 2160))
        );
    }

    #[tokio::test]
    async fn android_discover_caches_display_corner_radii_per_serial_and_evicts_on_disconnect() {
        struct CornerProbeAdbRunner {
            devices_output: Mutex<String>,
            dumpsys_calls: AtomicU32,
        }

        #[async_trait]
        impl AdbRunner for CornerProbeAdbRunner {
            fn is_available(&self) -> bool {
                true
            }

            async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError> {
                if args.first().map(String::as_str) == Some("devices") {
                    let out = self.devices_output.lock().await.clone();
                    return Ok(AdbOutput {
                        success: true,
                        stdout: out.into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 4
                    && args[2] == "shell"
                    && args[3].starts_with("dumpsys window displays")
                {
                    self.dumpsys_calls.fetch_add(1, Ordering::SeqCst);
                    let serial = &args[1];
                    let stdout = if serial == "PIXEL9" {
                        "init=1080x2424 cur=1080x2424\nmRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=112, center=Point(112, 112)}, RoundedCorner{position=TopRight, radius=112, center=Point(968, 112)}, RoundedCorner{position=BottomRight, radius=112, center=Point(968, 2312)}, RoundedCorner{position=BottomLeft, radius=112, center=Point(112, 2312)}]}\n"
                    } else if serial == "PDYM20" {
                        "init=1080x2400 cur=1080x2400\nmRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=0, center=Point(0, 0)}, RoundedCorner{position=TopRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomLeft, radius=0, center=Point(0, 0)}]}\n__MGO_PROP__ro.oplus.display.rc.size=102,102,102,102\n"
                    } else {
                        "init=1080x2160 cur=1080x2160\n"
                    };
                    return Ok(AdbOutput {
                        success: true,
                        stdout: stdout.as_bytes().to_vec(),
                        stderr: Vec::new(),
                    });
                }
                Ok(AdbOutput {
                    success: false,
                    stdout: Vec::new(),
                    stderr: b"unsupported".to_vec(),
                })
            }

            async fn spawn_scrcpy_server(
                &self,
                _serial: &str,
                _scid: u32,
                _local_port: u16,
                _server_args: &[String],
            ) -> Result<Box<dyn ScrcpyProcess>, BackendError> {
                Err(BackendError::Unavailable("not used".into()))
            }

            fn remove_forward_sync(&self, _serial: &str, _local_port: u16) {}
        }

        let runner = Arc::new(CornerProbeAdbRunner {
            devices_output: Mutex::new(
                "List of devices attached\nPIXEL9 device model:Pixel_9\nPDYM20 device model:PDYM20\nOE106 device model:OE106\n"
                    .to_string(),
            ),
            dumpsys_calls: AtomicU32::new(0),
        });
        let backend = AndroidBackend::with_adb_runner(
            "node-cache-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            None,
        );

        // First discover probes each serial once (3 single-shell calls total).
        let d1 = backend.discover().await;
        assert_eq!(d1.len(), 3);
        assert_eq!(runner.dumpsys_calls.load(Ordering::SeqCst), 3);
        let pixel = d1.iter().find(|d| d.id == "android:PIXEL9").unwrap();
        assert_eq!(pixel.width, 1080);
        assert_eq!(pixel.height, 2424);
        assert_eq!(
            pixel.display_corner_radii_px,
            Some([112.0, 112.0, 112.0, 112.0])
        );
        let oppo = d1.iter().find(|d| d.id == "android:PDYM20").unwrap();
        assert_eq!(oppo.width, 1080);
        assert_eq!(oppo.height, 2400);
        assert_eq!(
            oppo.display_corner_radii_px,
            Some([102.0, 102.0, 102.0, 102.0])
        );
        let oe106 = d1.iter().find(|d| d.id == "android:OE106").unwrap();
        assert_eq!(oe106.width, 1080);
        assert_eq!(oe106.height, 2160);
        assert_eq!(oe106.display_corner_radii_px, Some([0.0, 0.0, 0.0, 0.0]));

        // Second & third discover hit the cache with ZERO additional probe calls!
        let _ = backend.discover().await;
        let _ = backend.discover().await;
        assert_eq!(runner.dumpsys_calls.load(Ordering::SeqCst), 3);

        // Unplug OE106 -> evicted from cache; replug -> probed fresh once more (call #4).
        *runner.devices_output.lock().await =
            "List of devices attached\nPIXEL9 device model:Pixel_9\nPDYM20 device model:PDYM20\n"
                .to_string();
        let d_unplugged = backend.discover().await;
        assert_eq!(d_unplugged.len(), 2);
        assert_eq!(runner.dumpsys_calls.load(Ordering::SeqCst), 3);

        *runner.devices_output.lock().await =
            "List of devices attached\nPIXEL9 device model:Pixel_9\nPDYM20 device model:PDYM20\nOE106 device model:OE106\n"
                .to_string();
        let d_replugged = backend.discover().await;
        assert_eq!(d_replugged.len(), 3);
        assert_eq!(runner.dumpsys_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn parses_oem_corner_radii_priority_formats_and_sanity_bounds() {
        // 1. AOSP positive mRoundedCorners takes precedence over OEM properties.
        let aosp_and_oem = r#"
    init=1080x2400 cur=1080x2400
    mRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=120}, RoundedCorner{position=TopRight, radius=120}, RoundedCorner{position=BottomRight, radius=108}, RoundedCorner{position=BottomLeft, radius=108}]}
__MGO_PROP__ro.oplus.display.rc.size=102,102,102,102
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(aosp_and_oem),
            [120.0, 120.0, 108.0, 108.0]
        );

        // 2. AOSP all-zero mRoundedCorners falls through to OPPO ColorOS `ro.oplus.display.rc.size`.
        let oppo_coloros = r#"
    init=1080x2400 480dpi cur=1080x2400 app=1080x2158 rng=1080x970-2158x2158
      mRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=0, center=Point(0, 0)}, RoundedCorner{position=TopRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomRight, radius=0, center=Point(0, 0)}, RoundedCorner{position=BottomLeft, radius=0, center=Point(0, 0)}]}
__MGO_PROP__ro.oplus.display.rc.size=102,102,102,102
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(oppo_coloros),
            [102.0, 102.0, 102.0, 102.0]
        );

        // Also supports raw `getprop` `[key]: [val]` syntax.
        let oppo_raw_getprop = r#"
    cur=1080x2400
[ro.oplus.display.rc.size]: [102,102,102,102]
"#;
        assert_eq!(
            parse_android_display_corner_radii_px(oppo_raw_getprop),
            [102.0, 102.0, 102.0, 102.0]
        );

        // 3. 1-value and 2-value OEM formats + 4-value asymmetric clockwise order [tl, tr, br, bl].
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__ro.oppo.screen.round=96\n"
            ),
            [96.0, 96.0, 96.0, 96.0]
        );
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=96,112\n"
            ),
            [96.0, 96.0, 112.0, 112.0]
        );
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=100,104,88,84\n"
            ),
            [100.0, 104.0, 88.0, 84.0]
        );

        // 4. Separate top/bottom vendor props (both set, or only one set).
        let split_both = concat!(
            "cur=1080x2400\n",
            "__MGO_PROP__ro.vendor.display.rounded_corner_radius_top=124\n",
            "__MGO_PROP__ro.vendor.display.rounded_corner_radius_bottom=92\n",
        );
        assert_eq!(
            parse_android_display_corner_radii_px(split_both),
            [124.0, 124.0, 92.0, 92.0]
        );
        let split_top_only =
            "cur=1080x2400\n__MGO_PROP__ro.vendor.display.rounded_corner_radius_top=88\n";
        assert_eq!(
            parse_android_display_corner_radii_px(split_top_only),
            [88.0, 88.0, 0.0, 0.0]
        );

        // 5. Other explicit OEM properties (MIUI, Vivo, Huawei numeric px) work, while notch/cutout props are ignored.
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__ro.miui.rounded_corner_radius=110\n"
            ),
            [110.0, 110.0, 110.0, 110.0]
        );
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__ro.vivo.display.round_corner_radius=98\n"
            ),
            [98.0, 98.0, 98.0, 98.0]
        );
        assert_eq!(
            parse_android_display_corner_radii_px(
                "cur=1080x2400\n__MGO_PROP__hw.display.roundcorner=90\n"
            ),
            [90.0, 90.0, 90.0, 90.0]
        );
        // Non-corner notch/cutout properties must NEVER be interpreted as corner radii.
        let notch_only = concat!(
            "cur=1080x2400\n",
            "[ro.config.hw_notch_size]: [240,80,0,0]\n",
            "[ro.config.hw_curved_side_disp]: [32,0,32,0]\n",
            "[ro.oplus.display.screen.heteromorphism]: [0,0:158,110]\n",
        );
        assert_eq!(
            parse_android_display_corner_radii_px(notch_only),
            [0.0, 0.0, 0.0, 0.0]
        );

        // 6. Malformed / negative / empty / non-numeric / wrong-arity / absurdly large (>400px or >0.45*min_dim)
        //    values are rejected safely and fall back to [0.0; 4].
        for bad in [
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=0,0,0,0\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=-10,10,10,10\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=NaN\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=inf\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=abc,102,102,102\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=102,102,102\n",
            "cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=401,401,401,401\n",
            "cur=1440x3200\n__MGO_PROP__ro.oplus.display.rc.size=450\n",
            // 320 * 0.45 = 144.0 < 160.0 -> rejected by dimension ratio cap
            "cur=320x480\n__MGO_PROP__ro.oplus.display.rc.size=160\n",
            // Non-numeric boolean Huawei flag -> rejected
            "cur=1080x2400\n__MGO_PROP__hw.display.roundcorner=true\n",
            // Corrupted split top/bottom pair -> rejected as a pair
            "cur=1080x2400\n__MGO_PROP__ro.vendor.display.rounded_corner_radius_top=96\n__MGO_PROP__ro.vendor.display.rounded_corner_radius_bottom=-5\n",
            // Absurd AOSP radius (>400px) -> rejected safely
            "cur=1080x2400\nmRoundedCorners=RoundedCorners{[RoundedCorner{position=TopLeft, radius=450}]}\n",
        ] {
            assert_eq!(
                parse_android_display_corner_radii_px(bad),
                [0.0, 0.0, 0.0, 0.0],
                "expected safe zero fallback for malformed/out-of-bounds input: {bad:?}"
            );
        }

        // 7. Smartisan OE106 (no mRoundedCorners, no OEM props) -> [0.0; 4] (zero clipping).
        let smartisan_oe106 = "Display: mDisplayId=0\n  init=1080x2160 400dpi cur=1080x2160\n";
        assert_eq!(
            parse_android_display_corner_radii_px(smartisan_oe106),
            [0.0, 0.0, 0.0, 0.0]
        );

        // 8. Every explicit OEM property in the parser allowlist is queried by the single-shell probe.
        for key in ANDROID_OEM_CORNER_RADIUS_PROPS_BEFORE_SPLIT
            .iter()
            .chain(ANDROID_OEM_CORNER_RADIUS_PROPS_AFTER_SPLIT.iter())
            .chain(
                [
                    ANDROID_OEM_CORNER_RADIUS_TOP_PROP,
                    ANDROID_OEM_CORNER_RADIUS_BOTTOM_PROP,
                ]
                .iter(),
            )
        {
            assert!(
                ANDROID_DISPLAY_PROBE_SHELL_CMD.contains(key),
                "shell probe command missing OEM property {key}"
            );
        }
    }

    #[tokio::test]
    async fn android_app_switch_home_back_work_over_adb_keyevent_fallback() {
        let adb = Arc::new(MockAdbRunner::new(vec!["ANDROID_KEY_TEST".to_string()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-key-test",
            Arc::clone(&adb) as Arc<dyn AdbRunner>,
            None,
        );
        let dev_id = "android:ANDROID_KEY_TEST";

        for (key, expected_code) in [
            ("AppSwitch", "187"),
            ("AppSwitcher", "187"),
            ("Recents", "187"),
            ("RecentApps", "187"),
            ("Overview", "187"),
            ("Multitask", "187"),
            ("Home", "3"),
            ("Back", "4"),
        ] {
            let res = backend
                .execute_action(
                    dev_id,
                    &Action::Key {
                        key: key.to_string(),
                    },
                    false,
                )
                .await
                .expect("android key action must succeed via adb fallback");
            assert!(!res.unknown_outcome);
            assert!(
                res.detail.contains(expected_code),
                "expected keycode {expected_code} for {key}, got {}",
                res.detail
            );
        }

        let calls = adb.shell_commands.lock().await;
        let keyevent_codes: Vec<&str> = calls
            .iter()
            .filter_map(|args| {
                let pos = args.iter().position(|a| a == "keyevent")?;
                args.get(pos + 1).map(String::as_str)
            })
            .collect();
        assert_eq!(
            keyevent_codes,
            vec!["187", "187", "187", "187", "187", "187", "3", "4"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dead_video_stream_immediately_closes_rx_and_prunes_slot_and_forward() {
        let serial = "ANDROID-EOF-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-eof-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let mut handle = backend.start_stream(&dev_id).await.expect("start stream");
        assert_eq!(backend.active_stream_allocations().await.len(), 1);

        // Simulate abrupt USB/scrcpy server exit by triggering the mock server's shutdown watch
        // (closes video TCP socket -> reader_task hits EOF).
        {
            let st = backend.active_stream(&serial).await.expect("active stream");
            st.child.lock().await.kill().await;
        }

        // Wait for handle.rx to immediately observe RecvError::Closed (never hang!).
        let closed = timeout(Duration::from_secs(3), async {
            loop {
                match handle.rx.recv().await {
                    Ok(_) => continue,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return true,
                }
            }
        })
        .await
        .expect("dead stream MUST close rx promptly instead of freezing");
        assert!(closed);

        // Stream slot, SCID/port allocation, and adb forward are all cleaned up automatically.
        for _ in 0..50 {
            if backend.active_stream_allocations().await.is_empty()
                && backend.allocator.active_counts() == (0, 0)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(backend.active_stream_allocations().await.is_empty());
        assert_eq!(backend.allocator.active_counts(), (0, 0));
        assert!(
            !runner.removals.lock().await.is_empty(),
            "stale adb forward must be removed when reader_task exits"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unicode_text_action_auto_starts_scrcpy_stream_when_jar_present() {
        let serial = "ANDROID-CJK-AUTO-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-cjk-auto",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        assert!(backend.active_stream_allocations().await.is_empty());
        let res = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "你好世界".into(),
                },
                false,
            )
            .await
            .expect("non-ASCII text must auto-start scrcpy and succeed");
        assert!(!res.unknown_outcome);
        assert_eq!(res.detail, "scrcpy clipboard paste acked");
        assert_eq!(backend.active_stream_allocations().await.len(), 1);
        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn inject_events_denied_falls_back_to_adb_input_and_surfaces_oem_hint() {
        let serial = "ANDROID-OEM-DENY-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-oem-deny",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let _handle = backend.start_stream(&dev_id).await.expect("start stream");
        {
            let st = backend.active_stream(&serial).await.expect("active stream");
            // Simulate scaled 576x1280 stream on 1080x2400 phone + OEM INJECT_EVENTS denial.
            *st.width.write().await = 576;
            *st.height.write().await = 1280;
            st.inject_events_denied.store(true, Ordering::SeqCst);
        }
        backend.display_meta_cache.write().await.insert(
            serial.clone(),
            AndroidDisplayMeta {
                width: Some(1080),
                height: Some(2400),
                corner_radii_px: [102.0; 4],
                brand: Some("OPPO".to_string()),
                manufacturer: Some("OPPO".to_string()),
                os_version: Some("12".to_string()),
            },
        );

        // 1. discover() surfaces OEM permission hint in detail.
        let devs = backend.discover().await;
        let desc = devs.iter().find(|d| d.id == dev_id).expect("device found");
        assert!(
            desc.detail
                .as_deref()
                .is_some_and(|d| d.contains("INJECT_EVENTS")),
            "expected OEM hint in discover detail, got {:?}",
            desc.detail
        );

        // 2. Human KeyPress + PointerDown/Up tap + PointerDown/Up swipe fall back to adb shell input
        //    with scaled physical coordinates (288,640 in 576x1280 -> 540,1200 in 1080x2400).
        backend
            .inject_human_input(
                &dev_id,
                &HumanInputEvent::KeyPress {
                    key: "AppSwitch".into(),
                },
            )
            .await
            .expect("key fallback ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerDown { x: 288, y: 640 })
            .await
            .expect("pointer down fallback ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerUp { x: 288, y: 640 })
            .await
            .expect("pointer up tap fallback ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerDown { x: 288, y: 960 })
            .await
            .expect("swipe down fallback ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerUp { x: 288, y: 320 })
            .await
            .expect("swipe up fallback ok");

        let cmds = runner.shell_commands.lock().await.clone();
        assert!(
            cmds.iter()
                .any(|c| c.ends_with(&["input".into(), "keyevent".into(), "187".into()])),
            "expected adb keyevent 187 fallback, got {cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| c.ends_with(&[
                "input".into(),
                "tap".into(),
                "540".into(),
                "1200".into()
            ])),
            "expected scaled adb tap 540 1200 fallback, got {cmds:?}"
        );
        assert!(
            cmds.iter().any(|c| {
                c.len() >= 10
                    && c[3] == "input"
                    && c[4] == "swipe"
                    && c[5] == "540"
                    && c[6] == "1800"
                    && c[7] == "540"
                    && c[8] == "600"
            }),
            "expected scaled adb swipe 540 1800 -> 540 600 fallback, got {cmds:?}"
        );

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unified_coordinate_space_scales_discover_radii_ui_tree_screencap_and_tap_without_drift()
     {
        struct CoordSpaceAdbRunner {
            serial: String,
            png_bytes: Vec<u8>,
            shell_cmds: Mutex<Vec<Vec<String>>>,
        }

        #[async_trait]
        impl AdbRunner for CoordSpaceAdbRunner {
            fn is_available(&self) -> bool {
                true
            }

            async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError> {
                if args.first().map(String::as_str) == Some("devices") {
                    let out = format!(
                        "List of devices attached\n{}\tdevice product:PDYM20 model:PDYM20 transport_id:1\n",
                        self.serial
                    );
                    return Ok(AdbOutput {
                        success: true,
                        stdout: out.into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 4 && args[2] == "shell" && args[3].contains("dumpsys window") {
                    let out = "init=1080x2400 cur=1080x2400\n__MGO_PROP__ro.oplus.display.rc.size=102,102,102,102\n";
                    return Ok(AdbOutput {
                        success: true,
                        stdout: out.as_bytes().to_vec(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 4 && args[2] == "exec-out" && args[3] == "uiautomator" {
                    let xml = r#"<hierarchy><node index="0" text="CenterBtn" content-desc="" resource-id="id/center" class="android.widget.Button" clickable="true" bounds="[440,1100][640,1300]" /></hierarchy>"#;
                    return Ok(AdbOutput {
                        success: true,
                        stdout: xml.as_bytes().to_vec(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 4 && args[2] == "exec-out" && args[3] == "screencap" {
                    return Ok(AdbOutput {
                        success: true,
                        stdout: self.png_bytes.clone(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 3 && args[2] == "shell" {
                    self.shell_cmds.lock().await.push(args.to_vec());
                    return Ok(AdbOutput {
                        success: true,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                Ok(AdbOutput {
                    success: false,
                    stdout: Vec::new(),
                    stderr: b"unsupported".to_vec(),
                })
            }

            async fn spawn_scrcpy_server(
                &self,
                _serial: &str,
                _scid: u32,
                _local_port: u16,
                _server_args: &[String],
            ) -> Result<Box<dyn ScrcpyProcess>, BackendError> {
                Err(BackendError::Unavailable(
                    "scrcpy unavailable in test".into(),
                ))
            }

            fn remove_forward_sync(&self, _serial: &str, _local_port: u16) {}
        }

        // Synthesize a valid 1080x2400 physical PNG screencap frame (uniform blue).
        let phys_rgba = mgo_core::RgbaFrame {
            width: 1080,
            height: 2400,
            captured_at_ms: 1_000,
            rgba: vec![0x20u8; 1080 * 2400 * 4],
        };
        let png_bytes = mgo_core::encode_rgba_to_png(&phys_rgba).expect("encode test png");

        let serial = "OPPO-COORD-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(CoordSpaceAdbRunner {
            serial: serial.clone(),
            png_bytes,
            shell_cmds: Mutex::new(Vec::new()),
        });
        let backend = AndroidBackend::with_adb_runner(
            "node-coord-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        // 1. discover() reports canonical 576x1280 stream space + proportionally scaled corner radii
        //    so `radii / width == 102 / 1080` with ZERO 1.875x corner bloat!
        let devs = backend.discover().await;
        let desc = devs.iter().find(|d| d.id == dev_id).expect("device found");
        assert_eq!((desc.width, desc.height), (576, 1280));
        let radii = desc.display_corner_radii_px.expect("corner radii");
        for r in radii {
            assert!(
                ((r / desc.width as f32) - (102.0 / 1080.0)).abs() < 1e-4,
                "corner radius ratio mismatch: {r} / {} != 102 / 1080",
                desc.width
            );
        }

        // 2. Pre-stream latest_rgba() (adb screencap fallback) also returns 576x1280!
        let frame = backend.latest_rgba(&dev_id).await.expect("latest_rgba ok");
        assert_eq!((frame.width, frame.height), (576, 1280));

        // 3. ui_tree() scales physical [440,1100][640,1300] (center 540,1200) -> center (288,640)!
        let nodes = backend.ui_tree(&dev_id).await.expect("ui_tree ok");
        assert_eq!(nodes.len(), 1);
        let [x1, y1, x2, y2] = nodes[0].bounds;
        let cx = (x1 + x2) / 2;
        let cy = (y1 + y2) / 2;
        assert_eq!((cx, cy), (288, 640));

        // 4. Action::Tap at canonical center (288,640) maps back to exact physical (540,1200) on
        //    adb fallback with ZERO 1.875x drift!
        let tap = backend
            .execute_action(&dev_id, &Action::Tap { x: cx, y: cy }, false)
            .await
            .expect("tap fallback ok");
        assert_eq!(tap.detail, "adb tap injected");
        let cmds = runner.shell_cmds.lock().await.clone();
        assert!(
            cmds.iter().any(|c| c.ends_with(&[
                "input".into(),
                "tap".into(),
                "540".into(),
                "1200".into()
            ])),
            "expected exact physical center tap 540 1200, got {cmds:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn text_action_fails_fast_with_oem_hint_when_inject_events_denied() {
        let serial = "ANDROID-TEXT-DENY-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-text-deny",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );
        let _handle = backend.start_stream(&dev_id).await.expect("start stream");
        {
            let st = backend.active_stream(&serial).await.expect("active stream");
            st.inject_events_denied.store(true, Ordering::SeqCst);
        }
        let err = backend
            .execute_action(
                &dev_id,
                &Action::Text {
                    text: "你好世界".into(),
                },
                false,
            )
            .await
            .expect_err("non-ASCII text must fail fast when INJECT_EVENTS denied");
        assert!(
            err.to_string().contains("INJECT_EVENTS"),
            "expected OEM permission hint, got {err}"
        );
        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[test]
    fn power_check_decision_enforces_zero_overhead_awake_and_wake_cooldown() {
        let now = Instant::now();
        let fresh_ts = now - Duration::from_millis(500);
        let stale_ts = now - Duration::from_secs(5);

        // 1. Fresh awake cache -> 0ms AssumeAwake (zero ADB probes)
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: true,
                    last_checked: fresh_ts,
                    last_wake_sent: None,
                }),
                true,
                true,
                now
            ),
            PowerCheckDecision::AssumeAwake
        );

        // 2. Fresh asleep cache -> KnownAsleep (instant wake without another probe)
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: false,
                    last_checked: fresh_ts,
                    last_wake_sent: None,
                }),
                true,
                true,
                now
            ),
            PowerCheckDecision::KnownAsleep
        );

        // 3. Stale asleep cache -> ProbeRequired (re-checks in case user physically woke phone)
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: false,
                    last_checked: stale_ts,
                    last_wake_sent: None,
                }),
                true,
                true,
                now
            ),
            PowerCheckDecision::ProbeRequired
        );

        // 4. Stale awake cache + live non-quiet video stream -> AssumeAwake (0ms overhead)
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: true,
                    last_checked: stale_ts,
                    last_wake_sent: None,
                }),
                true,
                false,
                now
            ),
            PowerCheckDecision::AssumeAwake
        );

        // 5. Stale awake cache + quiet video stream (>= 1.5s) -> ProbeRequired
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: true,
                    last_checked: stale_ts,
                    last_wake_sent: None,
                }),
                true,
                true,
                now
            ),
            PowerCheckDecision::ProbeRequired
        );

        // 6. Uncached + active stream vs quiet stream
        assert_eq!(
            decide_power_check(None, true, false, now),
            PowerCheckDecision::AssumeAwake
        );
        assert_eq!(
            decide_power_check(None, true, true, now),
            PowerCheckDecision::ProbeRequired
        );

        // 7. Wake cooldown (< 750ms since last_wake_sent) suppresses wake storms during drag/double-click
        assert_eq!(
            decide_power_check(
                Some(AndroidPowerState {
                    awake: false,
                    last_checked: stale_ts,
                    last_wake_sent: Some(now - Duration::from_millis(200)),
                }),
                true,
                true,
                now
            ),
            PowerCheckDecision::AssumeAwake
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn asleep_mirror_click_wakes_with_keycode_224_consumes_blind_click_and_forwards_next_click()
     {
        let serial = "OPPO-WAKE-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        runner.power_dumpsys_stdout.lock().await.insert(
            serial.clone(),
            "  mWakefulness=Awake\nDisplay Power: com.android.server.power.PowerManagerService$1@32c9687\n"
                .to_string(),
        );
        let backend = AndroidBackend::with_adb_runner(
            "node-wake-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let _handle = backend.start_stream(&dev_id).await.expect("start stream");

        // 1. Awake device: PointerDown + PointerUp incurs ZERO dumpsys probes and forwards touch directly!
        let shell_before_awake = runner.shell_commands.lock().await.len();
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerDown { x: 100, y: 200 })
            .await
            .expect("awake pointer down ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerUp { x: 100, y: 200 })
            .await
            .expect("awake pointer up ok");
        assert_eq!(
            runner.shell_commands.lock().await.len(),
            shell_before_awake,
            "awake PointerDown/Up MUST run zero extra adb shell commands"
        );

        // Wait for loopback server to record the 2 touch frames (DOWN + UP)
        let mut awake_frames = Vec::new();
        for _ in 0..40 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= 2 {
                awake_frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(awake_frames.len(), 2);
        assert_eq!(
            awake_frames[0],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_DOWN,
                POINTER_ID_GENERIC_FINGER,
                100,
                200,
                1080,
                2400,
                0xffff,
                0,
                0
            )
        );
        assert_eq!(
            awake_frames[1],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_UP,
                POINTER_ID_GENERIC_FINGER,
                100,
                200,
                1080,
                2400,
                0,
                0,
                0
            )
        );

        // 2. Now simulate asleep OPPO ColorOS cached state (as populated by discover()).
        {
            let spawns = runner.spawns.lock().await;
            spawns[&serial].control_frames.lock().await.clear();
        }
        runner.shell_commands.lock().await.clear();
        backend.power_state_cache.write().await.insert(
            serial.clone(),
            AndroidPowerState {
                awake: false,
                last_checked: Instant::now(),
                last_wake_sent: None,
            },
        );

        // First click on asleep mirror: wakes with KEYCODE_WAKEUP (224), consumes blind Down/Move/Up!
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerDown { x: 250, y: 500 })
            .await
            .expect("wake pointer down ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerMove { x: 255, y: 505 })
            .await
            .expect("wake pointer move consumed ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerUp { x: 255, y: 505 })
            .await
            .expect("wake pointer up consumed ok");

        // Cache must immediately reflect awake + last_wake_sent set
        let st_after_wake = *backend
            .power_state_cache
            .read()
            .await
            .get(&serial)
            .expect("power state cached after wake");
        assert!(st_after_wake.awake);
        assert!(st_after_wake.last_wake_sent.is_some());

        // Immediately follow with a second click/drag within wake cooldown: MUST NOT re-wake, MUST forward!
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerDown { x: 300, y: 600 })
            .await
            .expect("post-wake pointer down ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerMove { x: 320, y: 620 })
            .await
            .expect("post-wake pointer move ok");
        backend
            .inject_human_input(&dev_id, &HumanInputEvent::PointerUp { x: 320, y: 620 })
            .await
            .expect("post-wake pointer up ok");

        // Expect exact 5 frames: [WAKEUP DOWN, WAKEUP UP, TOUCH DOWN(300,600), TOUCH MOVE(320,620), TOUCH UP(320,620)]
        // Notably ZERO touch frames at (250, 500) — blind wake click was cleanly consumed!
        let mut frames = Vec::new();
        for _ in 0..40 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= 5 {
                frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            frames.len(),
            5,
            "expected wakeup pair + 3 post-wake touch frames"
        );
        let (wake_down, wake_up) = encode_wakeup_keycode_pair();
        assert_eq!(frames[0], wake_down);
        assert_eq!(frames[1], wake_up);
        assert_eq!(
            frames[2],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_DOWN,
                POINTER_ID_GENERIC_FINGER,
                300,
                600,
                1080,
                2400,
                0xffff,
                0,
                0
            )
        );
        assert_eq!(
            frames[3],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_MOVE,
                POINTER_ID_GENERIC_FINGER,
                320,
                620,
                1080,
                2400,
                0xffff,
                0,
                0
            )
        );
        assert_eq!(
            frames[4],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_UP,
                POINTER_ID_GENERIC_FINGER,
                320,
                620,
                1080,
                2400,
                0,
                0,
                0
            )
        );

        // Wait briefly for detached best-effort non-secure keyguard dismiss shell task
        let mut saw_keyguard_dismiss = false;
        for _ in 0..30 {
            let cmds = runner.shell_commands.lock().await.clone();
            if cmds.iter().any(|c| {
                c.get(3).map(String::as_str) == Some(ANDROID_DISMISS_NON_SECURE_KEYGUARD_SHELL_CMD)
            }) {
                saw_keyguard_dismiss = true;
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(
            saw_keyguard_dismiss,
            "expected best-effort non-secure keyguard dismiss shell command after wake"
        );
        // Zero dumpsys power probe or adb input tap fallback during cached-asleep wake + post-wake drag
        let cmds = runner.shell_commands.lock().await.clone();
        assert!(
            !cmds.iter().any(|c| c.iter().any(|a| a == "tap")),
            "blind wake click must never trigger adb tap fallback: {cmds:?}"
        );
        assert!(
            !cmds
                .iter()
                .any(|c| c.get(3).map(String::as_str) == Some(ANDROID_POWER_PROBE_SHELL_CMD)),
            "cached-asleep wake + post-wake drag within cooldown must run zero extra power probes: {cmds:?}"
        );

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quiet_stream_probes_on_demand_and_wakes_before_ai_tap_and_human_key() {
        let serial = "OPPO-QUIET-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        runner.power_dumpsys_stdout.lock().await.insert(
            serial.clone(),
            "  mWakefulness=Asleep\nDisplay Power: com.android.server.power.PowerManagerService$1@32c9687\n"
                .to_string(),
        );
        let backend = AndroidBackend::with_adb_runner(
            "node-quiet-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let _handle = backend.start_stream(&dev_id).await.expect("start stream");
        // Pause mock video keyframes (simulating Android screen-off silence) and backdate
        // last_frame_at_ms (> 1.5s quiet) so the quiet-stream probe path is 100% deterministic.
        runner.pause_video.store(true, Ordering::Release);
        sleep(Duration::from_millis(40)).await;
        {
            let st = backend.active_stream(&serial).await.expect("active stream");
            st.last_frame_at_ms
                .store(now_ms().saturating_sub(3_000), Ordering::Release);
            let spawns = runner.spawns.lock().await;
            spawns[&serial].control_frames.lock().await.clear();
        }
        runner.shell_commands.lock().await.clear();

        // AI Action::Tap on quiet asleep stream: probes once, emits KEYCODE_WAKEUP (224), then Tap!
        let res = backend
            .execute_action(&dev_id, &Action::Tap { x: 120, y: 240 }, false)
            .await
            .expect("ai tap after wake ok");
        assert_eq!(res.detail, "scrcpy tap injected");

        let mut frames = Vec::new();
        for _ in 0..40 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= 4 {
                frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(frames.len(), 4, "expected WAKEUP pair + Tap DOWN/UP");
        let (wake_down, wake_up) = encode_wakeup_keycode_pair();
        assert_eq!(frames[0], wake_down);
        assert_eq!(frames[1], wake_up);
        assert_eq!(
            frames[2],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_DOWN,
                POINTER_ID_GENERIC_FINGER,
                120,
                240,
                1080,
                2400,
                0xffff,
                0,
                0
            )
        );
        assert_eq!(
            frames[3],
            encode_inject_touch(
                AMOTION_EVENT_ACTION_UP,
                POINTER_ID_GENERIC_FINGER,
                120,
                240,
                1080,
                2400,
                0,
                0,
                0
            )
        );

        let power_probes = runner
            .shell_commands
            .lock()
            .await
            .iter()
            .filter(|c| c.get(3).map(String::as_str) == Some(ANDROID_POWER_PROBE_SHELL_CMD))
            .count();
        assert_eq!(power_probes, 1, "expected exactly 1 on-demand power probe");

        // Sleep key marks device asleep without waking it; subsequent Home key wakes first then sends Home!
        {
            let spawns = runner.spawns.lock().await;
            spawns[&serial].control_frames.lock().await.clear();
        }
        backend
            .execute_action(
                &dev_id,
                &Action::Key {
                    key: "Sleep".into(),
                },
                false,
            )
            .await
            .expect("sleep key ok");
        assert!(
            !backend.power_state_cache.read().await[&serial].awake,
            "Sleep key must mark cached power state asleep"
        );

        backend
            .inject_human_input(&dev_id, &HumanInputEvent::KeyPress { key: "Home".into() })
            .await
            .expect("human Home after sleep ok");

        let mut key_frames = Vec::new();
        for _ in 0..40 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= 6 {
                key_frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            key_frames.len(),
            6,
            "expected SLEEP pair + WAKEUP pair + HOME pair"
        );
        assert_eq!(
            key_frames[0],
            encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, ANDROID_KEYCODE_SLEEP, 0, 0)
        );
        assert_eq!(
            key_frames[1],
            encode_inject_keycode(AKEY_EVENT_ACTION_UP, ANDROID_KEYCODE_SLEEP, 0, 0)
        );
        assert_eq!(key_frames[2], wake_down);
        assert_eq!(key_frames[3], wake_up);
        assert_eq!(
            key_frames[4],
            encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, 3, 0, 0)
        );
        assert_eq!(
            key_frames[5],
            encode_inject_keycode(AKEY_EVENT_ACTION_UP, 3, 0, 0)
        );

        backend.stop_stream(&dev_id).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn adb_fallback_wakes_asleep_device_and_disconnect_evicts_power_state_cache() {
        struct PowerEvictAdbRunner {
            devices_output: Mutex<String>,
            shell_cmds: Mutex<Vec<Vec<String>>>,
        }

        #[async_trait]
        impl AdbRunner for PowerEvictAdbRunner {
            fn is_available(&self) -> bool {
                true
            }

            async fn run_adb(&self, args: &[String]) -> Result<AdbOutput, BackendError> {
                if args.first().map(String::as_str) == Some("devices") {
                    return Ok(AdbOutput {
                        success: true,
                        stdout: self.devices_output.lock().await.clone().into_bytes(),
                        stderr: Vec::new(),
                    });
                }
                if args.len() >= 4 && args[2] == "shell" {
                    self.shell_cmds.lock().await.push(args.to_vec());
                    let serial = &args[1];
                    if args[3] == ANDROID_POWER_PROBE_SHELL_CMD {
                        let out = if serial == "OPPO_ASLEEP" {
                            "  mWakefulness=Asleep\n"
                        } else {
                            "  mWakefulness=Awake\nDisplay Power: state=ON\n"
                        };
                        return Ok(AdbOutput {
                            success: true,
                            stdout: out.as_bytes().to_vec(),
                            stderr: Vec::new(),
                        });
                    }
                    if args[3].starts_with("dumpsys window displays") {
                        return Ok(AdbOutput {
                            success: true,
                            stdout: b"init=1080x2400 cur=1080x2400\n".to_vec(),
                            stderr: Vec::new(),
                        });
                    }
                    return Ok(AdbOutput {
                        success: true,
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                Ok(AdbOutput {
                    success: false,
                    stdout: Vec::new(),
                    stderr: b"unsupported".to_vec(),
                })
            }

            async fn spawn_scrcpy_server(
                &self,
                _serial: &str,
                _scid: u32,
                _local_port: u16,
                _server_args: &[String],
            ) -> Result<Box<dyn ScrcpyProcess>, BackendError> {
                Err(BackendError::Unavailable("not used".into()))
            }

            fn remove_forward_sync(&self, _serial: &str, _local_port: u16) {}
        }

        let runner = Arc::new(PowerEvictAdbRunner {
            devices_output: Mutex::new(
                "List of devices attached\nOPPO_ASLEEP device model:PDYM20\nOE106_AWAKE device model:OE106\n"
                    .to_string(),
            ),
            shell_cmds: Mutex::new(Vec::new()),
        });
        let backend = AndroidBackend::with_adb_runner(
            "node-evict-test",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            None,
        );

        // 1. discover() populates power_state_cache for both devices
        let devs = backend.discover().await;
        assert_eq!(devs.len(), 2);
        {
            let cache = backend.power_state_cache.read().await;
            assert!(!cache["OPPO_ASLEEP"].awake);
            assert!(cache["OE106_AWAKE"].awake);
        }

        // 2. Second discover() within TTL hits cache with ZERO additional power probes
        let probes_after_first = runner
            .shell_cmds
            .lock()
            .await
            .iter()
            .filter(|c| c.get(3).map(String::as_str) == Some(ANDROID_POWER_PROBE_SHELL_CMD))
            .count();
        assert_eq!(probes_after_first, 2);
        let _ = backend.discover().await;
        let probes_after_second = runner
            .shell_cmds
            .lock()
            .await
            .iter()
            .filter(|c| c.get(3).map(String::as_str) == Some(ANDROID_POWER_PROBE_SHELL_CMD))
            .count();
        assert_eq!(probes_after_second, 2);

        // 3. Click on asleep OPPO without scrcpy stream -> falls back to `adb shell input keyevent 224`,
        //    consumes blind click (no ghost `input tap`).
        runner.shell_cmds.lock().await.clear();
        backend
            .inject_human_input(
                "android:OPPO_ASLEEP",
                &HumanInputEvent::PointerDown { x: 400, y: 800 },
            )
            .await
            .expect("adb fallback wake down ok");
        backend
            .inject_human_input(
                "android:OPPO_ASLEEP",
                &HumanInputEvent::PointerUp { x: 400, y: 800 },
            )
            .await
            .expect("adb fallback wake up consumed ok");
        let cmds = runner.shell_cmds.lock().await.clone();
        assert!(
            cmds.iter().any(|c| {
                c.ends_with(&[
                    "shell".into(),
                    "input".into(),
                    "keyevent".into(),
                    "224".into(),
                ])
            }),
            "expected adb fallback keyevent 224 wake, got {cmds:?}"
        );
        assert!(
            !cmds.iter().any(|c| c.iter().any(|a| a == "tap")),
            "blind wake click must NOT emit adb tap: {cmds:?}"
        );

        // 4. Disconnect OPPO_ASLEEP -> power_state_cache evicts OPPO_ASLEEP immediately!
        *runner.devices_output.lock().await =
            "List of devices attached\nOE106_AWAKE device model:OE106\n".to_string();
        let remaining = backend.discover().await;
        assert_eq!(remaining.len(), 1);
        {
            let cache = backend.power_state_cache.read().await;
            assert!(
                !cache.contains_key("OPPO_ASLEEP"),
                "disconnected serial must be evicted from power_state_cache"
            );
            assert!(cache.contains_key("OE106_AWAKE"));
        }
        assert!(
            cached_android_probe("OPPO_ASLEEP").is_none(),
            "disconnected serial must be evicted from ANDROID_PROBE_CACHE"
        );
        assert!(
            cached_android_probe("OE106_AWAKE").is_some(),
            "still-connected serial must remain in ANDROID_PROBE_CACHE"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fast_human_text_skips_adb_devices_routes_digits_and_cjk_and_auto_wakes() {
        let serial = "ANDROID-FAST-TXT-01".to_string();
        let dev_id = format!("android:{serial}");
        let runner = Arc::new(MockAdbRunner::new(vec![serial.clone()]));
        let backend = AndroidBackend::with_adb_runner(
            "node-fast-txt",
            Arc::clone(&runner) as Arc<dyn AdbRunner>,
            Some(PathBuf::from("/fake/scrcpy-server")),
        );

        let _handle = backend
            .start_stream(&dev_id)
            .await
            .expect("start_stream ok");

        // Record `adb devices -l` count after stream startup
        let devices_calls_before = runner.devices_list_calls.load(Ordering::SeqCst);

        // 1. Single digits `0..=9` and single ASCII char use direct INJECT_TEXT (PIN-pad safe)
        //    with ZERO `adb devices -l` spawns.
        assert!(!should_use_scrcpy_clipboard_paste("5"));
        assert!(!should_use_scrcpy_clipboard_paste("123456"));
        assert!(!should_use_scrcpy_clipboard_paste("a"));
        assert!(should_use_scrcpy_clipboard_paste("hello"));
        assert!(should_use_scrcpy_clipboard_paste("你好世界"));
        assert!(should_use_scrcpy_clipboard_paste("line1\nline2"));

        backend
            .inject_human_text(&dev_id, "7")
            .await
            .expect("single digit ok");
        backend
            .inject_human_text(&dev_id, "你好微信")
            .await
            .expect("chinese fast text ok");
        backend
            .inject_human_text(&dev_id, "hello world")
            .await
            .expect("multi-char ascii fast text ok");

        assert_eq!(
            runner.devices_list_calls.load(Ordering::SeqCst),
            devices_calls_before,
            "inject_human_text MUST NOT spawn `adb devices -l` when scrcpy control is usable"
        );

        // 2. Editing shortcuts via HumanInputEvent::KeyPress emit Ctrl+A/C/V/X/Z (0x3000)
        for shortcut in ["SelectAll", "Copy", "Paste", "Cut", "Undo"] {
            backend
                .inject_human_input(
                    &dev_id,
                    &HumanInputEvent::KeyPress {
                        key: shortcut.into(),
                    },
                )
                .await
                .expect("shortcut key ok");
        }

        // 3. Auto-wake still triggers on fast `inject_human_text` if the phone is asleep
        backend.power_state_cache.write().await.insert(
            serial.clone(),
            AndroidPowerState {
                awake: false,
                last_checked: Instant::now(),
                last_wake_sent: None,
            },
        );
        backend
            .inject_human_text(&dev_id, "9")
            .await
            .expect("auto-wake + digit ok");

        let (ctrl_v_down, ctrl_v_up) = encode_ctrl_keycode_pair(ANDROID_KEYCODE_V);
        let (wake_down, wake_up) = encode_wakeup_keycode_pair();
        // Wait for all frames:
        // "7" (1) + "你好微信" (3) + "hello world" (3) + 5 Ctrl shortcuts (10)
        // + wake pair (2) + "9" (1) = 20 frames.
        let expected_frames = 1 + 3 + 3 + 10 + 2 + 1;
        let mut frames = Vec::new();
        for _ in 0..50 {
            let spawns = runner.spawns.lock().await;
            let got = spawns[&serial].control_frames.lock().await.clone();
            if got.len() >= expected_frames {
                frames = got;
                break;
            }
            drop(spawns);
            sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(frames.len(), expected_frames);
        assert_eq!(frames[0], encode_inject_text("7"));
        assert_eq!(frames[1], encode_set_clipboard(1, false, "你好微信"));
        assert_eq!(frames[2], ctrl_v_down);
        assert_eq!(frames[3], ctrl_v_up);
        assert_eq!(frames[4], encode_set_clipboard(2, false, "hello world"));
        assert_eq!(frames[5], ctrl_v_down);
        assert_eq!(frames[6], ctrl_v_up);

        let expected_ctrl_codes = [
            ANDROID_KEYCODE_A,
            ANDROID_KEYCODE_C,
            ANDROID_KEYCODE_V,
            ANDROID_KEYCODE_X,
            ANDROID_KEYCODE_Z,
        ];
        for (idx, code) in expected_ctrl_codes.iter().enumerate() {
            let (d, u) = encode_ctrl_keycode_pair(*code);
            assert_eq!(frames[7 + idx * 2], d);
            assert_eq!(frames[7 + idx * 2 + 1], u);
        }
        assert_eq!(frames[17], wake_down);
        assert_eq!(frames[18], wake_up);
        assert_eq!(frames[19], encode_inject_text("9"));

        assert_eq!(
            runner.devices_list_calls.load(Ordering::SeqCst),
            devices_calls_before,
            "even with auto-wake, scrcpy-usable inject_human_text must avoid `adb devices -l`"
        );
        backend.stop_stream(&dev_id).await.unwrap();
    }
}
