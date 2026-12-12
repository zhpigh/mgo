use async_trait::async_trait;
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker, Platform,
    RgbaFrame, StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, now_ms,
    validate_app_id,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
use tokio::time::{Duration, sleep, timeout};
use tracing::{debug, warn};
use uuid::Uuid;

const HDC_DISCOVER_TIMEOUT: Duration = Duration::from_secs(5);
const HDC_PARAM_TIMEOUT: Duration = Duration::from_secs(2);
const HDC_DISPLAY_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const HDC_CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
const HDC_ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const HDC_CLEANUP_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_STREAM_INTERVAL: Duration = Duration::from_millis(250);
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
const MAX_LAYOUT_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_LAYOUT_DEPTH: usize = 128;
const MAX_LAYOUT_NODES: usize = 4096;
const MAX_COORD: i32 = 32_767;
const MAX_TEXT_BYTES: usize = 1024;
const STREAM_REUSE_FRESHNESS_MS: u64 = 400;
const DRAG_DISTANCE_THRESHOLD_PX: i32 = 18;
const MAX_CONSECUTIVE_STREAM_FAILURES: u8 = 5;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const JPEG_MAGIC: &[u8; 3] = &[0xff, 0xd8, 0xff];

/// Form factor detected via `hdc -t <target> shell param get const.product.devicetype`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarmonyFormFactor {
    Mobile,
    Desktop,
}

/// Classifies the raw `const.product.devicetype` output from `hdc shell param get`.
/// Maps `2in1`, `pc`, or `desktop` (case-insensitive) to `HarmonyFormFactor::Desktop`.
/// Any other value (including `phone`, `default`, `tablet`, or empty/error output) safely
/// falls back to `HarmonyFormFactor::Mobile`.
pub fn parse_harmony_form_factor(raw: &str) -> HarmonyFormFactor {
    let first_line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let token = first_line
        .rsplit_once('=')
        .map(|(_, rhs)| rhs.trim())
        .unwrap_or(first_line)
        .trim_matches(|c| c == '"' || c == '\'');
    match token.to_ascii_lowercase().as_str() {
        "2in1" | "pc" | "desktop" => HarmonyFormFactor::Desktop,
        _ => HarmonyFormFactor::Mobile,
    }
}

/// Parsed row from `hdc list targets` or `hdc list targets -v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHdcTarget {
    pub target: String,
    pub transport: Option<String>,
    pub state: ConnectionState,
    pub raw_state: String,
}

/// Cached, zero-blocking live HarmonyOS readiness snapshot published by [`HarmonyOsBackend::discover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarmonyProbeSnapshot {
    pub target: String,
    pub state: ConnectionState,
    pub raw_state: String,
    pub hdc_available: bool,
    pub is_desktop_2in1: bool,
    pub updated_at_ms: u64,
}

static HARMONY_PROBE_CACHE: OnceLock<std::sync::RwLock<HashMap<String, HarmonyProbeSnapshot>>> =
    OnceLock::new();

fn harmony_probe_cache() -> &'static std::sync::RwLock<HashMap<String, HarmonyProbeSnapshot>> {
    HARMONY_PROBE_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()))
}

/// Returns the latest cached live probe snapshot for a HarmonyOS target (O(1), non-blocking).
pub fn cached_harmony_probe(target: &str) -> Option<HarmonyProbeSnapshot> {
    let key = target.strip_prefix("harmony:").unwrap_or(target);
    harmony_probe_cache()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(key)
        .cloned()
}

/// Records or updates a cached HarmonyOS probe snapshot.
pub fn record_harmony_probe_snapshot(snapshot: HarmonyProbeSnapshot) {
    let key = snapshot
        .target
        .strip_prefix("harmony:")
        .unwrap_or(&snapshot.target)
        .to_string();
    harmony_probe_cache()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, snapshot);
}

/// Evicts disconnected targets from the cached HarmonyOS probe snapshot table.
pub fn evict_harmony_probe_snapshots<'a>(targets: impl IntoIterator<Item = &'a str>) {
    let mut cache = harmony_probe_cache()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    for target in targets {
        let key = target.strip_prefix("harmony:").unwrap_or(target);
        cache.remove(key);
    }
}

/// Structured node parsed from HarmonyOS `uitest dumpLayout` JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarmonyLayoutNode {
    pub id: String,
    pub text: String,
    pub role: String,
    pub bounds: [i32; 4],
    pub clickable: bool,
    pub enabled: bool,
    pub visible: bool,
}

fn hdc_binary_name() -> &'static str {
    if cfg!(windows) { "hdc.exe" } else { "hdc" }
}

fn probe_sdk_root_for_hdc(root: &Path, bin_name: &str) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }

    let direct_relatives = [
        PathBuf::from("toolchains").join(bin_name),
        PathBuf::from("default")
            .join("openharmony")
            .join("toolchains")
            .join(bin_name),
        PathBuf::from("default")
            .join("hms")
            .join("toolchains")
            .join(bin_name),
        PathBuf::from("openharmony")
            .join("toolchains")
            .join(bin_name),
        PathBuf::from("hmscore")
            .join("default")
            .join("toolchains")
            .join(bin_name),
    ];
    for rel in &direct_relatives {
        let candidate = root.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    // Scan versioned SDK subdirectories (e.g. `<root>/<api>/toolchains/hdc` or `<root>/<ver>/openharmony/toolchains/hdc`)
    // sorted descending so the newest API level wins deterministically.
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    subdirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    for sub in subdirs {
        for rel in [
            PathBuf::from("toolchains").join(bin_name),
            PathBuf::from("openharmony")
                .join("toolchains")
                .join(bin_name),
            PathBuf::from("hms").join("toolchains").join(bin_name),
        ] {
            let candidate = sub.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn discover_hdc_in_roots(
    env_hdc_bin: Option<&Path>,
    path_dirs: &[PathBuf],
    sdk_roots: &[PathBuf],
    direct_candidates: &[PathBuf],
    bin_name: &str,
) -> Option<PathBuf> {
    if let Some(explicit) = env_hdc_bin
        && explicit.is_file()
    {
        return Some(explicit.to_path_buf());
    }
    for dir in path_dirs {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for root in sdk_roots {
        if let Some(found) = probe_sdk_root_for_hdc(root, bin_name) {
            return Some(found);
        }
    }
    for candidate in direct_candidates {
        if candidate.is_file() {
            return Some(candidate.clone());
        }
    }
    None
}

/// Auto-discovers the HarmonyOS `hdc` binary across `HDC_BIN`, `PATH`, SDK env vars,
/// and standard DevEco Studio / OpenHarmony SDK locations on macOS, Linux, and Windows.
pub fn discover_hdc_binary() -> Option<PathBuf> {
    let bin_name = hdc_binary_name();
    let env_hdc_bin = std::env::var_os("HDC_BIN").map(PathBuf::from);
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|pv| std::env::split_paths(&pv).collect())
        .unwrap_or_default();

    let mut sdk_roots = Vec::new();
    for env_key in [
        "DEVECO_SDK_HOME",
        "OHOS_SDK_HOME",
        "HOS_SDK_HOME",
        "HARMONYOS_SDK_HOME",
        "HM_SDK_HOME",
    ] {
        if let Some(val) = std::env::var_os(env_key) {
            let root = PathBuf::from(val);
            sdk_roots.push(root.join("openharmony"));
            sdk_roots.push(root);
        }
    }

    let mut direct_candidates = Vec::new();

    #[cfg(target_os = "macos")]
    {
        sdk_roots.push(PathBuf::from(
            "/Applications/DevEco-Studio.app/Contents/sdk",
        ));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            sdk_roots.push(home.join("Library/OpenHarmony/Sdk"));
            sdk_roots.push(home.join("Library/Huawei/Sdk/openharmony"));
            sdk_roots.push(home.join("Library/Huawei/Sdk/hmscore"));
            sdk_roots.push(home.join("Huawei/Sdk/openharmony"));
            sdk_roots.push(home.join("Huawei/Sdk"));
        }
        direct_candidates.push(PathBuf::from(
            "/Applications/DevEco-Studio.app/Contents/sdk/default/openharmony/toolchains/hdc",
        ));
        direct_candidates.push(PathBuf::from("/opt/homebrew/bin/hdc"));
        direct_candidates.push(PathBuf::from("/usr/local/bin/hdc"));
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            sdk_roots.push(home.join("OpenHarmony/Sdk"));
            sdk_roots.push(home.join("Huawei/Sdk/openharmony"));
            sdk_roots.push(home.join("Huawei/Sdk"));
            sdk_roots.push(home.join("deveco-studio/sdk"));
        }
        sdk_roots.push(PathBuf::from("/opt/deveco-studio/sdk"));
        sdk_roots.push(PathBuf::from("/opt/openharmony/sdk"));
        direct_candidates.push(PathBuf::from("/usr/local/bin/hdc"));
        direct_candidates.push(PathBuf::from("/usr/bin/hdc"));
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            sdk_roots.push(local_app_data.join("OpenHarmony").join("Sdk"));
            sdk_roots.push(
                local_app_data
                    .join("Huawei")
                    .join("Sdk")
                    .join("openharmony"),
            );
            sdk_roots.push(local_app_data.join("Huawei").join("Sdk"));
        }
        if let Some(user_profile) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
            sdk_roots.push(user_profile.join("Huawei").join("Sdk").join("openharmony"));
            sdk_roots.push(user_profile.join("OpenHarmony").join("Sdk"));
        }
        if let Some(prog_files) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
            sdk_roots.push(prog_files.join("Huawei").join("DevEco Studio").join("sdk"));
            direct_candidates.push(
                prog_files
                    .join("Huawei")
                    .join("DevEco Studio")
                    .join("sdk")
                    .join("default")
                    .join("openharmony")
                    .join("toolchains")
                    .join("hdc.exe"),
            );
        }
    }

    discover_hdc_in_roots(
        env_hdc_bin.as_deref(),
        &path_dirs,
        &sdk_roots,
        &direct_candidates,
        bin_name,
    )
}

/// Strictly validates an `hdc -t <target>` connect key (USB serial or TCP `host:port`).
/// Rejects empty values, leading `-` (option injection), whitespace, and shell metacharacters.
pub fn validate_hdc_target(target: &str) -> Result<&str, BackendError> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.starts_with('-') {
        return Err(BackendError::InvalidInput(format!(
            "invalid HarmonyOS hdc target: {target:?}"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS hdc target contains forbidden characters: {target:?}"
        )));
    }
    Ok(trimmed)
}

fn map_hdc_target_state(raw: &str) -> ConnectionState {
    match raw.trim().to_ascii_lowercase().as_str() {
        "connected" | "ready" | "device" | "online" => ConnectionState::Ready,
        "unauthorized" | "unauth" | "denied" => ConnectionState::Unauthorized,
        "offline" | "disconnected" => ConnectionState::Offline,
        _ => ConnectionState::Unavailable,
    }
}

/// Parses `hdc list targets -v` or standard `hdc list targets` output into structured targets,
/// rejecting `[Empty]`, `[Fail]`/`[Error]` banners, and malformed target tokens.
pub fn parse_hdc_targets_verbose(stdout: &str) -> Vec<ParsedHdcTarget> {
    let mut targets = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("[Empty]") {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("[fail]")
            || lower.starts_with("[error]")
            || lower.starts_with("list of targets")
            || lower.starts_with('*')
        {
            continue;
        }

        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        let Some(&raw_target) = cols.first() else {
            continue;
        };
        let Ok(valid_target) = validate_hdc_target(raw_target) else {
            continue;
        };

        let (transport, state, raw_state) = match cols.len() {
            1 => (None, ConnectionState::Ready, "Connected".to_string()),
            2 => (None, map_hdc_target_state(cols[1]), cols[1].to_string()),
            _ => (
                Some(cols[1].to_string()),
                map_hdc_target_state(cols[2]),
                cols[2].to_string(),
            ),
        };

        targets.push(ParsedHdcTarget {
            target: valid_target.to_string(),
            transport,
            state,
            raw_state,
        });
    }
    targets
}

/// Parses `hdc list targets` / `hdc list targets -v` output and returns ready target identifiers.
pub fn parse_hdc_targets(stdout: &str) -> Vec<String> {
    parse_hdc_targets_verbose(stdout)
        .into_iter()
        .filter(|t| t.state == ConnectionState::Ready)
        .map(|t| t.target)
        .collect()
}

/// Strictly validates screen coordinates (`0..=32767`) so negative or overflowing values
/// cannot be misinterpreted as CLI flags by `uitest uiInput`.
pub fn validate_harmony_coord(x: i32, y: i32) -> Result<(i32, i32), BackendError> {
    if !(0..=MAX_COORD).contains(&x) || !(0..=MAX_COORD).contains(&y) {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS coordinate out of valid range 0..={MAX_COORD}: ({x}, {y})"
        )));
    }
    Ok((x, y))
}

/// Computes a bounded `uitest uiInput swipe`/`drag` velocity in pixels/sec (`200..=40000`).
pub fn compute_swipe_velocity(x1: i32, y1: i32, x2: i32, y2: i32, duration_ms: u32) -> u32 {
    let dx = (x2 as f64) - (x1 as f64);
    let dy = (y2 as f64) - (y1 as f64);
    let dist = dx.hypot(dy);
    if dist < 1.0 {
        return 600;
    }
    let dur_ms = duration_ms.clamp(50, 10_000) as f64;
    ((dist * 1000.0) / dur_ms).round().clamp(200.0, 40_000.0) as u32
}

/// Strictly validates and resolves a HarmonyOS `uitest uiInput keyEvent` key token against
/// an explicit allowlist of symbolic keys (`Home`, `Back`, `Power`) and OpenHarmony numeric
/// keycodes (`1..=9999`), preventing arbitrary remote command injection.
pub fn validate_harmony_key(key: &str) -> Result<String, BackendError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(BackendError::InvalidInput(format!(
            "invalid HarmonyOS key length: {key:?}"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS key contains forbidden characters: {key:?}"
        )));
    }

    let lower = trimmed.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "home" | "keycode_home" => Some("Home"),
        "back" | "keycode_back" => Some("Back"),
        "power" | "keycode_power" => Some("Power"),
        "enter" | "return" | "keycode_enter" => Some("2054"),
        "tab" | "keycode_tab" => Some("2049"),
        "space" | "keycode_space" => Some("2050"),
        "backspace" | "del" | "keycode_del" => Some("2055"),
        "delete" | "forward_del" | "forwarddelete" | "forward_delete" | "keycode_forward_del" => {
            Some("2071")
        }
        "escape" | "esc" | "keycode_escape" => Some("2070"),
        "volumeup" | "volume_up" | "vol_up" => Some("16"),
        "volumedown" | "volume_down" | "vol_down" => Some("17"),
        "mute" | "volume_mute" | "volumemute" => Some("22"),
        "up" | "arrowup" | "arrow_up" | "dpad_up" | "keycode_dpad_up" => Some("2012"),
        "down" | "arrowdown" | "arrow_down" | "dpad_down" | "keycode_dpad_down" => Some("2013"),
        "left" | "arrowleft" | "arrow_left" | "dpad_left" | "keycode_dpad_left" => Some("2014"),
        "right" | "arrowright" | "arrow_right" | "dpad_right" | "keycode_dpad_right" => {
            Some("2015")
        }
        "menu" | "recent" | "recents" | "recentapps" | "recent_apps" | "app_switch"
        | "appswitch" | "app_switcher" | "appswitcher" | "overview" | "multitask"
        | "keycode_app_switch" => Some("2078"),
        "camera" => Some("19"),
        "play_pause" | "media_play_pause" => Some("10"),
        "brightnessup" | "brightness_up" => Some("40"),
        "brightnessdown" | "brightness_down" => Some("41"),
        _ => None,
    };
    if let Some(tok) = mapped {
        return Ok(tok.to_string());
    }

    let numeric_part = trimmed
        .strip_prefix("KEY_")
        .or_else(|| trimmed.strip_prefix("key_"))
        .unwrap_or(trimmed);
    if !numeric_part.is_empty()
        && numeric_part.bytes().all(|b| b.is_ascii_digit())
        && let Ok(code) = numeric_part.parse::<u16>()
        && (1..=9999).contains(&code)
    {
        return Ok(code.to_string());
    }

    Err(BackendError::InvalidInput(format!(
        "HarmonyOS key is not in the strict keyEvent allowlist: {key:?}"
    )))
}

/// Strictly validates and builds shell-safe remote arguments for HarmonyOS key, editing shortcut,
/// and screen-wake commands (`uitest uiInput keyEvent ...` or `power-shell wakeup`), rejecting
/// arbitrary tokens and shell metacharacters.
pub fn build_harmony_key_args(key: &str) -> Result<Vec<String>, BackendError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(BackendError::InvalidInput(format!(
            "invalid HarmonyOS key length: {key:?}"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS key contains forbidden characters: {key:?}"
        )));
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "wake" | "wakeup" | "wake_up" | "keycode_wakeup" => {
            Ok(vec!["power-shell".into(), "wakeup".into()])
        }
        // OpenHarmony `uitest uiInput keyEvent <mod> <key>` combo keys (KEYCODE_CTRL_LEFT = 2072)
        "select_all" | "selectall" | "ctrl_a" | "cmd_a" => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "2072".into(),
            "2017".into(),
        ]),
        "copy" | "ctrl_c" | "cmd_c" => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "2072".into(),
            "2019".into(),
        ]),
        "paste" | "ctrl_v" | "cmd_v" => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "2072".into(),
            "2038".into(),
        ]),
        "cut" | "ctrl_x" | "cmd_x" => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "2072".into(),
            "2040".into(),
        ]),
        "undo" | "ctrl_z" | "cmd_z" => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "2072".into(),
            "2042".into(),
        ]),
        _ => {
            let safe_key = validate_harmony_key(trimmed)?;
            Ok(vec![
                "uitest".into(),
                "uiInput".into(),
                "keyEvent".into(),
                safe_key,
            ])
        }
    }
}

/// POSIX single-quotes `text` for safe transport over `hdc shell ...`, rejecting NUL,
/// ASCII control characters (`0x00..=0x1f`, `0x7f`), and oversized payloads.
pub fn posix_single_quote(text: &str) -> Result<String, BackendError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS input text exceeds {MAX_TEXT_BYTES}-byte limit"
        )));
    }
    if text.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(BackendError::InvalidInput(
            "HarmonyOS input text contains NUL or ASCII control characters".to_string(),
        ));
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

/// Parses a generic HarmonyOS app launch target into `(bundle_name, ability_name)`.
/// Accepts either `<bundle>` (default ability `EntryAbility`) or `<bundle>/<ability>`,
/// enforcing strict `validate_app_id` validation on both components with zero hardcoded apps.
pub fn parse_harmony_launch_target(app_id: &str) -> Result<(String, String), BackendError> {
    if app_id.is_empty() {
        return Err(BackendError::InvalidInput(
            "HarmonyOS app_id must not be empty".to_string(),
        ));
    }
    if let Some((bundle, ability)) = app_id.split_once('/') {
        if ability.contains('/') || !validate_app_id(bundle) || !validate_app_id(ability) {
            return Err(BackendError::InvalidInput(format!(
                "invalid HarmonyOS bundle/ability target: {app_id:?}"
            )));
        }
        Ok((bundle.to_string(), ability.to_string()))
    } else {
        if !validate_app_id(app_id) {
            return Err(BackendError::InvalidInput(format!(
                "invalid HarmonyOS bundle name: {app_id:?}"
            )));
        }
        Ok((app_id.to_string(), "EntryAbility".to_string()))
    }
}

/// Builds shell-safe remote arguments for `hdc -t <target> shell <args...>`.
pub fn build_harmony_action_args(action: &Action) -> Result<Vec<String>, BackendError> {
    match action {
        Action::Tap { x, y } => {
            let (vx, vy) = validate_harmony_coord(*x, *y)?;
            Ok(vec![
                "uitest".into(),
                "uiInput".into(),
                "click".into(),
                vx.to_string(),
                vy.to_string(),
            ])
        }
        Action::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => {
            let (vx1, vy1) = validate_harmony_coord(*x1, *y1)?;
            let (vx2, vy2) = validate_harmony_coord(*x2, *y2)?;
            let velocity = compute_swipe_velocity(vx1, vy1, vx2, vy2, *duration_ms);
            Ok(vec![
                "uitest".into(),
                "uiInput".into(),
                "swipe".into(),
                vx1.to_string(),
                vy1.to_string(),
                vx2.to_string(),
                vy2.to_string(),
                velocity.to_string(),
            ])
        }
        Action::Home => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "Home".into(),
        ]),
        Action::Back => Ok(vec![
            "uitest".into(),
            "uiInput".into(),
            "keyEvent".into(),
            "Back".into(),
        ]),
        Action::Key { key } => build_harmony_key_args(key),
        Action::Text { text } => {
            if text.is_empty() {
                return Err(BackendError::InvalidInput(
                    "HarmonyOS input text must not be empty".to_string(),
                ));
            }
            let quoted = posix_single_quote(text)?;
            Ok(vec![
                "uitest".into(),
                "uiInput".into(),
                "inputText".into(),
                "0".into(),
                "0".into(),
                quoted,
            ])
        }
        Action::LaunchApp { app_id } => {
            let (bundle, ability) = parse_harmony_launch_target(app_id)?;
            Ok(vec![
                "aa".into(),
                "start".into(),
                "-b".into(),
                bundle,
                "-a".into(),
                ability,
            ])
        }
    }
}

/// Parses HarmonyOS `uitest dumpLayout` bounds string `"[left,top][right,bottom]"` into `[l, t, r, b]`.
pub fn parse_harmony_bounds(raw: &str) -> Option<[i32; 4]> {
    let trimmed = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = trimmed.split_once("][")?;
    let (left, top) = a.split_once(',')?;
    let (right, bottom) = b.split_once(',')?;
    Some([
        left.trim().parse().ok()?,
        top.trim().parse().ok()?,
        right.trim().parse().ok()?,
        bottom.trim().parse().ok()?,
    ])
}

fn json_attr_str<'a>(attrs: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    attrs
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_attr_bool(attrs: &serde_json::Map<String, Value>, key: &str) -> Option<bool> {
    match attrs.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn collect_harmony_layout_nodes(value: &Value, depth: usize, out: &mut Vec<HarmonyLayoutNode>) {
    if depth > MAX_LAYOUT_DEPTH || out.len() >= MAX_LAYOUT_NODES {
        return;
    }

    match value {
        Value::Array(items) => {
            for item in items {
                collect_harmony_layout_nodes(item, depth + 1, out);
                if out.len() >= MAX_LAYOUT_NODES {
                    break;
                }
            }
        }
        Value::Object(obj) => {
            let attrs = obj
                .get("attributes")
                .and_then(Value::as_object)
                .unwrap_or(obj);

            let id = json_attr_str(attrs, "id")
                .or_else(|| json_attr_str(attrs, "key"))
                .or_else(|| json_attr_str(attrs, "accessibilityId"))
                .unwrap_or_default()
                .to_string();
            let text = json_attr_str(attrs, "text")
                .or_else(|| json_attr_str(attrs, "description"))
                .unwrap_or_default()
                .to_string();
            let role = json_attr_str(attrs, "type")
                .or_else(|| json_attr_str(attrs, "role"))
                .unwrap_or_default()
                .to_string();
            let bounds = json_attr_str(attrs, "bounds")
                .or_else(|| json_attr_str(attrs, "origBounds"))
                .and_then(parse_harmony_bounds)
                .unwrap_or([0, 0, 0, 0]);
            let clickable = json_attr_bool(attrs, "clickable").unwrap_or(false);
            let enabled = json_attr_bool(attrs, "enabled").unwrap_or(true);
            let visible = json_attr_bool(attrs, "visible").unwrap_or(true);

            if visible && (!id.is_empty() || !text.is_empty() || (clickable && enabled)) {
                out.push(HarmonyLayoutNode {
                    id,
                    text,
                    role,
                    bounds,
                    clickable,
                    enabled,
                    visible,
                });
            }

            if let Some(children) = obj.get("children").and_then(Value::as_array) {
                for child in children {
                    collect_harmony_layout_nodes(child, depth + 1, out);
                    if out.len() >= MAX_LAYOUT_NODES {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

/// Parses raw HarmonyOS `uitest dumpLayout` JSON into structured `HarmonyLayoutNode`s,
/// preserving `enabled`, `visible`, `clickable`, `role`/`type`, `text`, and `bounds`.
pub fn parse_harmony_layout_nodes(raw_json: &str) -> Result<Vec<HarmonyLayoutNode>, BackendError> {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        return Err(BackendError::Internal(
            "HarmonyOS uitest dumpLayout JSON was empty".to_string(),
        ));
    }
    let root: Value = serde_json::from_str(trimmed).map_err(|e| {
        BackendError::Internal(format!("invalid HarmonyOS uitest dumpLayout JSON: {e}"))
    })?;
    if !root.is_object() && !root.is_array() {
        return Err(BackendError::Internal(
            "HarmonyOS uitest dumpLayout root must be a JSON object or array".to_string(),
        ));
    }
    let mut nodes = Vec::new();
    collect_harmony_layout_nodes(&root, 0, &mut nodes);
    Ok(nodes)
}

/// Parses raw HarmonyOS `uitest dumpLayout` JSON into unified `mgo_core::UiNode`s.
/// Disabled widgets (`enabled == false`) report `clickable = false` (fail-closed).
pub fn parse_harmony_layout_json(raw_json: &str) -> Result<Vec<UiNode>, BackendError> {
    let parsed = parse_harmony_layout_nodes(raw_json)?;
    Ok(parsed
        .into_iter()
        .map(|n| UiNode {
            id: n.id,
            text: n.text,
            class_name: n.role,
            bounds: n.bounds,
            clickable: n.clickable && n.enabled,
        })
        .collect())
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug, Clone, Copy)]
struct PointerDragStart {
    x: i32,
    y: i32,
    started_at_ms: u64,
}

struct HarmonyStreamState {
    stream_id: u64,
    tx: broadcast::Sender<FramePacket>,
    width: Arc<RwLock<u32>>,
    height: Arc<RwLock<u32>>,
    seq: Arc<AtomicU32>,
    latest_frame: Arc<RwLock<Option<RgbaFrame>>>,
    latest_packet: Arc<RwLock<Option<FramePacket>>>,
    alive: Arc<AtomicBool>,
    stop_tx: Mutex<Option<oneshot::Sender<()>>>,
    task: tokio::task::JoinHandle<()>,
}

impl HarmonyStreamState {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.task.is_finished()
    }

    async fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        if let Some(stop) = self.stop_tx.lock().await.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

impl Drop for HarmonyStreamState {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        if let Ok(mut guard) = self.stop_tx.try_lock()
            && let Some(stop) = guard.take()
        {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

async fn run_hdc_output(
    hdc: &Path,
    args: &[&str],
    op_timeout: Duration,
    op_label: &str,
) -> Result<std::process::Output, BackendError> {
    let mut cmd = Command::new(hdc);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    timeout(op_timeout, cmd.output())
        .await
        .map_err(|_| {
            BackendError::Unavailable(format!(
                "hdc {op_label} timed out after {}ms",
                op_timeout.as_millis()
            ))
        })?
        .map_err(|e| BackendError::Unavailable(format!("hdc {op_label} failed to spawn: {e}")))
}

async fn cleanup_remote_file(hdc: &Path, target: &str, remote_path: &str) {
    let mut cmd = Command::new(hdc);
    cmd.args(["-t", target, "shell", "rm", "-f", remote_path])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let _ = timeout(HDC_CLEANUP_TIMEOUT, cmd.status()).await;
}

async fn transcode_jpeg_to_png(jpeg_bytes: Vec<u8>) -> Result<Vec<u8>, BackendError> {
    let ffmpeg = crate::android::discover_ffmpeg_binary().ok_or_else(|| {
        BackendError::Internal(
            "HarmonyOS snapshot_display returned JPEG but ffmpeg is unavailable to transcode to PNG"
                .to_string(),
        )
    })?;
    let mut child = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "mjpeg",
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            BackendError::Internal(format!("spawn ffmpeg for JPEG transcode failed: {e}"))
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&jpeg_bytes).await;
        let _ = stdin.shutdown().await;
    }

    let out = timeout(HDC_CAPTURE_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| BackendError::Internal("ffmpeg JPEG-to-PNG transcode timed out".to_string()))?
        .map_err(|e| BackendError::Internal(format!("ffmpeg wait failed: {e}")))?;
    if !out.status.success() || !out.stdout.starts_with(PNG_MAGIC) {
        return Err(BackendError::Internal(
            "ffmpeg failed to transcode HarmonyOS JPEG snapshot to PNG".to_string(),
        ));
    }
    Ok(out.stdout)
}

async fn capture_harmony_snapshot(
    hdc: &Path,
    target: &str,
) -> Result<(RgbaFrame, Vec<u8>, u64), BackendError> {
    let t0 = now_ms();
    let capture_id = Uuid::new_v4();
    let remote = format!("/data/local/tmp/mgo_snap_{capture_id}.png");
    let local = TempFileGuard(std::env::temp_dir().join(format!("mgo-hdc-snap-{capture_id}.png")));
    let local_str = local.0.to_string_lossy().to_string();

    let cap_res = run_hdc_output(
        hdc,
        &["-t", target, "shell", "snapshot_display", "-f", &remote],
        HDC_CAPTURE_TIMEOUT,
        "snapshot_display",
    )
    .await;

    let cap = match cap_res {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            cleanup_remote_file(hdc, target, &remote).await;
            let detail = String::from_utf8_lossy(&out.stderr);
            return Err(BackendError::Unavailable(format!(
                "hdc snapshot_display returned error: {}",
                detail.trim()
            )));
        }
        Err(err) => {
            cleanup_remote_file(hdc, target, &remote).await;
            return Err(err);
        }
    };
    let _ = cap;

    // Record the genuine frame capture timestamp immediately after `snapshot_display` completes.
    let captured_at_ms = now_ms();

    let pull_res = run_hdc_output(
        hdc,
        &["-t", target, "file", "recv", &remote, &local_str],
        HDC_CAPTURE_TIMEOUT,
        "file recv",
    )
    .await;

    // Always clean up the remote temp screenshot regardless of `file recv` success or failure.
    cleanup_remote_file(hdc, target, &remote).await;

    let pull = pull_res?;
    if !pull.status.success() {
        let detail = String::from_utf8_lossy(&pull.stderr);
        return Err(BackendError::Unavailable(format!(
            "hdc file recv failed: {}",
            detail.trim()
        )));
    }

    let meta = std::fs::metadata(&local.0)
        .map_err(|e| BackendError::Internal(format!("read local snapshot metadata failed: {e}")))?;
    if meta.len() == 0 || meta.len() as usize > MAX_SNAPSHOT_BYTES {
        return Err(BackendError::Internal(format!(
            "HarmonyOS snapshot size {} out of bounds (1..={MAX_SNAPSHOT_BYTES})",
            meta.len()
        )));
    }
    let raw_bytes = std::fs::read(&local.0)
        .map_err(|e| BackendError::Internal(format!("read local snapshot failed: {e}")))?;
    drop(local);

    let png_bytes = if raw_bytes.starts_with(PNG_MAGIC) {
        raw_bytes
    } else if raw_bytes.starts_with(JPEG_MAGIC) {
        transcode_jpeg_to_png(raw_bytes).await?
    } else {
        return Err(BackendError::Internal(
            "HarmonyOS snapshot_display output was neither valid PNG nor JPEG".to_string(),
        ));
    };

    let png_for_decode = png_bytes.clone();
    let frame =
        tokio::task::spawn_blocking(move || decode_png_to_rgba(&png_for_decode, captured_at_ms))
            .await
            .map_err(|e| BackendError::Internal(format!("png decode task join failed: {e}")))?
            .map_err(BackendError::Internal)?;

    if frame.width == 0 || frame.height == 0 {
        return Err(BackendError::Internal(
            "decoded HarmonyOS snapshot had zero dimensions".to_string(),
        ));
    }

    let elapsed_ms = now_ms().saturating_sub(t0);
    Ok((frame, png_bytes, elapsed_ms))
}

async fn remove_stream_if_matching_id(
    streams: &RwLock<HashMap<String, Arc<HarmonyStreamState>>>,
    target: &str,
    stream_id: u64,
) {
    let mut map = streams.write().await;
    if map
        .get(target)
        .is_some_and(|existing| existing.stream_id == stream_id)
    {
        map.remove(target);
    }
}

/// Parses hardware display corner radii `[top_left, top_right, bottom_right, bottom_left]`
/// in physical pixels from `hdc shell hidumper -s DisplayManagerService` output.
///
/// Zero-clipping rule: if no positive corner radius is reported (or radius is 0), returns
/// `[0.0, 0.0, 0.0, 0.0]` so edge status-bar icons are NEVER clipped.
pub fn parse_harmony_display_corner_radii_px(hidumper_output: &str) -> [f32; 4] {
    // 1. Android-style per-corner RoundedCorners block if surfaced by compatibility layer.
    if hidumper_output.contains("RoundedCorners{[") {
        return crate::android::parse_android_display_corner_radii_px(hidumper_output);
    }

    // 2. Look for `cornerRadius` / `roundedCornerRadius` numeric values.
    for line in hidumper_output.lines() {
        let lower = line.to_ascii_lowercase();
        if !(lower.contains("cornerradius")
            || lower.contains("corner_radius")
            || lower.contains("roundedcorner"))
        {
            continue;
        }
        let after = line
            .split_once(':')
            .or_else(|| line.split_once('='))
            .map(|(_, v)| v.trim())
            .unwrap_or("");
        if after.is_empty() {
            continue;
        }
        let cleaned = after.trim_start_matches('[').trim_end_matches(']').trim();
        let nums: Vec<f32> = cleaned
            .split([',', ' ', '\t'])
            .filter_map(|tok| {
                let s = tok.trim().trim_end_matches("px");
                s.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && (0.0..=500.0).contains(v))
            })
            .collect();
        if nums.len() >= 4 {
            return [nums[0], nums[1], nums[2], nums[3]];
        }
        if let Some(&r) = nums.first() {
            return [r, r, r, r];
        }
    }

    [0.0, 0.0, 0.0, 0.0]
}

/// HarmonyOS backend via `hdc` (`hdc list targets`, `snapshot_display` + `file recv`,
/// `uitest dumpLayout`, `uitest uiInput`, and `aa start`).
/// Fails closed cleanly whenever `hdc` is absent or a target is offline/unauthorized.
pub struct HarmonyOsBackend {
    node_id: String,
    hdc_bin: Option<PathBuf>,
    stream_interval: Duration,
    streams: Arc<RwLock<HashMap<String, Arc<HarmonyStreamState>>>>,
    next_stream_id: AtomicU64,
    known_dimensions: Arc<RwLock<HashMap<String, (u32, u32)>>>,
    display_corner_radii_cache: Arc<RwLock<HashMap<String, [f32; 4]>>>,
    pointer_starts: Mutex<HashMap<String, PointerDragStart>>,
    latencies: Arc<RwLock<HashMap<String, Arc<Mutex<LatencyTracker>>>>>,
    last_discovered_targets: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl HarmonyOsBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self::with_hdc_bin(node_id, discover_hdc_binary())
    }

    /// Creates a `HarmonyOsBackend` bound to an explicit `hdc` binary path (or `None` to
    /// force fail-closed mode), avoiding process-global env var mutation in tests.
    pub fn with_hdc_bin(node_id: impl Into<String>, hdc_bin: Option<PathBuf>) -> Self {
        Self {
            node_id: node_id.into(),
            hdc_bin,
            stream_interval: DEFAULT_STREAM_INTERVAL,
            streams: Arc::new(RwLock::new(HashMap::new())),
            next_stream_id: AtomicU64::new(1),
            known_dimensions: Arc::new(RwLock::new(HashMap::new())),
            display_corner_radii_cache: Arc::new(RwLock::new(HashMap::new())),
            pointer_starts: Mutex::new(HashMap::new()),
            latencies: Arc::new(RwLock::new(HashMap::new())),
            last_discovered_targets: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Overrides the bounded live PNG stream polling interval (clamped >= 10ms).
    pub fn with_stream_interval(mut self, interval: Duration) -> Self {
        self.stream_interval = interval.max(Duration::from_millis(10));
        self
    }

    fn hdc(&self) -> Result<&Path, BackendError> {
        self.hdc_bin.as_deref().ok_or_else(|| {
            BackendError::Unavailable(
                "hdc binary not found (HarmonyOS backend fail-closed; awaiting_hardware)"
                    .to_string(),
            )
        })
    }

    fn parse_and_validate_target(device_id: &str) -> Result<&str, BackendError> {
        let raw = device_id.strip_prefix("harmony:").unwrap_or(device_id);
        validate_hdc_target(raw)
    }

    async fn latency_tracker(&self, target: &str) -> Arc<Mutex<LatencyTracker>> {
        if let Some(existing) = self.latencies.read().await.get(target).cloned() {
            return existing;
        }
        let mut guard = self.latencies.write().await;
        Arc::clone(
            guard
                .entry(target.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(LatencyTracker::new(256)))),
        )
    }

    async fn record_dimensions(&self, target: &str, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.known_dimensions
                .write()
                .await
                .insert(target.to_string(), (width, height));
        }
    }

    async fn list_targets(&self) -> Result<Vec<ParsedHdcTarget>, BackendError> {
        let hdc = self.hdc()?;
        match run_hdc_output(
            hdc,
            &["list", "targets", "-v"],
            HDC_DISCOVER_TIMEOUT,
            "list targets -v",
        )
        .await
        {
            Ok(out) if out.status.success() => Ok(parse_hdc_targets_verbose(
                &String::from_utf8_lossy(&out.stdout),
            )),
            _ => {
                let out = run_hdc_output(
                    hdc,
                    &["list", "targets"],
                    HDC_DISCOVER_TIMEOUT,
                    "list targets",
                )
                .await?;
                if !out.status.success() {
                    return Err(BackendError::Unavailable(format!(
                        "hdc list targets failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    )));
                }
                Ok(parse_hdc_targets_verbose(&String::from_utf8_lossy(
                    &out.stdout,
                )))
            }
        }
    }

    async fn query_device_form_factor(&self, target: &str) -> HarmonyFormFactor {
        let Ok(hdc) = self.hdc() else {
            return HarmonyFormFactor::Mobile;
        };
        let Ok(valid_target) = validate_hdc_target(target) else {
            return HarmonyFormFactor::Mobile;
        };
        match run_hdc_output(
            hdc,
            &[
                "-t",
                valid_target,
                "shell",
                "param",
                "get",
                "const.product.devicetype",
            ],
            HDC_PARAM_TIMEOUT,
            "param get const.product.devicetype",
        )
        .await
        {
            Ok(out) if out.status.success() => {
                parse_harmony_form_factor(&String::from_utf8_lossy(&out.stdout))
            }
            _ => HarmonyFormFactor::Mobile,
        }
    }

    async fn query_display_corner_radii_cached(&self, target: &str) -> [f32; 4] {
        if let Some(cached) = self
            .display_corner_radii_cache
            .read()
            .await
            .get(target)
            .copied()
        {
            return cached;
        }
        let Ok(hdc) = self.hdc() else {
            return [0.0, 0.0, 0.0, 0.0];
        };
        let Ok(valid_target) = validate_hdc_target(target) else {
            return [0.0, 0.0, 0.0, 0.0];
        };
        match run_hdc_output(
            hdc,
            &[
                "-t",
                valid_target,
                "shell",
                "hidumper",
                "-s",
                "DisplayManagerService",
            ],
            HDC_DISPLAY_PROBE_TIMEOUT,
            "hidumper -s DisplayManagerService",
        )
        .await
        {
            Ok(out) if out.status.success() => {
                let radii =
                    parse_harmony_display_corner_radii_px(&String::from_utf8_lossy(&out.stdout));
                self.display_corner_radii_cache
                    .write()
                    .await
                    .insert(target.to_string(), radii);
                radii
            }
            _ => [0.0, 0.0, 0.0, 0.0],
        }
    }

    async fn check_target_ready(&self, target: &str) -> Result<(), BackendError> {
        let targets = self.list_targets().await?;
        let dev = targets
            .into_iter()
            .find(|t| t.target == target)
            .ok_or_else(|| BackendError::DeviceNotFound(format!("harmony:{target}")))?;
        match dev.state {
            ConnectionState::Ready => Ok(()),
            ConnectionState::Unauthorized => Err(BackendError::Unauthorized(format!(
                "HarmonyOS target {target} is unauthorized"
            ))),
            _ => Err(BackendError::Unavailable(format!(
                "HarmonyOS target {target} is {}",
                dev.raw_state
            ))),
        }
    }

    async fn get_live_stream_or_prune(&self, target: &str) -> Option<Arc<HarmonyStreamState>> {
        let candidate = self.streams.read().await.get(target).cloned()?;
        if candidate.is_alive() {
            return Some(candidate);
        }
        let mut map = self.streams.write().await;
        if let Some(cur) = map.get(target) {
            if cur.is_alive() {
                return Some(Arc::clone(cur));
            }
            map.remove(target);
        }
        None
    }

    async fn run_shell_args(
        &self,
        target: &str,
        shell_args: &[String],
        op_label: &str,
    ) -> Result<std::process::Output, BackendError> {
        let hdc = self.hdc()?;
        let t0 = now_ms();
        let mut cmd = Command::new(hdc);
        cmd.args(["-t", target, "shell"])
            .args(shell_args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let out = timeout(HDC_ACTION_TIMEOUT, cmd.output())
            .await
            .map_err(|_| {
                BackendError::Unavailable(format!(
                    "hdc {op_label} timed out after {}ms",
                    HDC_ACTION_TIMEOUT.as_millis()
                ))
            })?
            .map_err(|e| BackendError::Unavailable(format!("hdc {op_label} failed: {e}")))?;

        let elapsed = now_ms().saturating_sub(t0);
        self.latency_tracker(target)
            .await
            .lock()
            .await
            .record(elapsed);

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(BackendError::Unavailable(format!(
                "hdc {op_label} failed: {}",
                stderr.trim()
            )));
        }
        Ok(out)
    }

    async fn run_harmony_key_command(
        &self,
        target: &str,
        args: &[String],
        op_label: &str,
    ) -> Result<std::process::Output, BackendError> {
        match self.run_shell_args(target, args, op_label).await {
            Ok(out) => Ok(out),
            Err(err) if args.len() == 2 && args[0] == "power-shell" && args[1] == "wakeup" => {
                debug!(
                    target = %target,
                    error = %err,
                    "HarmonyOS power-shell wakeup unavailable; falling back to uitest uiInput keyEvent Power"
                );
                let fallback = vec![
                    "uitest".into(),
                    "uiInput".into(),
                    "keyEvent".into(),
                    "Power".into(),
                ];
                self.run_shell_args(target, &fallback, "uitest power wake fallback")
                    .await
            }
            Err(err) => Err(err),
        }
    }
}

#[async_trait]
impl ControlBackend for HarmonyOsBackend {
    fn name(&self) -> &'static str {
        "harmonyos"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        if self.hdc_bin.is_none() {
            let prev: Vec<String> = {
                let mut guard = self
                    .last_discovered_targets
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                guard.drain().collect()
            };
            evict_harmony_probe_snapshots(prev.iter().map(String::as_str));
            return Vec::new();
        }
        let Ok(targets) = self.list_targets().await else {
            let prev: Vec<String> = {
                let mut guard = self
                    .last_discovered_targets
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                guard.drain().collect()
            };
            evict_harmony_probe_snapshots(prev.iter().map(String::as_str));
            return Vec::new();
        };
        let present_targets: std::collections::HashSet<String> =
            targets.iter().map(|t| t.target.clone()).collect();
        let disconnected_targets: Vec<String> = {
            let mut guard = self
                .last_discovered_targets
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let gone: Vec<String> = guard.difference(&present_targets).cloned().collect();
            *guard = present_targets;
            gone
        };
        evict_harmony_probe_snapshots(disconnected_targets.iter().map(String::as_str));

        let ready_targets: std::collections::HashSet<&str> = targets
            .iter()
            .filter(|t| t.state == ConnectionState::Ready)
            .map(|t| t.target.as_str())
            .collect();
        self.display_corner_radii_cache
            .write()
            .await
            .retain(|k, _| ready_targets.contains(k.as_str()));

        let dims = self.known_dimensions.read().await.clone();
        let mut descriptors = Vec::with_capacity(targets.len());
        for entry in targets {
            let ready = entry.state == ConnectionState::Ready;
            let form_factor = if ready {
                self.query_device_form_factor(&entry.target).await
            } else {
                HarmonyFormFactor::Mobile
            };
            let is_desktop = form_factor == HarmonyFormFactor::Desktop;
            record_harmony_probe_snapshot(HarmonyProbeSnapshot {
                target: entry.target.clone(),
                state: entry.state,
                raw_state: entry.raw_state.clone(),
                hdc_available: self.hdc_bin.is_some(),
                is_desktop_2in1: is_desktop,
                updated_at_ms: now_ms(),
            });
            let display_corner_radii_px = if ready && !is_desktop {
                Some(self.query_display_corner_radii_cached(&entry.target).await)
            } else if ready {
                Some([0.0, 0.0, 0.0, 0.0])
            } else {
                None
            };
            let (width, height) = dims.get(&entry.target).copied().unwrap_or((0, 0));
            let (name, platform, detail) = if is_desktop {
                let detail = if ready {
                    "hdc uitest/snapshot_display transport (form_factor=2in1/desktop; awaiting_hardware: physical HarmonyOS Desktop device unverified)".to_string()
                } else {
                    format!(
                        "hdc target state: {} (form_factor=2in1/desktop; fail-closed; awaiting_hardware)",
                        entry.raw_state
                    )
                };
                (
                    format!("HarmonyOS Desktop ({})", entry.target),
                    Platform::HarmonyOsDesktop,
                    detail,
                )
            } else {
                let detail = if ready {
                    "hdc uitest/snapshot_display transport (form_factor=mobile; awaiting_hardware: physical HarmonyOS device unverified)".to_string()
                } else {
                    format!(
                        "hdc target state: {} (fail-closed; awaiting_hardware)",
                        entry.raw_state
                    )
                };
                (
                    format!("HarmonyOS ({})", entry.target),
                    Platform::HarmonyOs,
                    detail,
                )
            };
            descriptors.push(DeviceDescriptor {
                id: format!("harmony:{}", entry.target),
                name,
                platform,
                target_kind: TargetKind::AttachedPhone,
                state: entry.state,
                is_mock: false,
                width,
                height,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: ready,
                    screenshot_rgba: ready,
                    ui_tree: ready,
                    touch: ready,
                    pointer: ready && is_desktop,
                    keyboard: ready,
                    text_input: ready,
                    launch_app: ready,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(detail),
                display_corner_radii_px,
            });
        }
        descriptors
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let hdc = self.hdc()?.to_path_buf();
        let target = Self::parse_and_validate_target(device_id)?.to_string();
        self.check_target_ready(&target).await?;

        if let Some(existing) = self.get_live_stream_or_prune(&target).await {
            return Ok(StreamHandle {
                rx: existing.tx.subscribe(),
                width: *existing.width.read().await,
                height: *existing.height.read().await,
                codec: VideoCodecKind::Png,
                initial_config: existing.latest_packet.read().await.clone(),
                initial_keyframe: None,
            });
        }

        let (frame, png_bytes, elapsed_ms) = capture_harmony_snapshot(&hdc, &target).await?;
        self.latency_tracker(&target)
            .await
            .lock()
            .await
            .record(elapsed_ms);
        self.record_dimensions(&target, frame.width, frame.height)
            .await;

        let width_val = frame.width;
        let height_val = frame.height;
        let initial_pkt = FramePacket {
            seq: 1,
            timestamp_ms: frame.captured_at_ms,
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: width_val,
            height: height_val,
            payload: Bytes::from(png_bytes),
        };

        let (tx, rx) = broadcast::channel(8);
        let stream_id = self.next_stream_id.fetch_add(1, Ordering::SeqCst);
        let width = Arc::new(RwLock::new(width_val));
        let height = Arc::new(RwLock::new(height_val));
        let seq_counter = Arc::new(AtomicU32::new(2));
        let latest_frame = Arc::new(RwLock::new(Some(frame)));
        let latest_packet = Arc::new(RwLock::new(Some(initial_pkt.clone())));
        let alive = Arc::new(AtomicBool::new(true));
        let (stop_tx, mut stop_rx) = oneshot::channel();

        let tx_c = tx.clone();
        let w_c = Arc::clone(&width);
        let h_c = Arc::clone(&height);
        let seq_c = Arc::clone(&seq_counter);
        let lf_c = Arc::clone(&latest_frame);
        let lp_c = Arc::clone(&latest_packet);
        let alive_c = Arc::clone(&alive);
        let dims_c = Arc::clone(&self.known_dimensions);
        let lat_c = self.latency_tracker(&target).await;
        let streams_weak: Weak<RwLock<HashMap<String, Arc<HarmonyStreamState>>>> =
            Arc::downgrade(&self.streams);
        let target_c = target.clone();
        let interval = self.stream_interval;

        let task = tokio::spawn(async move {
            let mut idle_ticks: u8 = 0;
            let mut consecutive_failures: u8 = 0;
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = sleep(interval) => {}
                }
                if !alive_c.load(Ordering::Acquire) {
                    break;
                }
                if tx_c.receiver_count() == 0 {
                    idle_ticks = idle_ticks.saturating_add(1);
                    if idle_ticks >= 2 {
                        debug!(target = %target_c, stream_id, "stopping idle HarmonyOS PNG stream");
                        break;
                    }
                    continue;
                }
                idle_ticks = 0;

                match capture_harmony_snapshot(&hdc, &target_c).await {
                    Ok((f, png, elapsed)) => {
                        consecutive_failures = 0;
                        lat_c.lock().await.record(elapsed);
                        *w_c.write().await = f.width;
                        *h_c.write().await = f.height;
                        dims_c
                            .write()
                            .await
                            .insert(target_c.clone(), (f.width, f.height));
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
                    Err(err) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        warn!(
                            target = %target_c,
                            failures = consecutive_failures,
                            error = %err,
                            "HarmonyOS live snapshot capture failed"
                        );
                        if consecutive_failures >= MAX_CONSECUTIVE_STREAM_FAILURES {
                            break;
                        }
                    }
                }
            }
            alive_c.store(false, Ordering::Release);
            if let Some(streams) = streams_weak.upgrade() {
                remove_stream_if_matching_id(&streams, &target_c, stream_id).await;
            }
        });

        let state = Arc::new(HarmonyStreamState {
            stream_id,
            tx,
            width,
            height,
            seq: seq_counter,
            latest_frame,
            latest_packet,
            alive,
            stop_tx: Mutex::new(Some(stop_tx)),
            task,
        });
        self.streams.write().await.insert(target, state);

        Ok(StreamHandle {
            rx,
            width: width_val,
            height: height_val,
            codec: VideoCodecKind::Png,
            initial_config: Some(initial_pkt),
            initial_keyframe: None,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        let Ok(target) = Self::parse_and_validate_target(device_id) else {
            return Ok(());
        };
        if let Some(state) = self.streams.write().await.remove(target) {
            state.shutdown().await;
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let streams: Vec<_> = { self.streams.write().await.drain().map(|(_, s)| s).collect() };
        let count = streams.len();
        for state in streams {
            state.shutdown().await;
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;
        self.check_target_ready(target).await?;

        // Reuse a genuinely recent frame from an active stream with its honest capture timestamp.
        if let Some(st) = self.get_live_stream_or_prune(target).await
            && let Some(cached) = st.latest_frame.read().await.clone()
            && now_ms().saturating_sub(cached.captured_at_ms) <= STREAM_REUSE_FRESHNESS_MS
        {
            return Ok(cached);
        }

        let (frame, png_bytes, elapsed_ms) = capture_harmony_snapshot(hdc, target).await?;
        self.latency_tracker(target)
            .await
            .lock()
            .await
            .record(elapsed_ms);
        self.record_dimensions(target, frame.width, frame.height)
            .await;

        if let Some(st) = self.get_live_stream_or_prune(target).await {
            *st.width.write().await = frame.width;
            *st.height.write().await = frame.height;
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
        Ok(frame)
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;
        self.check_target_ready(target).await?;

        let now = now_ms();
        if now < min_timestamp_ms {
            let wait_ms = (min_timestamp_ms - now).min(500);
            sleep(Duration::from_millis(wait_ms)).await;
        }

        let (frame, png_bytes, elapsed_ms) = capture_harmony_snapshot(hdc, target).await?;
        self.latency_tracker(target)
            .await
            .lock()
            .await
            .record(elapsed_ms);
        self.record_dimensions(target, frame.width, frame.height)
            .await;

        if let Some(st) = self.get_live_stream_or_prune(target).await {
            *st.width.write().await = frame.width;
            *st.height.write().await = frame.height;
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

        Ok(frame)
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;
        self.check_target_ready(target).await?;

        let dump_id = Uuid::new_v4();
        let remote = format!("/data/local/tmp/mgo_layout_{dump_id}.json");
        let local =
            TempFileGuard(std::env::temp_dir().join(format!("mgo-hdc-layout-{dump_id}.json")));
        let local_str = local.0.to_string_lossy().to_string();

        let dump_res = run_hdc_output(
            hdc,
            &["-t", target, "shell", "uitest", "dumpLayout", "-p", &remote],
            HDC_CAPTURE_TIMEOUT,
            "uitest dumpLayout",
        )
        .await;

        match dump_res {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                cleanup_remote_file(hdc, target, &remote).await;
                return Err(BackendError::Unavailable(format!(
                    "hdc uitest dumpLayout failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            Err(err) => {
                cleanup_remote_file(hdc, target, &remote).await;
                return Err(err);
            }
        }

        let pull_res = run_hdc_output(
            hdc,
            &["-t", target, "file", "recv", &remote, &local_str],
            HDC_CAPTURE_TIMEOUT,
            "file recv layout",
        )
        .await;

        // Always remove the remote layout dump file.
        cleanup_remote_file(hdc, target, &remote).await;

        let pull = pull_res?;
        if !pull.status.success() {
            return Err(BackendError::Unavailable(format!(
                "hdc file recv layout failed: {}",
                String::from_utf8_lossy(&pull.stderr).trim()
            )));
        }

        let meta = std::fs::metadata(&local.0)
            .map_err(|e| BackendError::Internal(format!("read layout metadata failed: {e}")))?;
        if meta.len() as usize > MAX_LAYOUT_JSON_BYTES {
            return Err(BackendError::Internal(format!(
                "HarmonyOS layout JSON exceeded {MAX_LAYOUT_JSON_BYTES}-byte limit"
            )));
        }
        let raw_json = std::fs::read_to_string(&local.0)
            .map_err(|e| BackendError::Internal(format!("read layout JSON failed: {e}")))?;
        drop(local);

        parse_harmony_layout_json(&raw_json)
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let _ = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;

        match event {
            HumanInputEvent::PointerDown { x, y } => {
                let (vx, vy) = validate_harmony_coord(*x, *y)?;
                self.check_target_ready(target).await?;
                self.pointer_starts.lock().await.insert(
                    target.to_string(),
                    PointerDragStart {
                        x: vx,
                        y: vy,
                        started_at_ms: now_ms(),
                    },
                );
                Ok(())
            }
            HumanInputEvent::PointerMove { x, y } => {
                let _ = validate_harmony_coord(*x, *y)?;
                Ok(())
            }
            HumanInputEvent::PointerUp { x, y } => {
                let (vx, vy) = validate_harmony_coord(*x, *y)?;
                self.check_target_ready(target).await?;
                let start = self.pointer_starts.lock().await.remove(target);
                let args: Vec<String> = match start {
                    Some(st)
                        if (st.x - vx).abs() + (st.y - vy).abs() >= DRAG_DISTANCE_THRESHOLD_PX =>
                    {
                        let dur = now_ms().saturating_sub(st.started_at_ms).clamp(80, 5_000) as u32;
                        let velocity = compute_swipe_velocity(st.x, st.y, vx, vy, dur);
                        vec![
                            "uitest".into(),
                            "uiInput".into(),
                            "drag".into(),
                            st.x.to_string(),
                            st.y.to_string(),
                            vx.to_string(),
                            vy.to_string(),
                            velocity.to_string(),
                        ]
                    }
                    _ => vec![
                        "uitest".into(),
                        "uiInput".into(),
                        "click".into(),
                        vx.to_string(),
                        vy.to_string(),
                    ],
                };
                self.run_shell_args(target, &args, "uitest human pointer")
                    .await?;
                Ok(())
            }
            HumanInputEvent::KeyPress { key } => {
                let args = build_harmony_key_args(key)?;
                if self.get_live_stream_or_prune(target).await.is_none() {
                    self.check_target_ready(target).await?;
                }
                self.run_harmony_key_command(target, &args, "uitest human keyEvent")
                    .await?;
                Ok(())
            }
        }
    }

    async fn inject_human_text(&self, device_id: &str, text: &str) -> Result<(), BackendError> {
        let _ = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;
        let args = build_harmony_action_args(&Action::Text {
            text: text.to_string(),
        })?;
        if self.get_live_stream_or_prune(target).await.is_none() {
            self.check_target_ready(target).await?;
        }
        self.run_shell_args(target, &args, "uitest human inputText")
            .await?;
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let _ = self.hdc()?;
        let target = Self::parse_and_validate_target(device_id)?;
        let args = build_harmony_action_args(action)?;
        self.check_target_ready(target).await?;

        if simulate_unknown {
            return Ok(ActionExecResult::unknown(
                "simulated transport disconnect after dispatch (outcome unknown; sealed)",
            ));
        }

        let out = if matches!(action, Action::Key { .. }) {
            self.run_harmony_key_command(target, &args, action.kind_name())
                .await?
        } else {
            self.run_shell_args(target, &args, action.kind_name())
                .await?
        };
        if matches!(action, Action::LaunchApp { .. }) {
            let stdout_lower = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
            let stderr_lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            if stdout_lower.contains("error: failed to start ability")
                || stderr_lower.contains("error: failed to start ability")
            {
                return Err(BackendError::Unavailable(
                    "HarmonyOS aa start reported ability launch failure".to_string(),
                ));
            }
        }

        let detail = match action {
            Action::Text { text } => format!(
                "hdc uitest inputText executed ({} chars, redacted)",
                text.chars().count()
            ),
            Action::LaunchApp { app_id } => format!("hdc aa start executed for {app_id}"),
            other => format!("hdc {} action executed", other.kind_name()),
        };
        Ok(ActionExecResult::ok(detail))
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        let Ok(target) = Self::parse_and_validate_target(device_id) else {
            return LatencyStats::default();
        };
        let tracker = self.latencies.read().await.get(target).cloned();
        match tracker {
            Some(t) => t.lock().await.stats(),
            None => LatencyStats::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use mgo_core::encode_rgba_to_png;

    #[test]
    fn parses_hdc_targets_standard_and_verbose_states() {
        assert!(parse_hdc_targets("[Empty]\n").is_empty());
        assert!(parse_hdc_targets_verbose("[Empty]\n[Fail]Connect failed\n").is_empty());
        assert_eq!(
            parse_hdc_targets("ABC123\nDEF456\n"),
            vec!["ABC123", "DEF456"]
        );

        let verbose = "\
FMR0224110001234\tUSB\tConnected\tlocalhost
127.0.0.1:5555\tTCP\tReady\tlocalhost
FMR0224110009999\tUSB\tOffline\tlocalhost
FMR0224110008888\tUSB\tUnauthorized\tlocalhost
FMR0224110007777\tUSB\tUnknown\tlocalhost
bad;injected\tUSB\tConnected\tlocalhost
";
        let parsed = parse_hdc_targets_verbose(verbose);
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0].target, "FMR0224110001234");
        assert_eq!(parsed[0].transport.as_deref(), Some("USB"));
        assert_eq!(parsed[0].state, ConnectionState::Ready);
        assert_eq!(parsed[1].target, "127.0.0.1:5555");
        assert_eq!(parsed[1].state, ConnectionState::Ready);
        assert_eq!(parsed[2].state, ConnectionState::Offline);
        assert_eq!(parsed[3].state, ConnectionState::Unauthorized);
        assert_eq!(parsed[4].state, ConnectionState::Unavailable);

        assert_eq!(
            parse_hdc_targets(verbose),
            vec!["FMR0224110001234", "127.0.0.1:5555"]
        );
    }

    #[test]
    fn discovers_hdc_in_precedence_order() {
        let root = std::env::temp_dir().join(format!("mgo-hdc-discover-{}", Uuid::new_v4()));
        let bin = hdc_binary_name();
        let explicit = root.join("explicit").join(bin);
        let path_dir = root.join("path_dir");
        let path_bin = path_dir.join(bin);
        let sdk_root = root.join("sdk");
        let sdk_old = sdk_root.join("11").join("toolchains").join(bin);
        let sdk_new = sdk_root.join("14").join("toolchains").join(bin);
        let direct = root.join("direct").join(bin);

        for p in [&explicit, &path_bin, &sdk_old, &sdk_new, &direct] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"fake-hdc").unwrap();
        }

        // 1. Explicit HDC_BIN wins
        assert_eq!(
            discover_hdc_in_roots(
                Some(&explicit),
                std::slice::from_ref(&path_dir),
                std::slice::from_ref(&sdk_root),
                std::slice::from_ref(&direct),
                bin,
            ),
            Some(explicit.clone())
        );

        // 2. PATH wins when HDC_BIN absent
        assert_eq!(
            discover_hdc_in_roots(
                None,
                std::slice::from_ref(&path_dir),
                std::slice::from_ref(&sdk_root),
                std::slice::from_ref(&direct),
                bin,
            ),
            Some(path_bin.clone())
        );

        // 3. Newest SDK versioned subdir wins when PATH absent
        assert_eq!(
            discover_hdc_in_roots(
                None,
                &[],
                std::slice::from_ref(&sdk_root),
                std::slice::from_ref(&direct),
                bin,
            ),
            Some(sdk_new.clone())
        );

        // 4. Direct candidate wins when SDK absent
        assert_eq!(
            discover_hdc_in_roots(None, &[], &[], std::slice::from_ref(&direct), bin),
            Some(direct.clone())
        );

        // 5. None when nothing exists
        assert_eq!(discover_hdc_in_roots(None, &[], &[], &[], bin), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn harmony_target_and_coord_validation_blocks_injection() {
        assert_eq!(
            validate_hdc_target("FMR0224110001234").unwrap(),
            "FMR0224110001234"
        );
        assert_eq!(
            validate_hdc_target("127.0.0.1:5555").unwrap(),
            "127.0.0.1:5555"
        );
        for bad in [
            "",
            "-f",
            "dev;id",
            "dev|cat",
            "$(whoami)",
            "dev`id`",
            "dev name",
            "dev\nid",
        ] {
            assert!(
                validate_hdc_target(bad).is_err(),
                "expected target rejection for {bad:?}"
            );
        }

        assert_eq!(validate_harmony_coord(0, 0).unwrap(), (0, 0));
        assert_eq!(validate_harmony_coord(1080, 2340).unwrap(), (1080, 2340));
        assert!(validate_harmony_coord(-1, 10).is_err());
        assert!(validate_harmony_coord(10, -5).is_err());
        assert!(validate_harmony_coord(MAX_COORD + 1, 10).is_err());
    }

    #[test]
    fn harmony_key_allowlist_blocks_shell_injection_and_unknown_tokens() {
        assert_eq!(validate_harmony_key("Home").unwrap(), "Home");
        assert_eq!(validate_harmony_key("Back").unwrap(), "Back");
        assert_eq!(validate_harmony_key("AppSwitch").unwrap(), "2078");
        assert_eq!(validate_harmony_key("AppSwitcher").unwrap(), "2078");
        assert_eq!(validate_harmony_key("Recents").unwrap(), "2078");
        assert_eq!(validate_harmony_key("RecentApps").unwrap(), "2078");
        assert_eq!(validate_harmony_key("Overview").unwrap(), "2078");
        assert_eq!(validate_harmony_key("Multitask").unwrap(), "2078");
        assert_eq!(validate_harmony_key("app_switch").unwrap(), "2078");
        assert_eq!(validate_harmony_key("Power").unwrap(), "Power");
        assert_eq!(validate_harmony_key("Enter").unwrap(), "2054");
        assert_eq!(validate_harmony_key("VolumeUp").unwrap(), "16");
        assert_eq!(validate_harmony_key("VolumeDown").unwrap(), "17");
        assert_eq!(validate_harmony_key("KEY_2054").unwrap(), "2054");
        assert_eq!(validate_harmony_key("2054").unwrap(), "2054");

        for bad in [
            "",
            "Home; id",
            "Back | cat /etc/passwd",
            "$(reboot)",
            "`whoami`",
            "Home\nid",
            "a'b",
            "a\"b",
            "reboot",
            "0",
            "99999",
            "KEY_0",
        ] {
            assert!(
                validate_harmony_key(bad).is_err(),
                "expected key rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn posix_single_quote_neutralizes_metacharacters_and_rejects_controls() {
        assert_eq!(
            posix_single_quote("hello; $(id) | `uname`").unwrap(),
            "'hello; $(id) | `uname`'"
        );
        assert_eq!(posix_single_quote("it's ok").unwrap(), "'it'\\''s ok'");
        assert!(posix_single_quote("bad\nline").is_err());
        assert!(posix_single_quote("bad\rline").is_err());
        assert!(posix_single_quote("bad\tline").is_err());
        assert!(posix_single_quote("bad\0nul").is_err());
        assert!(posix_single_quote("bad\x1besc").is_err());
        assert!(posix_single_quote("bad\x7fdel").is_err());
    }

    #[test]
    fn parses_generic_harmony_launch_target_strictly() {
        assert_eq!(
            parse_harmony_launch_target("com.example.demo").unwrap(),
            ("com.example.demo".to_string(), "EntryAbility".to_string())
        );
        assert_eq!(
            parse_harmony_launch_target("com.example.demo/MainAbility").unwrap(),
            ("com.example.demo".to_string(), "MainAbility".to_string())
        );
        for bad in [
            "",
            "-b",
            "com.example;id",
            "com.example/Ability;id",
            "com.example/A/B",
            "com.example/-Ability",
            "com.example/$(id)",
            "com.example/`id`",
            "com.example/Ability\nid",
            "com.example/ ",
        ] {
            assert!(
                parse_harmony_launch_target(bad).is_err(),
                "expected launch target rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn builds_safe_harmony_action_args() {
        assert_eq!(
            build_harmony_action_args(&Action::Tap { x: 120, y: 340 }).unwrap(),
            vec!["uitest", "uiInput", "click", "120", "340"]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Swipe {
                x1: 100,
                y1: 500,
                x2: 100,
                y2: 100,
                duration_ms: 400
            })
            .unwrap(),
            vec![
                "uitest", "uiInput", "swipe", "100", "500", "100", "100", "1000"
            ]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Key {
                key: "VolumeUp".into()
            })
            .unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "16"]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Key {
                key: "AppSwitch".into()
            })
            .unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2078"]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Key { key: "Home".into() }).unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "Home"]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Key { key: "Back".into() }).unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "Back"]
        );
        assert_eq!(
            build_harmony_action_args(&Action::Text {
                text: "a'b; $(id)".into()
            })
            .unwrap(),
            vec![
                "uitest",
                "uiInput",
                "inputText",
                "0",
                "0",
                "'a'\\''b; $(id)'"
            ]
        );
        assert_eq!(
            build_harmony_action_args(&Action::LaunchApp {
                app_id: "com.acme.sample/CustomAbility".into()
            })
            .unwrap(),
            vec![
                "aa",
                "start",
                "-b",
                "com.acme.sample",
                "-a",
                "CustomAbility"
            ]
        );
        assert!(build_harmony_action_args(&Action::Text { text: "".into() }).is_err());
        assert!(build_harmony_action_args(&Action::Tap { x: -5, y: 10 }).is_err());
    }

    #[test]
    fn parses_harmony_bounds_and_dump_layout_json() {
        assert_eq!(
            parse_harmony_bounds("[10,20][110,80]"),
            Some([10, 20, 110, 80])
        );
        assert_eq!(
            parse_harmony_bounds("[-4, 12][1080, 2340]"),
            Some([-4, 12, 1080, 2340])
        );
        assert_eq!(parse_harmony_bounds("invalid"), None);

        let layout_json = r#"{
            "attributes": {
                "bounds": "[0,0][1080,2340]",
                "clickable": "false",
                "enabled": "true",
                "id": "",
                "text": "",
                "type": "Column",
                "visible": "true"
            },
            "children": [
                {
                    "attributes": {
                        "accessibilityId": "101",
                        "bounds": "[40,200][520,310]",
                        "clickable": "true",
                        "enabled": "true",
                        "id": "btn_submit",
                        "text": "Submit",
                        "type": "Button",
                        "visible": "true"
                    },
                    "children": []
                },
                {
                    "attributes": {
                        "bounds": "[40,340][520,450]",
                        "clickable": true,
                        "enabled": false,
                        "key": "btn_disabled",
                        "description": "Unavailable Action",
                        "role": "Button",
                        "visible": true
                    },
                    "children": []
                },
                {
                    "attributes": {
                        "bounds": "[0,0][10,10]",
                        "clickable": "true",
                        "enabled": "true",
                        "id": "hidden_btn",
                        "text": "Hidden",
                        "type": "Button",
                        "visible": "false"
                    },
                    "children": []
                }
            ]
        }"#;

        let rich = parse_harmony_layout_nodes(layout_json).unwrap();
        assert_eq!(rich.len(), 2);
        assert_eq!(rich[0].id, "btn_submit");
        assert_eq!(rich[0].text, "Submit");
        assert_eq!(rich[0].role, "Button");
        assert_eq!(rich[0].bounds, [40, 200, 520, 310]);
        assert!(rich[0].clickable);
        assert!(rich[0].enabled);

        assert_eq!(rich[1].id, "btn_disabled");
        assert_eq!(rich[1].text, "Unavailable Action");
        assert_eq!(rich[1].role, "Button");
        assert!(rich[1].clickable);
        assert!(!rich[1].enabled);

        let ui_nodes = parse_harmony_layout_json(layout_json).unwrap();
        assert_eq!(ui_nodes.len(), 2);
        assert!(ui_nodes[0].clickable);
        // Disabled button must fail closed as non-clickable in UiNode
        assert!(!ui_nodes[1].clickable);

        assert!(parse_harmony_layout_json("").is_err());
        assert!(parse_harmony_layout_json("{not valid json").is_err());
    }

    #[test]
    fn parse_harmony_form_factor_maps_desktop_and_falls_back_to_mobile() {
        assert_eq!(
            parse_harmony_form_factor("2in1\n"),
            HarmonyFormFactor::Desktop
        );
        assert_eq!(
            parse_harmony_form_factor("  2IN1  "),
            HarmonyFormFactor::Desktop
        );
        assert_eq!(parse_harmony_form_factor("pc"), HarmonyFormFactor::Desktop);
        assert_eq!(
            parse_harmony_form_factor("Desktop\r\n"),
            HarmonyFormFactor::Desktop
        );
        assert_eq!(
            parse_harmony_form_factor("const.product.devicetype = 2in1"),
            HarmonyFormFactor::Desktop
        );
        assert_eq!(
            parse_harmony_form_factor("phone\n"),
            HarmonyFormFactor::Mobile
        );
        assert_eq!(
            parse_harmony_form_factor("default"),
            HarmonyFormFactor::Mobile
        );
        assert_eq!(
            parse_harmony_form_factor("tablet"),
            HarmonyFormFactor::Mobile
        );
        assert_eq!(parse_harmony_form_factor(""), HarmonyFormFactor::Mobile);
        assert_eq!(
            parse_harmony_form_factor("   \n  "),
            HarmonyFormFactor::Mobile
        );
    }

    #[tokio::test]
    async fn missing_hdc_fails_closed_cleanly() {
        let backend = HarmonyOsBackend::with_hdc_bin("node-test", None);
        assert!(backend.discover().await.is_empty());
        assert!(matches!(
            backend.start_stream("harmony:DEV1").await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend.latest_rgba("harmony:DEV1").await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend.fresh_rgba_after("harmony:DEV1", 0).await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend.ui_tree("harmony:DEV1").await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend
                .inject_human_input(
                    "harmony:DEV1",
                    &HumanInputEvent::PointerDown { x: 10, y: 20 }
                )
                .await,
            Err(BackendError::Unavailable(_))
        ));
        assert!(matches!(
            backend
                .execute_action("harmony:DEV1", &Action::Home, false)
                .await,
            Err(BackendError::Unavailable(_))
        ));
    }

    #[cfg(unix)]
    mod fake_hdc_tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        struct FakeHdcFixture {
            dir: PathBuf,
            bin_path: PathBuf,
            log_path: PathBuf,
            targets_path: PathBuf,
            remote_fs_dir: PathBuf,
            devicetype_dir: PathBuf,
            fail_recv_flag: PathBuf,
            frame_counter_path: PathBuf,
        }

        impl FakeHdcFixture {
            fn new() -> Self {
                let dir = std::env::temp_dir().join(format!("mgo-fake-hdc-{}", Uuid::new_v4()));
                let remote_fs_dir = dir.join("remote_fs");
                let devicetype_dir = dir.join("devicetype");
                std::fs::create_dir_all(&remote_fs_dir).unwrap();
                std::fs::create_dir_all(&devicetype_dir).unwrap();

                let frame_a = Self::make_png_bytes(48, 80, [30, 120, 220, 255]);
                let frame_b = Self::make_png_bytes(48, 80, [220, 90, 40, 255]);
                let png_a = dir.join("frame_a.png");
                let png_b = dir.join("frame_b.png");
                std::fs::write(&png_a, &frame_a).unwrap();
                std::fs::write(&png_b, &frame_b).unwrap();

                let layout_fixture = dir.join("layout_fixture.json");
                std::fs::write(
                    &layout_fixture,
                    r#"{
                        "attributes": {"type": "root", "bounds": "[0,0][48,80]", "visible": "true"},
                        "children": [
                            {
                                "attributes": {
                                    "id": "nav_home",
                                    "text": "Home Tab",
                                    "type": "Button",
                                    "bounds": "[4,60][24,78]",
                                    "clickable": "true",
                                    "enabled": "true",
                                    "visible": "true"
                                },
                                "children": []
                            },
                            {
                                "attributes": {
                                    "id": "btn_locked",
                                    "text": "Locked",
                                    "type": "Button",
                                    "bounds": "[26,60][44,78]",
                                    "clickable": "true",
                                    "enabled": "false",
                                    "visible": "true"
                                },
                                "children": []
                            }
                        ]
                    }"#,
                )
                .unwrap();

                let targets_path = dir.join("targets.txt");
                std::fs::write(
                    &targets_path,
                    "HARMONY01\tUSB\tConnected\tlocalhost\nHARMONY_OFF\tUSB\tOffline\tlocalhost\nHARMONY_UNAUTH\tUSB\tUnauthorized\tlocalhost\n",
                )
                .unwrap();

                let log_path = dir.join("hdc.log");
                std::fs::write(&log_path, "").unwrap();
                let fail_recv_flag = dir.join("fail_recv");
                let frame_counter_path = dir.join("frame_counter");
                std::fs::write(&frame_counter_path, "0").unwrap();

                let bin_path = dir.join("hdc");
                let script = format!(
                    r#"#!/bin/sh
set -eu
DIR="{dir}"
LOG="{log}"
TARGETS="{targets}"
REMOTE="{remote}"
DEVTYPES="{devtypes}"
FAIL_RECV="{fail_recv}"
COUNTER="{counter}"
PNG_A="{png_a}"
PNG_B="{png_b}"
LAYOUT="{layout}"

printf '%s\n' "$*" >> "$LOG"

if [ "${{1:-}}" = "list" ] && [ "${{2:-}}" = "targets" ]; then
    cat "$TARGETS"
    exit 0
fi

if [ "${{1:-}}" = "-t" ]; then
    TARGET="$2"
    shift 2
else
    echo "missing -t target" >&2
    exit 1
fi

SUB="${{1:-}}"
shift || true

if [ "$SUB" = "shell" ]; then
    CMD="${{1:-}}"
    shift || true
    if [ "$CMD" = "snapshot_display" ] && [ "${{1:-}}" = "-f" ]; then
        RPATH="$2"
        BASE="$(basename "$RPATH")"
        N="$(cat "$COUNTER")"
        N=$((N + 1))
        printf '%s' "$N" > "$COUNTER"
        if [ $((N % 2)) -eq 1 ]; then
            cp "$PNG_A" "$REMOTE/$BASE"
        else
            cp "$PNG_B" "$REMOTE/$BASE"
        fi
        echo "write to $RPATH success"
        exit 0
    elif [ "$CMD" = "uitest" ] && [ "${{1:-}}" = "dumpLayout" ] && [ "${{2:-}}" = "-p" ]; then
        RPATH="$3"
        BASE="$(basename "$RPATH")"
        cp "$LAYOUT" "$REMOTE/$BASE"
        echo "DumpLayout saved to:$RPATH"
        exit 0
    elif [ "$CMD" = "rm" ] && [ "${{1:-}}" = "-f" ]; then
        RPATH="$2"
        BASE="$(basename "$RPATH")"
        rm -f "$REMOTE/$BASE"
        exit 0
    elif [ "$CMD" = "uitest" ] && [ "${{1:-}}" = "uiInput" ]; then
        exit 0
    elif [ "$CMD" = "aa" ] && [ "${{1:-}}" = "start" ]; then
        echo "start ability successfully."
        exit 0
    elif [ "$CMD" = "param" ] && [ "${{1:-}}" = "get" ] && [ "${{2:-}}" = "const.product.devicetype" ]; then
        if [ -f "$DEVTYPES/$TARGET" ]; then
            cat "$DEVTYPES/$TARGET"
            exit 0
        fi
        exit 1
    fi
    echo "unsupported shell cmd: $CMD $*" >&2
    exit 1
elif [ "$SUB" = "file" ] && [ "${{1:-}}" = "recv" ]; then
    if [ -f "$FAIL_RECV" ]; then
        echo "simulated recv failure" >&2
        exit 1
    fi
    RPATH="$2"
    LPATH="$3"
    BASE="$(basename "$RPATH")"
    if [ ! -f "$REMOTE/$BASE" ]; then
        echo "remote file missing: $RPATH" >&2
        exit 1
    fi
    cp "$REMOTE/$BASE" "$LPATH"
    exit 0
fi

echo "unsupported hdc invocation: $SUB $*" >&2
exit 1
"#,
                    dir = dir.display(),
                    log = log_path.display(),
                    targets = targets_path.display(),
                    remote = remote_fs_dir.display(),
                    devtypes = devicetype_dir.display(),
                    fail_recv = fail_recv_flag.display(),
                    counter = frame_counter_path.display(),
                    png_a = png_a.display(),
                    png_b = png_b.display(),
                    layout = layout_fixture.display(),
                );
                std::fs::write(&bin_path, script).unwrap();
                std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755))
                    .unwrap();

                Self {
                    dir,
                    bin_path,
                    log_path,
                    targets_path,
                    remote_fs_dir,
                    devicetype_dir,
                    fail_recv_flag,
                    frame_counter_path,
                }
            }

            fn make_png_bytes(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
                let mut rgba = Vec::with_capacity((width * height * 4) as usize);
                for _ in 0..(width * height) {
                    rgba.extend_from_slice(&color);
                }
                encode_rgba_to_png(&RgbaFrame {
                    width,
                    height,
                    captured_at_ms: 0,
                    rgba,
                })
                .unwrap()
            }

            fn set_targets(&self, content: &str) {
                std::fs::write(&self.targets_path, content).unwrap();
            }

            fn set_devicetype(&self, target: &str, value: &str) {
                std::fs::write(self.devicetype_dir.join(target), value).unwrap();
            }

            fn clear_log(&self) {
                std::fs::write(&self.log_path, "").unwrap();
            }

            fn read_log(&self) -> String {
                std::fs::read_to_string(&self.log_path).unwrap()
            }

            fn remote_file_count(&self) -> usize {
                std::fs::read_dir(&self.remote_fs_dir).unwrap().count()
            }

            fn capture_count(&self) -> u32 {
                std::fs::read_to_string(&self.frame_counter_path)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap_or(0)
            }

            fn backend(&self) -> HarmonyOsBackend {
                HarmonyOsBackend::with_hdc_bin("node-test", Some(self.bin_path.clone()))
                    .with_stream_interval(Duration::from_millis(25))
            }
        }

        impl Drop for FakeHdcFixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        #[tokio::test]
        async fn fake_hdc_discovery_handles_empty_ready_offline_and_unauthorized() {
            let fx = FakeHdcFixture::new();
            let backend = fx.backend();

            // [Empty] -> zero devices
            fx.set_targets("[Empty]\n");
            assert!(backend.discover().await.is_empty());

            // Mixed states -> honest states and fail-closed capabilities
            fx.set_targets(
                "HARMONY01\tUSB\tConnected\tlocalhost\nHARMONY_OFF\tUSB\tOffline\tlocalhost\nHARMONY_UNAUTH\tUSB\tUnauthorized\tlocalhost\n",
            );
            let devs = backend.discover().await;
            assert_eq!(devs.len(), 3);

            assert_eq!(devs[0].id, "harmony:HARMONY01");
            assert_eq!(devs[0].platform, Platform::HarmonyOs);
            assert_eq!(devs[0].state, ConnectionState::Ready);
            assert!(!devs[0].is_mock);
            assert!(devs[0].capabilities.video_stream);
            assert!(devs[0].capabilities.screenshot_rgba);
            assert!(devs[0].capabilities.ui_tree);
            assert!(devs[0].capabilities.touch);
            assert!(devs[0].capabilities.launch_app);
            assert!(
                devs[0]
                    .detail
                    .as_deref()
                    .unwrap_or("")
                    .contains("awaiting_hardware")
            );

            assert_eq!(devs[1].state, ConnectionState::Offline);
            assert!(!devs[1].capabilities.touch);
            assert!(!devs[1].capabilities.video_stream);
            assert!(!devs[1].capabilities.screenshot_rgba);

            assert_eq!(devs[2].state, ConnectionState::Unauthorized);
            assert!(!devs[2].capabilities.touch);
            assert!(!devs[2].capabilities.ui_tree);

            // Offline / Unauthorized / Unknown targets fail closed on actions & observe
            assert!(matches!(
                backend
                    .execute_action("harmony:HARMONY_OFF", &Action::Home, false)
                    .await,
                Err(BackendError::Unavailable(_))
            ));
            assert!(matches!(
                backend
                    .execute_action("harmony:HARMONY_UNAUTH", &Action::Home, false)
                    .await,
                Err(BackendError::Unauthorized(_))
            ));
            assert!(matches!(
                backend
                    .execute_action("harmony:MISSING", &Action::Home, false)
                    .await,
                Err(BackendError::DeviceNotFound(_))
            ));
        }

        #[tokio::test]
        async fn fake_hdc_capture_stream_honest_timestamps_and_temp_cleanup() {
            let fx = FakeHdcFixture::new();
            let backend = fx.backend();

            // 1. Single capture decodes real PNG dimensions and cleans up remote temp file
            let before = now_ms();
            let frame = backend.latest_rgba("harmony:HARMONY01").await.unwrap();
            let after = now_ms();
            assert_eq!(frame.width, 48);
            assert_eq!(frame.height, 80);
            assert!(frame.captured_at_ms >= before && frame.captured_at_ms <= after);
            assert_eq!(fx.remote_file_count(), 0);
            assert!(
                fx.read_log()
                    .contains("snapshot_display -f /data/local/tmp/mgo_snap_")
            );
            assert!(
                fx.read_log()
                    .contains("shell rm -f /data/local/tmp/mgo_snap_")
            );

            // Latency stats populated from real capture
            let stats = backend.latency_stats("harmony:HARMONY01").await;
            assert!(stats.sample_count >= 1);

            // Discover now reports genuine observed dimensions
            let devs = backend.discover().await;
            assert_eq!(devs[0].width, 48);
            assert_eq!(devs[0].height, 80);

            // 2. Remote temp file is STILL cleaned up if `hdc file recv` fails
            std::fs::write(&fx.fail_recv_flag, b"1").unwrap();
            let err = backend.latest_rgba("harmony:HARMONY01").await.unwrap_err();
            assert!(matches!(err, BackendError::Unavailable(_)));
            assert_eq!(fx.remote_file_count(), 0);
            let _ = std::fs::remove_file(&fx.fail_recv_flag);

            // 3. Live PNG stream emits genuine packets, preserves honest timestamps, and cleans up on drop
            let mut handle = backend.start_stream("harmony:HARMONY01").await.unwrap();
            assert_eq!(handle.codec, VideoCodecKind::Png);
            assert_eq!(handle.width, 48);
            assert_eq!(handle.height, 80);
            let init_pkt = handle.initial_config.clone().expect("initial PNG packet");
            assert_eq!(init_pkt.seq, 1);
            assert!(init_pkt.payload.starts_with(PNG_MAGIC));

            // Receive a second live frame from the background stream loop
            let next_pkt = timeout(Duration::from_secs(5), handle.rx.recv())
                .await
                .expect("stream frame within 5s")
                .expect("broadcast ok");
            assert!(next_pkt.seq >= 2);
            assert_eq!(next_pkt.codec, VideoCodecKind::Png);
            assert_eq!(next_pkt.width, 48);
            assert_eq!(next_pkt.height, 80);
            assert!(next_pkt.timestamp_ms >= init_pkt.timestamp_ms);

            // `latest_rgba` reuses recent stream frame with its exact genuine timestamp (not forged!)
            let cached = backend.latest_rgba("harmony:HARMONY01").await.unwrap();
            assert_eq!(cached.width, 48);
            assert_eq!(cached.height, 80);
            assert!(cached.captured_at_ms >= init_pkt.timestamp_ms);

            // `fresh_rgba_after` captures a genuinely newer frame at or after min_timestamp_ms
            let min_ts = now_ms() + 15;
            let fresh = backend
                .fresh_rgba_after("harmony:HARMONY01", min_ts)
                .await
                .unwrap();
            assert!(fresh.captured_at_ms >= min_ts);

            // Dropping StreamHandle automatically shuts down and prunes the idle stream task.
            // Poll with a bounded deadline so loaded CI runners never race a fixed sleep.
            drop(handle);
            let prune_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while !backend.streams.read().await.is_empty() {
                assert!(
                    tokio::time::Instant::now() < prune_deadline,
                    "idle HarmonyOS stream was not pruned within 3s after dropping StreamHandle"
                );
                sleep(Duration::from_millis(20)).await;
            }
            assert!(backend.streams.read().await.is_empty());
            assert_eq!(fx.remote_file_count(), 0);

            // Explicit stop_stream works cleanly too
            let _handle2 = backend.start_stream("harmony:HARMONY01").await.unwrap();
            assert!(!backend.streams.read().await.is_empty());
            backend.stop_stream("harmony:HARMONY01").await.unwrap();
            assert!(backend.streams.read().await.is_empty());
        }

        #[tokio::test]
        async fn fake_hdc_never_forges_timestamp_on_cached_stream_frame() {
            let fx = FakeHdcFixture::new();
            // Slow poll interval so initial cached frame stays current across our 35ms sleep.
            let backend = HarmonyOsBackend::with_hdc_bin("node-test", Some(fx.bin_path.clone()))
                .with_stream_interval(Duration::from_millis(350));

            let _handle = backend.start_stream("harmony:HARMONY01").await.unwrap();
            let count_after_init = fx.capture_count();
            assert_eq!(count_after_init, 1);

            let first = backend.latest_rgba("harmony:HARMONY01").await.unwrap();
            sleep(Duration::from_millis(35)).await;
            let second = backend.latest_rgba("harmony:HARMONY01").await.unwrap();

            // Reused cached frame must preserve its exact genuine capture timestamp (never forged to now_ms())
            assert_eq!(fx.capture_count(), count_after_init);
            assert_eq!(second.captured_at_ms, first.captured_at_ms);
            assert!(second.captured_at_ms < now_ms());

            // fresh_rgba_after forces a genuinely new capture with a strictly newer timestamp
            let min_ts = now_ms() + 10;
            let fresh = backend
                .fresh_rgba_after("harmony:HARMONY01", min_ts)
                .await
                .unwrap();
            assert!(fx.capture_count() > count_after_init);
            assert!(fresh.captured_at_ms >= min_ts);
            assert!(fresh.captured_at_ms > first.captured_at_ms);

            backend.stop_stream("harmony:HARMONY01").await.unwrap();
        }

        #[tokio::test]
        async fn fake_hdc_ui_tree_pulls_parses_and_cleans_remote_json() {
            let fx = FakeHdcFixture::new();
            let backend = fx.backend();

            let nodes = backend.ui_tree("harmony:HARMONY01").await.unwrap();
            assert_eq!(nodes.len(), 2);
            assert_eq!(nodes[0].id, "nav_home");
            assert_eq!(nodes[0].text, "Home Tab");
            assert_eq!(nodes[0].class_name, "Button");
            assert_eq!(nodes[0].bounds, [4, 60, 24, 78]);
            assert!(nodes[0].clickable);

            assert_eq!(nodes[1].id, "btn_locked");
            assert!(!nodes[1].clickable);

            // Verify remote layout dump was cleaned up
            assert_eq!(fx.remote_file_count(), 0);
            let log = fx.read_log();
            assert!(log.contains("uitest dumpLayout -p /data/local/tmp/mgo_layout_"));
            assert!(log.contains("shell rm -f /data/local/tmp/mgo_layout_"));
        }

        #[tokio::test]
        async fn fake_hdc_actions_human_input_and_injection_rejection() {
            let fx = FakeHdcFixture::new();
            let backend = fx.backend();
            fx.clear_log();

            // Valid actions
            backend
                .execute_action("harmony:HARMONY01", &Action::Tap { x: 100, y: 200 }, false)
                .await
                .unwrap();
            backend
                .execute_action(
                    "harmony:HARMONY01",
                    &Action::Swipe {
                        x1: 50,
                        y1: 500,
                        x2: 50,
                        y2: 100,
                        duration_ms: 400,
                    },
                    false,
                )
                .await
                .unwrap();
            backend
                .execute_action("harmony:HARMONY01", &Action::Home, false)
                .await
                .unwrap();
            backend
                .execute_action("harmony:HARMONY01", &Action::Back, false)
                .await
                .unwrap();
            backend
                .execute_action(
                    "harmony:HARMONY01",
                    &Action::Key {
                        key: "VolumeDown".into(),
                    },
                    false,
                )
                .await
                .unwrap();
            let text_res = backend
                .execute_action(
                    "harmony:HARMONY01",
                    &Action::Text {
                        text: "hello; $(id) | it's ok".into(),
                    },
                    false,
                )
                .await
                .unwrap();
            // Redacted detail must NOT echo raw text
            assert!(!text_res.detail.contains("hello"));

            backend
                .execute_action(
                    "harmony:HARMONY01",
                    &Action::LaunchApp {
                        app_id: "com.example.demo".into(),
                    },
                    false,
                )
                .await
                .unwrap();
            backend
                .execute_action(
                    "harmony:HARMONY01",
                    &Action::LaunchApp {
                        app_id: "com.example.demo/CustomAbility".into(),
                    },
                    false,
                )
                .await
                .unwrap();

            // HumanInputEvent: tap (down+up same spot) + drag (down+move+up far) + keyPress
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::PointerDown { x: 30, y: 40 },
                )
                .await
                .unwrap();
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::PointerUp { x: 32, y: 41 },
                )
                .await
                .unwrap();
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::PointerDown { x: 10, y: 20 },
                )
                .await
                .unwrap();
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::PointerMove { x: 50, y: 120 },
                )
                .await
                .unwrap();
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::PointerUp { x: 100, y: 220 },
                )
                .await
                .unwrap();
            backend
                .inject_human_input(
                    "harmony:HARMONY01",
                    &HumanInputEvent::KeyPress {
                        key: "Enter".into(),
                    },
                )
                .await
                .unwrap();

            // simulate_unknown returns unknown_outcome without executing shell command
            let unk = backend
                .execute_action("harmony:HARMONY01", &Action::Tap { x: 1, y: 2 }, true)
                .await
                .unwrap();
            assert!(unk.unknown_outcome);

            let log = fx.read_log();
            assert!(log.contains("-t HARMONY01 shell uitest uiInput click 100 200"));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput swipe 50 500 50 100 1000"));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput keyEvent Home"));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput keyEvent Back"));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput keyEvent 17"));
            assert!(log.contains(
                "-t HARMONY01 shell uitest uiInput inputText 0 0 'hello; $(id) | it'\\''s ok'"
            ));
            assert!(
                log.contains("-t HARMONY01 shell aa start -b com.example.demo -a EntryAbility")
            );
            assert!(
                log.contains("-t HARMONY01 shell aa start -b com.example.demo -a CustomAbility")
            );
            assert!(log.contains("-t HARMONY01 shell uitest uiInput click 32 41"));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput drag 10 20 100 220 "));
            assert!(log.contains("-t HARMONY01 shell uitest uiInput keyEvent 2054"));
            assert!(!log.contains("click 1 2"));

            // Shell injection payloads MUST fail closed BEFORE invoking hdc!
            fx.clear_log();
            let bad_actions = vec![
                Action::Key {
                    key: "Home; id".into(),
                },
                Action::Key {
                    key: "Back | cat /etc/passwd".into(),
                },
                Action::Key {
                    key: "$(reboot)".into(),
                },
                Action::Key {
                    key: "`whoami`".into(),
                },
                Action::Key {
                    key: "Home\nid".into(),
                },
                Action::Text {
                    text: "line1\nrm -rf /".into(),
                },
                Action::Text {
                    text: "bad\0nul".into(),
                },
                Action::LaunchApp {
                    app_id: "com.demo; rm -rf /".into(),
                },
                Action::LaunchApp {
                    app_id: "com.demo/$(id)".into(),
                },
                Action::Tap { x: -1, y: 10 },
            ];
            for bad in &bad_actions {
                let err = backend
                    .execute_action("harmony:HARMONY01", bad, false)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, BackendError::InvalidInput(_)),
                    "expected InvalidInput for {bad:?}, got {err:?}"
                );
            }
            let bad_dev = backend
                .execute_action("harmony:DEV1;id", &Action::Home, false)
                .await
                .unwrap_err();
            assert!(matches!(bad_dev, BackendError::InvalidInput(_)));

            // Verify zero hdc invocations happened for any rejected injection input!
            assert!(
                fx.read_log().trim().is_empty(),
                "expected zero hdc invocations for rejected inputs, got: {}",
                fx.read_log()
            );
        }

        #[tokio::test]
        async fn fake_hdc_discovery_detects_harmonyos_mobile_and_desktop_form_factors() {
            let fx = FakeHdcFixture::new();
            let backend = fx.backend();

            fx.set_targets(
                "HPHONE01\tUSB\tConnected\tlocalhost\n\
                 HPC01\tUSB\tConnected\tlocalhost\n\
                 HPC02\tUSB\tConnected\tlocalhost\n\
                 HFALLBACK\tUSB\tConnected\tlocalhost\n",
            );
            fx.set_devicetype("HPHONE01", "phone\n");
            fx.set_devicetype("HPC01", "2in1\n");
            fx.set_devicetype("HPC02", "PC\n");
            // HFALLBACK intentionally has no devicetype file -> fake hdc exits 1 -> safe mobile fallback

            let devs = backend.discover().await;
            assert_eq!(devs.len(), 4);

            // 1. Mobile phone form factor (`const.product.devicetype=phone`)
            let phone = devs.iter().find(|d| d.id == "harmony:HPHONE01").unwrap();
            assert_eq!(phone.platform, Platform::HarmonyOs);
            assert_eq!(phone.target_kind, TargetKind::AttachedPhone);
            assert_eq!(phone.name, "HarmonyOS (HPHONE01)");
            assert!(!phone.capabilities.pointer);
            assert!(phone.capabilities.touch);
            assert_eq!(
                serde_json::to_value(phone).unwrap()["platform"],
                serde_json::json!("harmony_os")
            );
            assert!(
                phone
                    .detail
                    .as_deref()
                    .unwrap_or("")
                    .contains("form_factor=mobile")
            );

            // 2. HarmonyOS Desktop (`const.product.devicetype=2in1`)
            let pc1 = devs.iter().find(|d| d.id == "harmony:HPC01").unwrap();
            assert_eq!(pc1.platform, Platform::HarmonyOsDesktop);
            assert_eq!(pc1.target_kind, TargetKind::AttachedPhone);
            assert_eq!(pc1.name, "HarmonyOS Desktop (HPC01)");
            assert!(pc1.capabilities.pointer);
            assert!(pc1.capabilities.keyboard);
            assert!(pc1.capabilities.video_stream);
            assert_eq!(
                serde_json::to_value(pc1).unwrap()["platform"],
                serde_json::json!("harmonyos-desktop")
            );
            assert!(
                pc1.detail
                    .as_deref()
                    .unwrap_or("")
                    .contains("form_factor=2in1/desktop")
            );

            // 3. Case-insensitive `PC` -> HarmonyOS Desktop
            let pc2 = devs.iter().find(|d| d.id == "harmony:HPC02").unwrap();
            assert_eq!(pc2.platform, Platform::HarmonyOsDesktop);
            assert_eq!(pc2.name, "HarmonyOS Desktop (HPC02)");
            assert!(pc2.capabilities.pointer);

            // 4. Failed / empty `param get` safely falls back to mobile HarmonyOS
            let fallback = devs.iter().find(|d| d.id == "harmony:HFALLBACK").unwrap();
            assert_eq!(fallback.platform, Platform::HarmonyOs);
            assert_eq!(fallback.name, "HarmonyOS (HFALLBACK)");
            assert!(!fallback.capabilities.pointer);

            // Verify bounded `param get const.product.devicetype` was invoked for ready targets
            let log = fx.read_log();
            assert!(log.contains("-t HPHONE01 shell param get const.product.devicetype"));
            assert!(log.contains("-t HPC01 shell param get const.product.devicetype"));
        }
    }

    #[test]
    fn parses_harmony_display_corner_radii_or_fails_safe_to_zero() {
        assert_eq!(
            parse_harmony_display_corner_radii_px("DisplayManagerService\ncornerRadius: 96\n"),
            [96.0, 96.0, 96.0, 96.0]
        );
        assert_eq!(
            parse_harmony_display_corner_radii_px("roundedCornerRadius: [108, 108, 84, 84]"),
            [108.0, 108.0, 84.0, 84.0]
        );
        assert_eq!(
            parse_harmony_display_corner_radii_px("DisplayManagerService\ncornerRadius: 0\n"),
            [0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            parse_harmony_display_corner_radii_px("DisplayManagerService: no corner metadata"),
            [0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn harmony_editing_clipboard_wake_and_unicode_text_parity_with_zero_shell_injection() {
        // Editing & navigation keys
        assert_eq!(
            build_harmony_key_args("Enter").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2054"]
        );
        assert_eq!(
            build_harmony_key_args("Return").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2054"]
        );
        assert_eq!(
            build_harmony_key_args("Backspace").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2055"]
        );
        assert_eq!(
            build_harmony_key_args("Delete").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2071"]
        );
        assert_eq!(
            build_harmony_key_args("ForwardDelete").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2071"]
        );
        assert_eq!(
            build_harmony_key_args("Tab").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2049"]
        );
        assert_eq!(
            build_harmony_key_args("Escape").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2070"]
        );
        assert_eq!(
            build_harmony_key_args("ArrowUp").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2012"]
        );
        assert_eq!(
            build_harmony_key_args("ArrowDown").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2013"]
        );
        assert_eq!(
            build_harmony_key_args("ArrowLeft").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2014"]
        );
        assert_eq!(
            build_harmony_key_args("ArrowRight").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2015"]
        );

        // Editing shortcuts (Ctrl+A/C/V/X/Z via OpenHarmony keyEvent combo)
        assert_eq!(
            build_harmony_key_args("SelectAll").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2072", "2017"]
        );
        assert_eq!(
            build_harmony_key_args("Copy").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2072", "2019"]
        );
        assert_eq!(
            build_harmony_key_args("Paste").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2072", "2038"]
        );
        assert_eq!(
            build_harmony_key_args("Cut").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2072", "2040"]
        );
        assert_eq!(
            build_harmony_key_args("Undo").unwrap(),
            vec!["uitest", "uiInput", "keyEvent", "2072", "2042"]
        );

        // Screen wake
        for wake_alias in ["Wake", "WakeUp", "wake_up", "KEYCODE_WAKEUP"] {
            assert_eq!(
                build_harmony_key_args(wake_alias).unwrap(),
                vec!["power-shell", "wakeup"]
            );
        }

        // Chinese / Unicode & digits text safely POSIX single-quoted
        assert_eq!(
            build_harmony_action_args(&Action::Text {
                text: "你好世界 123456".into()
            })
            .unwrap(),
            vec![
                "uitest",
                "uiInput",
                "inputText",
                "0",
                "0",
                "'你好世界 123456'"
            ]
        );

        // Shell injection blocked in key args
        for bad in ["Wake; id", "Copy|whoami", "$(reboot)", "SelectAll`id`"] {
            assert!(
                build_harmony_key_args(bad).is_err(),
                "expected shell injection rejection for {bad:?}"
            );
        }
    }
}
