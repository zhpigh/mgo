use async_trait::async_trait;
#[cfg(target_os = "macos")]
use bytes::Bytes;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use futures_util::future::join_all;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, HumanInputEvent, LatencyStats, Platform, RgbaFrame, StreamHandle, TargetKind,
    UiNode, now_ms,
};
#[cfg(target_os = "macos")]
use mgo_core::{FramePacket, LatencyTracker, VideoCodecKind, sha256_hex};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use mgo_core::{decode_png_to_rgba, validate_app_id};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, OnceLock};
#[cfg(target_os = "macos")]
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
#[cfg(target_os = "macos")]
use tokio::net::UnixStream;
#[cfg(target_os = "macos")]
use tokio::process::{Child, ChildStdin, Command};
#[cfg(target_os = "macos")]
use tokio::sync::Mutex;
#[cfg(target_os = "macos")]
use tokio::sync::broadcast;
use tokio::sync::{RwLock, watch};
use tokio::time::{Duration, sleep, timeout};
#[cfg(target_os = "macos")]
use tracing::{debug, info, warn};

/// Maximum HTTP response size accepted from the iOS XCUITest runner (16 MiB).
pub const MAX_RUNNER_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Default TCP port inside the iPhone listened on by the MIT Apple XCUITest runner.
pub const DEFAULT_IOS_RUNNER_PORT: u16 = 8187;
/// Actionable remediation hint surfaced whenever iOS XCUITest control fails closed because the
/// runner is not listening on port 8187 (or `MGO_IOS_RUNNER_URL`).
pub const IOS_RUNNER_REMEDIATION_HINT: &str = "Start the Apple XCUITest runner on this iPhone (xcodebuild test-without-building for ios-runner/MgoRunner.xcodeproj on port 8187) or set MGO_IOS_RUNNER_URL.";
/// Unix domain socket path for `usbmuxd` on macOS / Linux.
pub const USBMUXD_SOCKET_PATH: &str = "/var/run/usbmuxd";
/// Loopback TCP address for Apple Mobile Device Service (`usbmuxd`) on Windows.
pub const USBMUXD_WINDOWS_TCP_ADDR: &str = "127.0.0.1:27015";

#[cfg(target_os = "macos")]
const CAPTURE_HELPER_SWIFT: &str = include_str!("../ios_capture/mgo_ios_capture.swift");

#[derive(Debug, Deserialize)]
struct XcDeviceError {
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XcDeviceEntry {
    identifier: String,
    name: Option<String>,
    platform: Option<String>,
    available: Option<bool>,
    simulator: Option<bool>,
    #[serde(rename = "modelCode")]
    model_code: Option<String>,
    #[cfg(target_os = "macos")]
    interface: Option<String>,
    #[serde(default)]
    error: Option<XcDeviceError>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunnerDimensions {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunnerHealth {
    pub ok: bool,
    #[serde(default)]
    pub runner: Option<String>,
    #[serde(default)]
    pub screen_points: Option<RunnerDimensions>,
    #[serde(default)]
    pub screen_pixels: Option<RunnerDimensions>,
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub product_type: Option<String>,
    #[serde(default)]
    pub display_corner_radius_px: Option<f32>,
    #[serde(default)]
    pub display_corner_radius_pt: Option<f32>,
}

/// Maps an Apple hardware ProductType (e.g. `"iPhone13,3"`, `"iPhone17,1"`, `"iPhone14,6"`,
/// `"iPad16,3"`) to its exact published physical display corner radii `[tl, tr, br, bl]` in
/// physical device pixels (`pt * scale`).
///
/// Home-button iPhones (SE 1/2/3, 6/7/8) and Home-button iPads return `Some([0.0; 4])` so square
/// displays never clip status-bar or corner UI. Unknown identifiers return `None`.
pub fn ios_display_corner_radii_px_for_product_type(product_type: &str) -> Option<[f32; 4]> {
    let pt = product_type.trim();
    if pt.is_empty() {
        return None;
    }

    let radius_px: f32 =
        match pt {
            // iPhone X / XS / 11 Pro (39.0pt @3x = 117px)
            "iPhone10,3" | "iPhone10,6" | "iPhone11,2" | "iPhone12,3" => 117.0,
            // iPhone XS Max / 11 Pro Max (39.0pt @3x = 117px)
            "iPhone11,4" | "iPhone11,6" | "iPhone12,5" => 117.0,
            // iPhone XR / 11 (41.5pt @2x = 83px)
            "iPhone11,8" | "iPhone12,1" => 83.0,
            // iPhone 12 mini / 13 mini (44.0pt @3x = 132px)
            "iPhone13,1" | "iPhone14,4" => 132.0,
            // iPhone 12 / 12 Pro / 13 / 13 Pro / 14 / 16e (47.33pt @3x = 142px)
            "iPhone13,2" | "iPhone13,3" | "iPhone14,2" | "iPhone14,5" | "iPhone14,7"
            | "iPhone17,5" => 142.0,
            // iPhone 12 Pro Max / 13 Pro Max / 14 Plus (53.33pt @3x = 160px)
            "iPhone13,4" | "iPhone14,3" | "iPhone14,8" => 160.0,
            // iPhone 14 Pro / 14 Pro Max / 15 / 15 Plus / 15 Pro / 15 Pro Max / 16 / 16 Plus (55.0pt @3x = 165px)
            "iPhone15,2" | "iPhone15,3" | "iPhone15,4" | "iPhone15,5" | "iPhone16,1"
            | "iPhone16,2" | "iPhone17,3" | "iPhone17,4" => 165.0,
            // iPhone 16 Pro / 16 Pro Max / 17 family (62.0pt @3x = 186px)
            "iPhone17,1" | "iPhone17,2" | "iPhone18,1" | "iPhone18,2" | "iPhone18,3"
            | "iPhone18,4" => 186.0,
            // Home-button iPhones: SE 2nd gen (iPhone12,8), SE 3rd gen (iPhone14,6), 8 / 8 Plus
            "iPhone10,1" | "iPhone10,2" | "iPhone10,4" | "iPhone10,5" | "iPhone12,8"
            | "iPhone14,6" => 0.0,
            _ => {
                if let Some(rest) = pt.strip_prefix("iPhone") {
                    let major: u32 = rest.split(',').next()?.parse().ok()?;
                    if major <= 9 {
                        // iPhone 1 through iPhone 7 / SE 1st gen all have flat square displays.
                        0.0
                    } else {
                        return None;
                    }
                } else {
                    let rest = pt.strip_prefix("iPad")?;
                    let major: u32 = rest.split(',').next()?.parse().ok()?;
                    if major <= 7 || major == 11 || major == 12 {
                        // Home-button iPads (including iPad 9th gen iPad12,x, Air 3 / mini 5 iPad11,x).
                        0.0
                    } else {
                        // Modern rounded iPads (Pro 2018+ iPad8,x, Air 4+, mini 6+, 10th gen+: 18.0pt @2x = 36px).
                        36.0
                    }
                }
            }
        };

    Some([radius_px; 4])
}

/// Resolves exact iOS physical display corner radii `[tl, tr, br, bl]` in pixels, preferring
/// positive runtime `UIScreen.main` measurements from the XCUITest runner `/health` payload when
/// present, and otherwise mapping Apple's hardware ProductType (`xcdevice` `modelCode` or runner
/// `uname`). Never overwrites a positive `ProductType` radius (e.g. `iPhone13,3` -> `[142.0; 4]`)
/// with an all-zero `[0.0; 4]` value from a legacy compatibility-mode runner.
pub fn resolve_ios_display_corner_radii_px(
    product_type: Option<&str>,
    runner: Option<&RunnerHealth>,
) -> Option<[f32; 4]> {
    let product_radii = product_type
        .and_then(ios_display_corner_radii_px_for_product_type)
        .or_else(|| {
            runner
                .and_then(|h| h.product_type.as_deref())
                .and_then(ios_display_corner_radii_px_for_product_type)
        });

    if let Some(h) = runner {
        if let Some(px) = h.display_corner_radius_px
            && px.is_finite()
            && px > 0.0
            && px <= 400.0
        {
            return Some([px; 4]);
        }
        if let Some(pt) = h.display_corner_radius_pt
            && pt.is_finite()
            && pt > 0.0
            && pt <= 120.0
            && let Some(scale) = h.scale
            && scale.is_finite()
            && scale > 0.0
            && scale <= 6.0
        {
            let px = (pt * scale as f32).round();
            if px > 0.0 && px <= 400.0 {
                return Some([px; 4]);
            }
        }
    }

    product_radii
}

/// Maps an Apple hardware `ProductType` (e.g. `"iPhone13,3"` -> iPhone 12 Pro) to its exact
/// native physical pixel dimensions `(width, height)` in portrait orientation so device discovery
/// reports real aspect ratios even when the XCUITest runner is not running yet.
pub fn ios_display_dimensions_px_for_product_type(product_type: &str) -> Option<(u32, u32)> {
    let pt = product_type.trim();
    if pt.is_empty() {
        return None;
    }
    match pt {
        // iPhone X / XS / 11 Pro
        "iPhone10,3" | "iPhone10,6" | "iPhone11,2" | "iPhone12,3" => Some((1125, 2436)),
        // iPhone XS Max / 11 Pro Max
        "iPhone11,4" | "iPhone11,6" | "iPhone12,5" => Some((1242, 2688)),
        // iPhone XR / 11
        "iPhone11,8" | "iPhone12,1" => Some((828, 1792)),
        // iPhone 12 mini / 13 mini
        "iPhone13,1" | "iPhone14,4" => Some((1080, 2340)),
        // iPhone 12 / 12 Pro / 13 / 13 Pro / 14 / 16e
        "iPhone13,2" | "iPhone13,3" | "iPhone14,2" | "iPhone14,5" | "iPhone14,7" | "iPhone17,5" => {
            Some((1170, 2532))
        }
        // iPhone 12 Pro Max / 13 Pro Max / 14 Plus
        "iPhone13,4" | "iPhone14,3" | "iPhone14,8" => Some((1284, 2778)),
        // iPhone 14 Pro / 15 / 15 Pro / 16
        "iPhone15,2" | "iPhone15,4" | "iPhone16,1" | "iPhone17,3" => Some((1179, 2556)),
        // iPhone 14 Pro Max / 15 Plus / 15 Pro Max / 16 Plus
        "iPhone15,3" | "iPhone15,5" | "iPhone16,2" | "iPhone17,4" => Some((1290, 2796)),
        // iPhone 16 Pro / 17 / 17 Pro
        "iPhone17,1" | "iPhone18,1" | "iPhone18,3" => Some((1206, 2622)),
        // iPhone 16 Pro Max / 17 Pro Max
        "iPhone17,2" | "iPhone18,2" => Some((1320, 2868)),
        // iPhone Air
        "iPhone18,4" => Some((1260, 2736)),
        // iPhone 6 / 6s / 7 / 8 / SE 2nd gen / SE 3rd gen
        "iPhone7,2" | "iPhone8,1" | "iPhone9,1" | "iPhone9,3" | "iPhone10,1" | "iPhone10,4"
        | "iPhone12,8" | "iPhone14,6" => Some((750, 1334)),
        // iPhone 6 Plus / 6s Plus / 7 Plus / 8 Plus (physical & CoreMediaIO stream are 1080x1920)
        "iPhone7,1" | "iPhone8,2" | "iPhone9,2" | "iPhone9,4" | "iPhone10,2" | "iPhone10,5" => {
            Some((1080, 1920))
        }
        _ => None,
    }
}

/// Maps an Apple hardware `ProductType` to its native UIKit portrait logical points and physical
/// pixel scale `(width_pt, height_pt, native_scale)`.
///
/// Note: Plus-series iPhones (`414x736pt` logical) downsample from virtual `@3x` (`1242x2208`) to
/// a `1080x1920` physical / CoreMediaIO display, so their physical `nativeScale` is `1080 / 414`
/// (`~2.6087`).
pub fn ios_logical_screen_points_for_product_type(product_type: &str) -> Option<(f64, f64, f64)> {
    let pt = product_type.trim();
    if pt.is_empty() {
        return None;
    }
    match pt {
        "iPhone7,2" | "iPhone8,1" | "iPhone9,1" | "iPhone9,3" | "iPhone10,1" | "iPhone10,4"
        | "iPhone12,8" | "iPhone14,6" => Some((375.0, 667.0, 2.0)),
        "iPhone7,1" | "iPhone8,2" | "iPhone9,2" | "iPhone9,4" | "iPhone10,2" | "iPhone10,5" => {
            Some((414.0, 736.0, 1080.0 / 414.0))
        }
        "iPhone10,3" | "iPhone10,6" | "iPhone11,2" | "iPhone12,3" | "iPhone13,1" | "iPhone14,4" => {
            Some((375.0, 812.0, 3.0))
        }
        "iPhone11,8" | "iPhone12,1" => Some((414.0, 896.0, 2.0)),
        "iPhone11,4" | "iPhone11,6" | "iPhone12,5" => Some((414.0, 896.0, 3.0)),
        "iPhone13,2" | "iPhone13,3" | "iPhone14,2" | "iPhone14,5" | "iPhone14,7" | "iPhone17,5" => {
            Some((390.0, 844.0, 3.0))
        }
        "iPhone13,4" | "iPhone14,3" | "iPhone14,8" => Some((428.0, 926.0, 3.0)),
        "iPhone15,2" | "iPhone15,4" | "iPhone16,1" | "iPhone17,3" => Some((393.0, 852.0, 3.0)),
        "iPhone15,3" | "iPhone15,5" | "iPhone16,2" | "iPhone17,4" => Some((430.0, 932.0, 3.0)),
        "iPhone17,1" | "iPhone18,1" | "iPhone18,3" => Some((402.0, 874.0, 3.0)),
        "iPhone17,2" | "iPhone18,2" => Some((440.0, 956.0, 3.0)),
        "iPhone18,4" => Some((420.0, 912.0, 3.0)),
        _ => None,
    }
}

/// Returns `true` if a runner `/health` payload reports iOS's legacy 3.5-inch `320x480pt`
/// compatibility viewport (portrait or landscape: `320x480pt`, `640x960px` @2x, or `960x1440px` @3x).
pub fn is_legacy_ios_compat_runner_dims(runner: &RunnerHealth) -> bool {
    if let Some(pts) = runner.screen_points.as_ref() {
        let (min_pt, max_pt) = (pts.width.min(pts.height), pts.width.max(pts.height));
        if min_pt == 320 && max_pt == 480 {
            return true;
        }
    }
    if let Some(px) = runner.screen_pixels.as_ref() {
        let (min_px, max_px) = (px.width.min(px.height), px.width.max(px.height));
        if (min_px == 640 && max_px == 960) || (min_px == 960 && max_px == 1440) {
            return true;
        }
    }
    false
}

/// Resolves iOS physical display `(width, height)`, preferring live XCUITest runner measurements
/// and falling back to Apple's hardware `ProductType` table when the runner is offline or stuck
/// in legacy `320x480pt` compatibility mode (never shrinking known larger device dimensions).
pub fn resolve_ios_display_dimensions_px(
    product_type: Option<&str>,
    runner: Option<&RunnerHealth>,
) -> Option<(u32, u32)> {
    let product_dims = product_type
        .and_then(ios_display_dimensions_px_for_product_type)
        .or_else(|| {
            runner
                .and_then(|h| h.product_type.as_deref())
                .and_then(ios_display_dimensions_px_for_product_type)
        });

    if let Some(h) = runner
        && let Some(px) = h
            .screen_pixels
            .as_ref()
            .filter(|d| d.width > 0 && d.height > 0)
    {
        if is_legacy_ios_compat_runner_dims(h)
            && let Some((pw, ph)) = product_dims
            && (pw.max(ph) > px.width.max(px.height) || pw.min(ph) > px.width.min(px.height))
        {
            return if px.width > px.height {
                Some((ph, pw))
            } else {
                Some((pw, ph))
            };
        }
        return Some((px.width, px.height));
    }
    product_dims
}

/// Maps incoming canonical pixel coordinates `(x_px, y_px)` (in `frame_dims` pixel space from
/// `mgo-desktop` or REST/AI callers) to exact UIKit/XCUITest logical points `(x_pt, y_pt)`.
///
/// Mirrors `MgoRunnerServer.swift`'s proportional mapping while guarding against legacy `320x480`
/// runner dimensions overwriting a larger known `ProductType`.
pub fn map_ios_pixel_to_logical_points(
    x_px: f64,
    y_px: f64,
    frame_dims: (u32, u32),
    product_type: Option<&str>,
    runner: Option<&RunnerHealth>,
) -> Option<(f64, f64)> {
    let (fw, fh) = frame_dims;
    if fw == 0 || fh == 0 || !x_px.is_finite() || !y_px.is_finite() {
        return None;
    }
    let is_landscape = fw > fh;

    let product_pts = product_type
        .and_then(ios_logical_screen_points_for_product_type)
        .or_else(|| {
            runner
                .and_then(|h| h.product_type.as_deref())
                .and_then(ios_logical_screen_points_for_product_type)
        });

    let (width_pt, height_pt) = if let Some(h) = runner
        && !is_legacy_ios_compat_runner_dims(h)
        && let Some(pts) = h
            .screen_points
            .as_ref()
            .filter(|d| d.width > 0 && d.height > 0)
    {
        let min_pt = pts.width.min(pts.height) as f64;
        let max_pt = pts.width.max(pts.height) as f64;
        if is_landscape {
            (max_pt, min_pt)
        } else {
            (min_pt, max_pt)
        }
    } else if let Some((pw, ph, _)) = product_pts {
        if is_landscape { (ph, pw) } else { (pw, ph) }
    } else {
        let scale = runner
            .and_then(|h| h.scale)
            .filter(|s| s.is_finite() && *s > 0.0 && *s <= 6.0)?;
        (fw as f64 / scale, fh as f64 / scale)
    };

    let pt_x = ((x_px / fw as f64) * width_pt).clamp(0.0, (width_pt - 1.0).max(0.0));
    let pt_y = ((y_px / fh as f64) * height_pt).clamp(0.0, (height_pt - 1.0).max(0.0));
    Some((pt_x, pt_y))
}

/// Resolves a pre-bundled sibling `mgo-ios-capture` binary next to `current_exe()`
/// (e.g. `mgo.app/Contents/MacOS/mgo-ios-capture`).
pub fn resolve_bundled_capture_binary(
    exe_path: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let sibling = exe_path?.parent()?.join("mgo-ios-capture");
    sibling.is_file().then_some(sibling)
}

#[cfg(unix)]
fn current_effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid()` is a standard POSIX syscall with no preconditions or memory side effects.
    unsafe { geteuid() }
}

/// Returns persistent cache directory candidates for compiling `mgo-ios-capture` so deleted
/// subshell `TMPDIR` paths can never break iOS capture permanently.
pub fn resolve_capture_cache_dirs(home: Option<&str>) -> Vec<std::path::PathBuf> {
    #[cfg(unix)]
    let uid = Some(current_effective_uid());
    #[cfg(not(unix))]
    let uid = None;
    resolve_capture_cache_dirs_with_uid(home, uid)
}

/// Pure helper for [`resolve_capture_cache_dirs`] with an explicit optional POSIX UID so the
/// `/tmp` fallback is scoped per-user (`/tmp/mgo-cache-{uid}`).
pub fn resolve_capture_cache_dirs_with_uid(
    home: Option<&str>,
    uid: Option<u32>,
) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(
            std::path::PathBuf::from(h)
                .join("Library")
                .join("Caches")
                .join("mgo"),
        );
    }
    #[cfg(unix)]
    {
        let fallback = match uid {
            Some(u) => format!("/tmp/mgo-cache-{u}"),
            None => "/tmp/mgo-cache".to_string(),
        };
        dirs.push(std::path::PathBuf::from(fallback));
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        dirs.push(std::env::temp_dir().join("mgo-cache"));
    }
    dirs
}

/// Ensures one of the candidate persistent cache directories exists (creating parent directories
/// as needed) and returns the first writable directory.
pub async fn prepare_capture_cache_dir(
    candidates: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, BackendError> {
    let mut last_err: Option<String> = None;
    for dir in candidates {
        match tokio::fs::create_dir_all(dir).await {
            Ok(()) => return Ok(dir.clone()),
            Err(e) => {
                last_err = Some(format!("{}: {e}", dir.display()));
            }
        }
    }
    Err(BackendError::Internal(format!(
        "failed to create persistent mgo-ios-capture cache directory ({})",
        last_err.unwrap_or_else(|| "no candidates".to_string())
    )))
}

/// Parses `ps -eo comm=` output to detect macOS apps known to hold exclusive CoreMediaIO USB
/// screen-capture locks (`iPhone Mirroring`, `QuickTime Player`).
pub fn parse_ios_capture_conflict_apps(ps_output: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut has_mirroring = false;
    let mut has_quicktime = false;
    for line in ps_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("iphone mirroring") {
            has_mirroring = true;
        }
        if lower.contains("quicktime player") {
            has_quicktime = true;
        }
    }
    if has_mirroring {
        found.push("iPhone Mirroring");
    }
    if has_quicktime {
        found.push("QuickTime Player");
    }
    found
}

/// Default per-UDID TTL for caching positive `/health` responses (1500ms) so rapid or
/// concurrent `discover()` polls do not hammer `/var/run/usbmuxd`.
pub const DEFAULT_HEALTH_CACHE_TTL: Duration = Duration::from_millis(1_500);
/// Default maximum consecutive transient retries when `mgo-ios-capture` exits/EOFs during
/// macOS CoreMediaIO USB re-enumeration.
pub const DEFAULT_CAPTURE_MAX_RETRIES: u32 = 2;
/// Default initial backoff before retry #1 of `mgo-ios-capture`.
pub const DEFAULT_CAPTURE_INITIAL_BACKOFF: Duration = Duration::from_millis(350);
/// Default maximum backoff cap for bounded `mgo-ios-capture` recovery.
pub const DEFAULT_CAPTURE_MAX_BACKOFF: Duration = Duration::from_millis(1_500);
/// Default periodic interval to retry CoreMediaIO USB capture while XCUITest runner PNG
/// fallback is keeping the live iOS stream active.
pub const DEFAULT_COREMEDIA_RECOVERY_INTERVAL: Duration = Duration::from_secs(10);
/// Freshness window (ms) for considering the XCUITest runner `/screenshot` fallback active.
pub const DEFAULT_RUNNER_FALLBACK_FRESH_MS: u64 = 5_000;
/// Hard Rust-side first-frame timeout for `mgo-ios-capture` stdout (safety net above Swift's
/// internal 4.5s device discovery + 5.0s first-frame watchdogs).
pub const DEFAULT_CAPTURE_FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum consecutive XCUITest runner `/screenshot` failures tolerated while CoreMediaIO is
/// inactive before marking the stream dead for clean pruning and reconnection.
pub const DEFAULT_RUNNER_MAX_CONSECUTIVE_FAILURES: u32 = 5;

#[derive(Debug, Clone)]
struct CachedHealthEntry {
    health: RunnerHealth,
    cached_at: std::time::Instant,
}

#[derive(Debug, Default)]
struct HealthSlot {
    entry: Option<CachedHealthEntry>,
    generation: u64,
}

/// Short-TTL per-UDID cache for positive iOS runner `/health` responses.
///
/// Safety guarantees:
/// - Only positive (`health.ok == true`) responses are cached; errors/disconnects never cache.
/// - `invalidate(udid)` is synchronous, non-blocking, and bumps a per-UDID generation counter
///   so any transport error immediately invalidates the cache AND prevents an in-flight probe
///   from resurrecting stale health (fail-closed preserved).
/// - Concurrent polls for the same UDID coalesce behind a per-UDID probe gate without blocking
///   other UDIDs.
#[derive(Clone, Default)]
pub struct RunnerHealthCache {
    slots: Arc<std::sync::Mutex<HashMap<String, HealthSlot>>>,
    probe_gates: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl RunnerHealthCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_fresh(&self, udid: &str, ttl: Duration) -> Option<RunnerHealth> {
        self.snapshot_fresh_or_gen(udid, ttl).ok()
    }

    pub fn insert(&self, udid: &str, health: RunnerHealth) {
        if !health.ok {
            self.invalidate(udid);
            return;
        }
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = map.entry(udid.to_string()).or_default();
        slot.generation = slot.generation.wrapping_add(1);
        slot.entry = Some(CachedHealthEntry {
            health,
            cached_at: std::time::Instant::now(),
        });
    }

    /// Immediately invalidates any cached `/health` entry for `udid`.
    pub fn invalidate(&self, udid: &str) {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = map.entry(udid.to_string()).or_default();
        slot.entry = None;
        slot.generation = slot.generation.wrapping_add(1);
    }

    /// Invalidates `udid` immediately whenever `res` is an error (transport/timeout/unavailable).
    pub fn invalidate_on_error<T>(&self, udid: &str, res: &Result<T, BackendError>) {
        if res.is_err() {
            self.invalidate(udid);
        }
    }

    /// Returns all UDIDs that currently hold a cached health entry.
    pub fn cached_udids(&self) -> Vec<String> {
        let map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.iter()
            .filter_map(|(k, slot)| slot.entry.as_ref().map(|_| k.clone()))
            .collect()
    }

    fn snapshot_fresh_or_gen(&self, udid: &str, ttl: Duration) -> Result<RunnerHealth, u64> {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = map.entry(udid.to_string()).or_default();
        if let Some(ref cached) = slot.entry {
            if cached.health.ok && cached.cached_at.elapsed() < ttl {
                return Ok(cached.health.clone());
            }
            slot.entry = None;
        }
        Err(slot.generation)
    }

    fn commit_probe_result(&self, udid: &str, expected_gen: u64, health: Option<&RunnerHealth>) {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let slot = map.entry(udid.to_string()).or_default();
        match health {
            Some(h) if h.ok => {
                // Only cache if no concurrent invalidation occurred while the probe was in flight.
                if slot.generation == expected_gen {
                    slot.entry = Some(CachedHealthEntry {
                        health: h.clone(),
                        cached_at: std::time::Instant::now(),
                    });
                }
            }
            _ => {
                slot.entry = None;
                slot.generation = slot.generation.wrapping_add(1);
            }
        }
    }

    fn probe_gate_for(&self, udid: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self
            .probe_gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            gates
                .entry(udid.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Returns a cached fresh `/health` result within `ttl`, or runs `probe` once per UDID
    /// and caches positive responses if not concurrently invalidated.
    pub async fn get_or_probe<F, Fut>(
        &self,
        udid: &str,
        ttl: Duration,
        probe: F,
    ) -> Option<RunnerHealth>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Option<RunnerHealth>>,
    {
        if let Ok(cached) = self.snapshot_fresh_or_gen(udid, ttl) {
            return Some(cached);
        }
        let gate = self.probe_gate_for(udid);
        let _guard = gate.lock().await;
        let expected_gen = match self.snapshot_fresh_or_gen(udid, ttl) {
            Ok(cached) => return Some(cached),
            Err(generation) => generation,
        };
        let result = probe().await;
        self.commit_probe_result(udid, expected_gen, result.as_ref());
        result.filter(|h| h.ok)
    }
}

/// Bounded retry/backoff policy for transient `mgo-ios-capture` CoreMediaIO USB re-enumeration
/// exits or EOFs during startup or stream restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureRetryPolicy {
    pub max_consecutive_retries: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for CaptureRetryPolicy {
    fn default() -> Self {
        Self {
            max_consecutive_retries: DEFAULT_CAPTURE_MAX_RETRIES,
            initial_backoff: DEFAULT_CAPTURE_INITIAL_BACKOFF,
            max_backoff: DEFAULT_CAPTURE_MAX_BACKOFF,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureGiveUpReason {
    ShutdownRequested,
    DeviceDisconnectedFromUsb,
    RetriesExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureRetryDecision {
    RetryAfter { attempt: u32, backoff: Duration },
    GiveUp(CaptureGiveUpReason),
}

/// Recovery action for the CoreMediaIO USB capture producer when accounting for an active
/// XCUITest runner `/screenshot` PNG fallback producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStreamAction {
    /// Transient CoreMediaIO exit while USB is connected; retry with bounded exponential backoff.
    RetryFast { attempt: u32, backoff: Duration },
    /// CoreMediaIO is unavailable or exhausted fast retries, but XCUITest runner PNG fallback is
    /// actively streaming frames; keep the stream alive and periodically retry CoreMediaIO.
    HoldForPeriodicRecovery { interval: Duration },
    /// Neither CoreMediaIO nor runner fallback can deliver frames; stop capture cleanly.
    GiveUp(CaptureGiveUpReason),
}

/// Returns `true` when the XCUITest runner `/screenshot` fallback produced a frame within
/// `fresh_window_ms` of `now`.
pub fn is_runner_fallback_fresh(last_runner_frame_ms: u64, now: u64, fresh_window_ms: u64) -> bool {
    last_runner_frame_ms > 0 && now.saturating_sub(last_runner_frame_ms) < fresh_window_ms
}

/// Extracts the most actionable, redacted single-line diagnostic from captured `mgo-ios-capture`
/// stderr output (preferring `mgo-ios-capture:` lines over noisy macOS AVFoundation deprecation
/// banners).
pub fn summarize_capture_stderr(lines: &[String]) -> Option<String> {
    let chosen = lines
        .iter()
        .rev()
        .find(|l| l.contains("mgo-ios-capture:"))
        .or_else(|| lines.iter().rev().find(|l| !l.trim().is_empty()))?;
    let trimmed = chosen.trim();
    if trimmed.is_empty() {
        return None;
    }
    const MAX_LEN: usize = 512;
    if trimmed.chars().count() <= MAX_LEN {
        Some(trimmed.to_string())
    } else {
        Some(trimmed.chars().take(MAX_LEN).collect())
    }
}

/// Deterministic bounded retry/backoff state tracker for `mgo-ios-capture` transient exits.
#[derive(Debug, Clone)]
pub struct CaptureRetryState {
    policy: CaptureRetryPolicy,
    consecutive_failures: u32,
}

impl CaptureRetryState {
    pub fn new(policy: CaptureRetryPolicy) -> Self {
        Self {
            policy,
            consecutive_failures: 0,
        }
    }

    /// Resets the consecutive failure budget once live video frames are flowing cleanly.
    pub fn record_live_frame(&mut self) {
        self.consecutive_failures = 0;
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Evaluates whether a transient `mgo-ios-capture` exit/EOF should be retried.
    pub fn on_capture_exit(
        &mut self,
        still_alive: bool,
        usb_connected: bool,
    ) -> CaptureRetryDecision {
        if !still_alive {
            return CaptureRetryDecision::GiveUp(CaptureGiveUpReason::ShutdownRequested);
        }
        if !usb_connected {
            return CaptureRetryDecision::GiveUp(CaptureGiveUpReason::DeviceDisconnectedFromUsb);
        }
        if self.consecutive_failures >= self.policy.max_consecutive_retries {
            return CaptureRetryDecision::GiveUp(CaptureGiveUpReason::RetriesExhausted);
        }
        let attempt = self.consecutive_failures.saturating_add(1);
        let shift = self.consecutive_failures.min(16);
        let factor = 1u32 << shift;
        let backoff = self
            .policy
            .initial_backoff
            .saturating_mul(factor)
            .min(self.policy.max_backoff);
        self.consecutive_failures = attempt;
        CaptureRetryDecision::RetryAfter { attempt, backoff }
    }

    /// Evaluates CoreMediaIO recovery while preserving any active XCUITest runner PNG fallback:
    /// - Shutdown always stops immediately.
    /// - When runner fallback is delivering live frames, fast bounded retries run while USB is
    ///   attached, then the producer transitions to periodic recovery (`HoldForPeriodicRecovery`)
    ///   instead of killing the live stream.
    /// - When runner fallback is inactive, behaves identically to `on_capture_exit`.
    pub fn on_capture_exit_with_fallback(
        &mut self,
        still_alive: bool,
        usb_connected: bool,
        runner_fallback_active: bool,
        periodic_recovery_interval: Duration,
    ) -> CaptureStreamAction {
        if !still_alive {
            return CaptureStreamAction::GiveUp(CaptureGiveUpReason::ShutdownRequested);
        }
        if runner_fallback_active {
            if usb_connected
                && self.consecutive_failures < self.policy.max_consecutive_retries
                && let CaptureRetryDecision::RetryAfter { attempt, backoff } =
                    self.on_capture_exit(true, true)
            {
                return CaptureStreamAction::RetryFast { attempt, backoff };
            }
            return CaptureStreamAction::HoldForPeriodicRecovery {
                interval: periodic_recovery_interval,
            };
        }
        match self.on_capture_exit(still_alive, usb_connected) {
            CaptureRetryDecision::RetryAfter { attempt, backoff } => {
                CaptureStreamAction::RetryFast { attempt, backoff }
            }
            CaptureRetryDecision::GiveUp(reason) => CaptureStreamAction::GiveUp(reason),
        }
    }
}

/// Sleeps for `dur` unless `shutdown_rx` signals `true` or its sender is dropped (`Err(_)`).
///
/// Returns `true` if shutdown was signaled or the sender was dropped so callers ALWAYS exit
/// cleanly instead of spinning in a 0ms `changed() -> Err` busy loop.
pub async fn sleep_or_shutdown(dur: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = sleep(dur) => *shutdown_rx.borrow(),
        res = shutdown_rx.changed() => match res {
            Ok(()) => *shutdown_rx.borrow(),
            Err(_) => true,
        },
    }
}

/// Marks a stream dead and notifies all sibling stream tasks via `shutdown_tx` so they exit
/// promptly and `get_live_stream_or_prune` prunes the dead slot for fresh reconnection.
pub fn mark_stream_dead(alive: &AtomicBool, shutdown_tx: &watch::Sender<bool>) {
    alive.store(false, Ordering::SeqCst);
    shutdown_tx.send_replace(true);
}

#[cfg(target_os = "macos")]
struct ProducerExitGuard {
    active_producers: Arc<AtomicUsize>,
    alive: Arc<AtomicBool>,
    shutdown_tx: Arc<watch::Sender<bool>>,
}

#[cfg(target_os = "macos")]
impl Drop for ProducerExitGuard {
    fn drop(&mut self) {
        if self.active_producers.fetch_sub(1, Ordering::AcqRel) == 1 {
            mark_stream_dead(&self.alive, &self.shutdown_tx);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Debug, Deserialize)]
struct RunnerTreeResponse {
    #[serde(default)]
    nodes: Vec<UiNode>,
}

/// Wire header emitted by `mgo-ios-capture` on stdout:
/// `[kind: u8][width: u32 BE][height: u32 BE][timestamp_ms: u64 BE][payload_len: u32 BE]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureFrameHeader {
    pub kind: u8,
    pub width: u32,
    pub height: u32,
    pub timestamp_ms: u64,
    pub payload_len: u32,
}

pub fn parse_capture_header(buf: &[u8; 21]) -> CaptureFrameHeader {
    CaptureFrameHeader {
        kind: buf[0],
        width: u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]),
        height: u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]),
        timestamp_ms: u64::from_be_bytes([
            buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15], buf[16],
        ]),
        payload_len: u32::from_be_bytes([buf[17], buf[18], buf[19], buf[20]]),
    }
}

/// A USB-attached iOS device reported by `usbmuxd` (`ListDevices`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbmuxUsbDevice {
    pub device_id: u32,
    pub serial_number: String,
}

/// Parses an XML plist `ListDevices` payload from `usbmuxd` (Unix socket or Windows TCP)
/// and returns all USB-attached devices (`ConnectionType == "USB"`), ignoring `Network` entries
/// and deduplicating by normalized UDID so a `Network` entry can never overwrite or hide a USB
/// attachment.
pub fn parse_usbmux_usb_devices(xml: &str) -> Vec<UsbmuxUsbDevice> {
    let mut out = Vec::new();
    let mut seen_norm: HashSet<String> = HashSet::new();
    // Split per `<key>Properties</key>` block because usbmuxd repeats `<key>DeviceID</key>`
    // both on the outer entry dict and inside `<key>Properties</key>` (between ConnectionType and SerialNumber).
    for section in xml.split("<key>Properties</key>").skip(1) {
        let block = section.split("</dict>").next().unwrap_or(section);
        let conn = extract_plist_key_string(block, "ConnectionType").unwrap_or_default();
        if !conn.eq_ignore_ascii_case("USB") {
            continue;
        }
        let Some(dev_id) =
            extract_plist_key_integer(block, "DeviceID").and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        let raw_udid = extract_plist_key_string(block, "UDID")
            .or_else(|| extract_plist_key_string(block, "SerialNumber"))
            .or_else(|| extract_plist_key_string(block, "USBSerialNumber"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(serial) = raw_udid {
            let norm = normalize_udid(serial);
            if !norm.is_empty() && seen_norm.insert(norm) {
                out.push(UsbmuxUsbDevice {
                    device_id: dev_id,
                    serial_number: serial.to_string(),
                });
            }
        }
    }
    out
}

/// Formats an iOS UDID into Apple's canonical representation used by `xcdevice`, `xcodebuild`,
/// and CoreMediaIO:
/// - Already-hyphenated UDIDs (e.g. `00008101-000D0D9622B9003A`) are preserved verbatim.
/// - 24-character hex modern ECID UDIDs (e.g. `00008101000D0D9622B9003A` from `usbmuxd`
///   `SerialNumber`) get Apple's canonical hyphen after the 8th character
///   (`00008101-000D0D9622B9003A`).
/// - 40-character legacy SHA-1 hex UDIDs (e.g. `c0242e3e55435f344b5e933ce3dc67988e07d4e0` on
///   iPhone 8 Plus / X and earlier) are preserved as-is with NO hyphen.
pub fn canonicalize_ios_udid(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('-') {
        return trimmed.to_string();
    }
    if trimmed.len() == 24 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("{}-{}", &trimmed[..8], &trimmed[8..]);
    }
    trimmed.to_string()
}

/// Default TCP port on iOS devices served by `lockdownd` over `usbmuxd` (unauthenticated `GetValue`
/// queries for `DeviceName`, `ProductType`, `ProductVersion`, `DeviceClass` work in <5ms without
/// Xcode or TLS pairing).
pub const LOCKDOWND_PORT: u16 = 62078;
/// Maximum response size accepted from `lockdownd` metadata queries (256 KiB).
pub const MAX_LOCKDOWN_RESPONSE_BYTES: usize = 256 * 1024;

/// Basic read-only hardware metadata fetched from iOS `lockdownd` over USB `usbmuxd`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockdownDeviceMetadata {
    pub device_name: Option<String>,
    pub product_type: Option<String>,
    pub product_version: Option<String>,
    pub device_class: Option<String>,
}

impl LockdownDeviceMetadata {
    pub fn has_useful_fields(&self) -> bool {
        self.device_name.is_some() || self.product_type.is_some()
    }
}

/// Cached, zero-blocking live iOS readiness snapshot published by [`IosBackend::discover`]
/// so `GET /api/v2/readiness` accurately surfaces `usbmuxd` + `lockdownd` + `ios_runner_supervisor`
/// state in <1ms without stalling the daemon or spawning `xcodebuild`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IosProbeSnapshot {
    pub udid: String,
    pub name: String,
    pub model_code: Option<String>,
    pub os_version: Option<String>,
    pub device_class: Option<String>,
    pub usb_attached: bool,
    pub available: bool,
    pub has_capture_toolchain: bool,
    pub runner_connected: bool,
    pub supervisor_diagnostic: Option<String>,
    pub xcdevice_busy_note: Option<String>,
    pub conflict_apps: Vec<String>,
    pub updated_at_ms: u64,
}

static IOS_PROBE_CACHE: OnceLock<std::sync::RwLock<HashMap<String, IosProbeSnapshot>>> =
    OnceLock::new();

fn ios_probe_cache() -> &'static std::sync::RwLock<HashMap<String, IosProbeSnapshot>> {
    IOS_PROBE_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()))
}

/// Returns the latest cached live probe snapshot for an iOS UDID (O(1), non-blocking).
pub fn cached_ios_probe(udid: &str) -> Option<IosProbeSnapshot> {
    let raw = udid.strip_prefix("ios:").unwrap_or(udid);
    let norm = normalize_udid(raw);
    let cache = ios_probe_cache().read().unwrap_or_else(|p| p.into_inner());
    cache.get(&norm).or_else(|| cache.get(raw)).cloned()
}

/// Records or updates a cached iOS probe snapshot keyed by normalized UDID.
pub fn record_ios_probe_snapshot(snapshot: IosProbeSnapshot) {
    let norm = normalize_udid(&snapshot.udid);
    if !norm.is_empty() {
        ios_probe_cache()
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(norm, snapshot);
    }
}

/// Evicts disconnected UDIDs from the cached iOS probe snapshot table.
pub fn evict_ios_probe_snapshots<'a>(udids: impl IntoIterator<Item = &'a str>) {
    let mut cache = ios_probe_cache().write().unwrap_or_else(|p| p.into_inner());
    for udid in udids {
        let raw = udid.strip_prefix("ios:").unwrap_or(udid);
        let norm = normalize_udid(raw);
        cache.remove(&norm);
        cache.remove(raw);
    }
}

/// Builds a clean-room XML plist `GetValue` request for iOS `lockdownd` (port 62078).
pub fn build_lockdown_get_value_plist(key: &str) -> String {
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">",
            "<plist version=\"1.0\"><dict>",
            "<key>Label</key><string>mgo</string>",
            "<key>Request</key><string>GetValue</string>",
            "<key>Key</key><string>{}</string>",
            "</dict></plist>"
        ),
        key
    )
}

/// Parses an XML plist `GetValue` response from iOS `lockdownd`, returning the unescaped string
/// value when present and no `<key>Error</key>` is reported.
pub fn parse_lockdown_get_value_string(xml: &str) -> Option<String> {
    if xml.contains("<key>Error</key>") {
        return None;
    }
    let raw = extract_plist_key_string(xml, "Value")?;
    let decoded = decode_plist_xml_entities(raw);
    let trimmed = decoded.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Executes a single length-prefixed XML plist `GetValue` query over a connected `lockdownd` stream.
pub async fn lockdown_get_value_over_stream<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    key: &str,
    op_timeout: Duration,
) -> Option<String> {
    timeout(op_timeout, async {
        let req = build_lockdown_get_value_plist(key);
        let len_u32 = u32::try_from(req.len()).ok()?;
        let mut frame = Vec::with_capacity(4 + req.len());
        frame.extend_from_slice(&len_u32.to_be_bytes());
        frame.extend_from_slice(req.as_bytes());
        stream.write_all(&frame).await.ok()?;

        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr).await.ok()?;
        let resp_len = u32::from_be_bytes(hdr) as usize;
        if resp_len == 0 || resp_len > MAX_LOCKDOWN_RESPONSE_BYTES {
            return None;
        }
        let mut body = vec![0u8; resp_len];
        stream.read_exact(&mut body).await.ok()?;
        let xml = std::str::from_utf8(&body).ok()?;
        parse_lockdown_get_value_string(xml)
    })
    .await
    .ok()
    .flatten()
}

/// Authoritative merged discovery record combining `/var/run/usbmuxd` (`ConnectionType == "USB"`),
/// `lockdownd` metadata, and optional `xcrun xcdevice list` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedIosDevice {
    pub udid: String,
    pub name: String,
    pub model_code: Option<String>,
    pub usb_attached: bool,
    pub effective_available: bool,
    pub xcdevice_interface: Option<String>,
    pub xcdevice_busy_note: Option<String>,
}

/// Merges authoritative `usbmuxd` USB attachments (`ConnectionType == "USB"`), live `lockdownd`
/// metadata (keyed by normalized UDID), and optional `xcrun xcdevice list` JSON output.
///
/// Guarantees:
/// - Every USB-attached device reported by `usbmuxd` is ALWAYS included with `usb_attached = true`
///   and `effective_available = true`, even when `xcdevice` omits it (e.g. `--timeout 1` on iOS 16
///   legacy 40-char UDID phones), fails, or reports `available: false` (`busy: Preparing ...`).
/// - Non-USB physical `iphoneos` devices from `xcdevice` are retained with `usb_attached = false`
///   so offline / Wi-Fi-CoreDevice-only diagnostics remain honest and fail-closed.
pub fn merge_macos_ios_discovery(
    usbmux_usb: &[UsbmuxUsbDevice],
    xcdevice_json: Option<&str>,
    lockdown_meta: &HashMap<String, LockdownDeviceMetadata>,
) -> Vec<MergedIosDevice> {
    let xc_entries: Vec<XcDeviceEntry> = xcdevice_json
        .and_then(|raw| serde_json::from_str::<Vec<XcDeviceEntry>>(raw).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|e| {
            !e.simulator.unwrap_or(false)
                && e.platform
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains("iphoneos")
        })
        .collect();

    let mut xc_by_norm: HashMap<String, XcDeviceEntry> = HashMap::new();
    let mut xc_order: Vec<String> = Vec::new();
    for entry in xc_entries {
        let norm = normalize_udid(&entry.identifier);
        if norm.is_empty() {
            continue;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = xc_by_norm.entry(norm.clone()) {
            xc_order.push(norm);
            slot.insert(entry);
        }
    }

    let mut out = Vec::new();
    let mut emitted_norm: HashSet<String> = HashSet::new();

    // 1. Authoritative USB-attached devices from `usbmuxd` first.
    for usb in usbmux_usb {
        let norm = normalize_udid(&usb.serial_number);
        if norm.is_empty() || !emitted_norm.insert(norm.clone()) {
            continue;
        }
        let xc = xc_by_norm.remove(&norm);
        let ld = lockdown_meta.get(&norm);

        let udid = xc
            .as_ref()
            .map(|e| e.identifier.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| canonicalize_ios_udid(&usb.serial_number));

        let name = ld
            .and_then(|m| m.device_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                xc.as_ref()
                    .and_then(|e| e.name.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string)
            .unwrap_or_else(|| format!("iPhone ({udid})"));

        let model_code = xc
            .as_ref()
            .and_then(|e| e.model_code.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ld.and_then(|m| m.product_type.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_string);

        let xcdevice_busy_note = xc
            .as_ref()
            .filter(|e| !e.available.unwrap_or(false))
            .and_then(|e| e.error.as_ref())
            .and_then(|err| err.description.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        #[cfg(target_os = "macos")]
        let xcdevice_interface = xc.as_ref().and_then(|e| e.interface.clone());
        #[cfg(not(target_os = "macos"))]
        let xcdevice_interface = None;

        out.push(MergedIosDevice {
            udid,
            name,
            model_code,
            usb_attached: true,
            effective_available: true,
            xcdevice_interface,
            xcdevice_busy_note,
        });
    }

    // 2. Remaining non-USB physical `iphoneos` devices reported by `xcdevice` (offline or Wi-Fi).
    for norm in xc_order {
        let Some(xc) = xc_by_norm.remove(&norm) else {
            continue;
        };
        if !emitted_norm.insert(norm) {
            continue;
        }
        let udid = xc.identifier.trim().to_string();
        let name = xc
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| udid.clone());
        let model_code = xc
            .model_code
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        #[cfg(target_os = "macos")]
        let xcdevice_interface = xc.interface;
        #[cfg(not(target_os = "macos"))]
        let xcdevice_interface = None;
        out.push(MergedIosDevice {
            udid,
            name,
            model_code,
            usb_attached: false,
            effective_available: xc.available.unwrap_or(false),
            xcdevice_interface,
            xcdevice_busy_note: None,
        });
    }

    out
}

/// Parses an XML plist `ListDevices` payload from `usbmuxd` and returns the USB `DeviceID`
/// matching `udid` (case-insensitive, hyphen-tolerant).
pub fn parse_usbmux_device_id(xml: &str, udid: &str) -> Option<u32> {
    let target_norm = normalize_udid(udid);
    parse_usbmux_usb_devices(xml)
        .into_iter()
        .find(|d| normalize_udid(&d.serial_number) == target_norm)
        .map(|d| d.device_id)
}

/// Returns the standard `usbmuxd` XML plist `ListDevices` request body.
pub fn build_usbmux_list_devices_plist() -> &'static str {
    concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">",
        "<plist version=\"1.0\"><dict>",
        "<key>MessageType</key><string>ListDevices</string>",
        "<key>ClientVersionString</key><string>mgo-v2</string>",
        "<key>ProgName</key><string>mgo</string>",
        "</dict></plist>"
    )
}

/// Returns a `usbmuxd` XML plist `Connect` request body for `dev_id` and TCP `port`
/// (network byte order encoded as a decimal integer per usbmuxd protocol).
pub fn build_usbmux_connect_plist(dev_id: u32, port: u16) -> String {
    let port_be = u16::from_ne_bytes(port.to_be_bytes());
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">",
            "<plist version=\"1.0\"><dict>",
            "<key>MessageType</key><string>Connect</string>",
            "<key>DeviceID</key><integer>{}</integer>",
            "<key>PortNumber</key><integer>{}</integer>",
            "<key>ClientVersionString</key><string>mgo-v2</string>",
            "<key>ProgName</key><string>mgo</string>",
            "</dict></plist>"
        ),
        dev_id, port_be
    )
}

/// Default bounded timeout for `usbmuxd` discovery / plist RPC operations.
pub const USBMUXD_RPC_TIMEOUT: Duration = Duration::from_secs(3);
/// Default bounded timeout for `usbmuxd` TCP connect + tunnel establishment.
pub const USBMUXD_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Validates that a `usbmuxd` TCP address is strictly a loopback `SocketAddr`
/// (`127.0.0.1:<port>` or `[::1]:<port>` with non-zero port). Rejects any non-loopback IP,
/// wildcard address, or hostname fail-closed.
pub fn parse_loopback_usbmuxd_addr(addr: &str) -> Result<std::net::SocketAddr, BackendError> {
    let trimmed = addr.trim();
    let sock_addr: std::net::SocketAddr = trimmed.parse().map_err(|_| {
        BackendError::InvalidInput(format!(
            "usbmuxd TCP address must be a literal loopback SocketAddr (127.0.0.1:<port> or [::1]:<port>): {trimmed}"
        ))
    })?;
    if !sock_addr.ip().is_loopback() || sock_addr.port() == 0 {
        return Err(BackendError::InvalidInput(format!(
            "usbmuxd TCP address rejected (non-loopback or zero port): {sock_addr}"
        )));
    }
    Ok(sock_addr)
}

/// Resolves `MGO_USBMUXD_ADDR` (or defaults to `127.0.0.1:27015`), enforcing loopback-only.
pub fn resolve_windows_usbmuxd_addr(
    override_env: Option<&str>,
) -> Result<std::net::SocketAddr, BackendError> {
    let candidate = override_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(USBMUXD_WINDOWS_TCP_ADDR);
    parse_loopback_usbmuxd_addr(candidate)
}

/// Sends a single clean-room `usbmuxd` v1 plist RPC over any `AsyncRead + AsyncWrite` stream
/// (macOS `/var/run/usbmuxd` Unix socket or Windows `127.0.0.1:27015` AMDS TCP socket)
/// bounded by `io_timeout`.
pub async fn usbmux_rpc_with_timeout<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    plist_body: &str,
    tag: u32,
    io_timeout: Duration,
) -> Result<String, BackendError> {
    let body = plist_body.as_bytes();
    let total_len = (16 + body.len()) as u32;
    let mut req = Vec::with_capacity(total_len as usize);
    req.extend_from_slice(&total_len.to_le_bytes());
    req.extend_from_slice(&1u32.to_le_bytes()); // version 1 (plist)
    req.extend_from_slice(&8u32.to_le_bytes()); // message = plist
    req.extend_from_slice(&tag.to_le_bytes());
    req.extend_from_slice(body);

    timeout(io_timeout, async {
        stream
            .write_all(&req)
            .await
            .map_err(|e| BackendError::Unavailable(format!("usbmuxd write failed: {e}")))?;

        let mut hdr = [0u8; 16];
        stream
            .read_exact(&mut hdr)
            .await
            .map_err(|e| BackendError::Unavailable(format!("usbmuxd header read failed: {e}")))?;
        let resp_len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        if !(16..=2 * 1024 * 1024).contains(&resp_len) {
            return Err(BackendError::Internal(format!(
                "invalid usbmuxd response length: {resp_len}"
            )));
        }
        let mut resp_body = vec![0u8; resp_len - 16];
        stream
            .read_exact(&mut resp_body)
            .await
            .map_err(|e| BackendError::Unavailable(format!("usbmuxd body read failed: {e}")))?;
        Ok(String::from_utf8_lossy(&resp_body).into_owned())
    })
    .await
    .map_err(|_| {
        BackendError::Unavailable(format!(
            "usbmuxd RPC timed out after {}ms",
            io_timeout.as_millis()
        ))
    })?
}

/// Sends a single clean-room `usbmuxd` v1 plist RPC bounded by `USBMUXD_RPC_TIMEOUT`.
pub async fn usbmux_rpc<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    plist_body: &str,
    tag: u32,
) -> Result<String, BackendError> {
    usbmux_rpc_with_timeout(stream, plist_body, tag, USBMUXD_RPC_TIMEOUT).await
}

/// Lists USB-attached iOS devices via a loopback-only TCP `usbmuxd` socket
/// (Windows AMDS `127.0.0.1:27015`), bounded end-to-end by `op_timeout`.
pub async fn usbmux_list_devices_tcp_with_timeout(
    addr: &str,
    op_timeout: Duration,
) -> Result<Vec<UsbmuxUsbDevice>, BackendError> {
    let sock_addr = parse_loopback_usbmuxd_addr(addr)?;
    timeout(op_timeout, async {
        let mut sock = TcpStream::connect(sock_addr).await.map_err(|e| {
            BackendError::Unavailable(format!("usbmuxd TCP connect to {sock_addr} failed: {e}"))
        })?;
        let xml =
            usbmux_rpc_with_timeout(&mut sock, build_usbmux_list_devices_plist(), 1, op_timeout)
                .await?;
        Ok(parse_usbmux_usb_devices(&xml))
    })
    .await
    .map_err(|_| {
        BackendError::Unavailable(format!(
            "usbmuxd TCP ListDevices on {sock_addr} timed out after {}ms",
            op_timeout.as_millis()
        ))
    })?
}

/// Lists USB-attached iOS devices via a loopback-only TCP `usbmuxd` socket (Windows AMDS `127.0.0.1:27015`).
pub async fn usbmux_list_devices_tcp(addr: &str) -> Result<Vec<UsbmuxUsbDevice>, BackendError> {
    usbmux_list_devices_tcp_with_timeout(addr, USBMUXD_RPC_TIMEOUT).await
}

/// Connects to an iOS device port through a loopback-only TCP `usbmuxd` endpoint
/// (Windows AMDS `127.0.0.1:27015`), bounded end-to-end by `op_timeout`.
pub async fn usbmux_connect_tcp_with_timeout(
    addr: &str,
    udid: &str,
    port: u16,
    op_timeout: Duration,
) -> Result<TcpStream, BackendError> {
    let sock_addr = parse_loopback_usbmuxd_addr(addr)?;
    timeout(op_timeout, async {
        let mut list_sock = TcpStream::connect(sock_addr).await.map_err(|e| {
            BackendError::Unavailable(format!("usbmuxd TCP connect to {sock_addr} failed: {e}"))
        })?;
        let list_xml = usbmux_rpc_with_timeout(
            &mut list_sock,
            build_usbmux_list_devices_plist(),
            1,
            op_timeout,
        )
        .await?;
        drop(list_sock);

        let dev_id = parse_usbmux_device_id(&list_xml, udid).ok_or_else(|| {
            BackendError::Unavailable(format!("iOS device {udid} not found on USB usbmuxd"))
        })?;

        let mut conn_sock = TcpStream::connect(sock_addr).await.map_err(|e| {
            BackendError::Unavailable(format!("usbmuxd TCP connect to {sock_addr} failed: {e}"))
        })?;
        let _ = conn_sock.set_nodelay(true);
        let connect_plist = build_usbmux_connect_plist(dev_id, port);
        let conn_xml =
            usbmux_rpc_with_timeout(&mut conn_sock, &connect_plist, 2, op_timeout).await?;
        let code = parse_usbmux_result_code(&conn_xml).unwrap_or(-1);
        if code != 0 {
            return Err(BackendError::Unavailable(format!(
                "iOS XCUITest runner on {udid}:{port} refused usbmuxd connect (code={code}). {IOS_RUNNER_REMEDIATION_HINT}"
            )));
        }
        Ok(conn_sock)
    })
    .await
    .map_err(|_| {
        BackendError::Unavailable(format!(
            "usbmuxd TCP Connect on {sock_addr} timed out after {}ms",
            op_timeout.as_millis()
        ))
    })?
}

/// Connects to an iOS device port through a loopback-only TCP `usbmuxd` endpoint (Windows AMDS `127.0.0.1:27015`).
pub async fn usbmux_connect_tcp(
    addr: &str,
    udid: &str,
    port: u16,
) -> Result<TcpStream, BackendError> {
    usbmux_connect_tcp_with_timeout(addr, udid, port, USBMUXD_CONNECT_TIMEOUT).await
}

/// Parses an XML plist `Result` payload from `/var/run/usbmuxd` and returns its `<key>Number</key>` code.
pub fn parse_usbmux_result_code(xml: &str) -> Option<i64> {
    let after = xml.split("<key>Number</key>").nth(1)?;
    extract_immediate_xml_tag_value(after, "integer")?
        .trim()
        .parse::<i64>()
        .ok()
}

/// Parses a single HTTP/1.1 response into `(status_code, body_bytes)`, validating any
/// `Content-Length` header against negative, non-numeric, conflicting, or oversized values.
pub fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response: missing header terminator".to_string())?;
    let header_str = std::str::from_utf8(&raw[..sep])
        .map_err(|_| "malformed HTTP response: non-UTF8 headers".to_string())?;
    let mut lines = header_str.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| "malformed HTTP response: empty status line".to_string())?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line}"))?;

    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            let val = v.trim();
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid Content-Length header: {val}"));
            }
            let cl = val
                .parse::<usize>()
                .map_err(|_| format!("overflowing Content-Length header: {val}"))?;
            if cl > MAX_RUNNER_RESPONSE_BYTES {
                return Err(format!(
                    "Content-Length {cl} exceeds {MAX_RUNNER_RESPONSE_BYTES}-byte limit"
                ));
            }
            if let Some(prev) = content_length
                && prev != cl
            {
                return Err("conflicting duplicate Content-Length headers".to_string());
            }
            content_length = Some(cl);
        }
    }

    let body = &raw[sep + 4..];
    if let Some(cl) = content_length {
        if body.len() < cl {
            return Err(format!(
                "truncated HTTP response body: got {} bytes, expected {cl}",
                body.len()
            ));
        }
        return Ok((status_code, body[..cl].to_vec()));
    }
    Ok((status_code, body.to_vec()))
}

/// Reads a single HTTP/1.1 response on a persistent keep-alive stream without waiting for EOF.
///
/// Returns `(status_code, body_bytes, server_closed)` and preserves any unread trailing bytes
/// in `leftover` for subsequent pipelined responses. Enforces strict bounds on header and body size.
pub async fn read_bounded_keepalive_http_response<R: AsyncRead + Unpin>(
    reader: &mut R,
    leftover: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>, bool), BackendError> {
    const MAX_HEADER_BYTES: usize = 64 * 1024;
    let mut chunk = [0u8; 8192];

    let sep = loop {
        if let Some(pos) = leftover.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if leftover.len() > MAX_HEADER_BYTES {
            return Err(BackendError::Internal(
                "iOS runner HTTP response headers exceeded 64 KiB limit".into(),
            ));
        }
        let n = reader.read(&mut chunk).await.map_err(|e| {
            BackendError::Unavailable(format!("runner keep-alive read failed: {e}"))
        })?;
        if n == 0 {
            return Err(BackendError::Unavailable(
                "runner keep-alive connection closed before headers".into(),
            ));
        }
        leftover.extend_from_slice(&chunk[..n]);
    };

    let header_str = std::str::from_utf8(&leftover[..sep])
        .map_err(|_| BackendError::Internal("malformed HTTP response: non-UTF8 headers".into()))?;
    let mut lines = header_str.lines();
    let status_line = lines.next().ok_or_else(|| {
        BackendError::Internal("malformed HTTP response: empty status line".into())
    })?;
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            BackendError::Internal(format!("malformed HTTP status line: {status_line}"))
        })?;

    let mut content_length: Option<usize> = None;
    let mut server_wants_close = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(BackendError::Internal(format!(
                        "invalid Content-Length header: {val}"
                    )));
                }
                let cl = val.parse::<usize>().map_err(|_| {
                    BackendError::Internal(format!("overflowing Content-Length header: {val}"))
                })?;
                if cl > max_bytes || cl > MAX_RUNNER_RESPONSE_BYTES {
                    return Err(BackendError::Internal(format!(
                        "Content-Length {cl} exceeds {max_bytes}-byte limit"
                    )));
                }
                if let Some(prev) = content_length
                    && prev != cl
                {
                    return Err(BackendError::Internal(
                        "conflicting duplicate Content-Length headers".into(),
                    ));
                }
                content_length = Some(cl);
            } else if key.eq_ignore_ascii_case("connection")
                && val.to_ascii_lowercase().contains("close")
            {
                server_wants_close = true;
            }
        }
    }

    let body_start = sep + 4;
    if let Some(cl) = content_length {
        let needed = body_start
            .checked_add(cl)
            .ok_or_else(|| BackendError::Internal("HTTP response length overflow".into()))?;
        if needed > max_bytes.saturating_add(MAX_HEADER_BYTES) {
            return Err(BackendError::Internal(format!(
                "iOS runner HTTP response exceeded {max_bytes}-byte limit"
            )));
        }
        while leftover.len() < needed {
            let n = reader.read(&mut chunk).await.map_err(|e| {
                BackendError::Unavailable(format!("runner keep-alive body read failed: {e}"))
            })?;
            if n == 0 {
                return Err(BackendError::Unavailable(format!(
                    "truncated HTTP keep-alive body: got {} bytes, expected {cl}",
                    leftover.len().saturating_sub(body_start)
                )));
            }
            leftover.extend_from_slice(&chunk[..n]);
        }
        let body = leftover[body_start..needed].to_vec();
        leftover.drain(..needed);
        return Ok((status_code, body, server_wants_close));
    }

    // No Content-Length: read until EOF (connection cannot be reused).
    while leftover.len() <= max_bytes {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| BackendError::Unavailable(format!("runner response read failed: {e}")))?;
        if n == 0 {
            break;
        }
        leftover.extend_from_slice(&chunk[..n]);
    }
    if leftover.len() > max_bytes {
        return Err(BackendError::Internal(format!(
            "iOS runner HTTP response exceeded {max_bytes}-byte limit"
        )));
    }
    let body = leftover[body_start..].to_vec();
    leftover.clear();
    Ok((status_code, body, true))
}

/// Reads an HTTP/1.1 response from `reader`, capping memory growth strictly at `max_bytes`.
pub async fn read_bounded_http_response<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>), BackendError> {
    let mut raw = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    reader
        .take(limit)
        .read_to_end(&mut raw)
        .await
        .map_err(|e| BackendError::Unavailable(format!("runner response read failed: {e}")))?;
    if raw.len() > max_bytes {
        return Err(BackendError::Internal(format!(
            "iOS runner HTTP response exceeded {max_bytes}-byte limit"
        )));
    }
    parse_http_response(&raw).map_err(BackendError::Internal)
}

/// Stream registry slot trait enabling automatic dead-stream pruning and safe generation-checked removal.
pub trait LiveStreamSlot: Send + Sync {
    fn stream_id(&self) -> u64;
    fn is_alive(&self) -> bool;
}

/// Returns a live stream for `key`, pruning any exited/zombie entry automatically so callers can reconnect.
pub async fn get_live_stream_or_prune<S: LiveStreamSlot>(
    streams: &RwLock<HashMap<String, Arc<S>>>,
    key: &str,
) -> Option<Arc<S>> {
    let candidate = streams.read().await.get(key).cloned()?;
    if candidate.is_alive() {
        return Some(candidate);
    }
    let mut map = streams.write().await;
    if let Some(cur) = map.get(key) {
        if cur.is_alive() {
            return Some(Arc::clone(cur));
        }
        map.remove(key);
    }
    None
}

/// Removes `key` from `streams` only if the stored entry still matches `stream_id`.
pub async fn remove_stream_if_matching_id<S: LiveStreamSlot>(
    streams: &RwLock<HashMap<String, Arc<S>>>,
    key: &str,
    stream_id: u64,
) -> bool {
    let mut map = streams.write().await;
    if map.get(key).is_some_and(|s| s.stream_id() == stream_id) {
        map.remove(key);
        return true;
    }
    false
}

fn normalize_udid(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn extract_immediate_xml_tag_value<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let trimmed = xml.trim_start();
    let open = format!("<{tag}>");
    let rest = trimmed.strip_prefix(&open)?;
    let close = format!("</{tag}>");
    let end = rest.find(&close)?;
    Some(&rest[..end])
}

fn decode_plist_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_plist_key_string<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("<key>{key}</key>");
    let idx = xml.find(&needle)? + needle.len();
    extract_immediate_xml_tag_value(&xml[idx..], "string")
}

fn extract_plist_key_integer(xml: &str, key: &str) -> Option<i64> {
    let needle = format!("<key>{key}</key>");
    let idx = xml.find(&needle)? + needle.len();
    extract_immediate_xml_tag_value(&xml[idx..], "integer")?
        .trim()
        .parse::<i64>()
        .ok()
}

/// Normalizes cross-platform key names (case-insensitive, optional `KEYCODE_` prefix) into
/// canonical `MgoRunnerServer` `/key` tokens: `"home"`, `"back"`, `"appswitch"`, `"volume_up"`,
/// `"volume_down"`, `"enter"`, `"backspace"`, `"delete"`, `"tab"`, `"space"`, `"escape"`,
/// `"up"`, `"down"`, `"left"`, `"right"`, `"select_all"`, `"copy"`, `"paste"`, `"cut"`, `"undo"`,
/// and `"wake"`.
pub fn normalize_ios_key_name(key: &str) -> String {
    let normalized = key.trim().to_ascii_lowercase();
    let k = normalized.strip_prefix("keycode_").unwrap_or(&normalized);
    match k {
        "home" => "home".to_string(),
        "back" => "back".to_string(),
        "escape" | "esc" => "escape".to_string(),
        "enter" | "return" => "enter".to_string(),
        "backspace" | "del" => "backspace".to_string(),
        "delete" | "forward_del" | "forwarddelete" | "forward_delete" => "delete".to_string(),
        "tab" => "tab".to_string(),
        "space" => "space".to_string(),
        "up" | "arrowup" | "arrow_up" | "dpad_up" => "up".to_string(),
        "down" | "arrowdown" | "arrow_down" | "dpad_down" => "down".to_string(),
        "left" | "arrowleft" | "arrow_left" | "dpad_left" => "left".to_string(),
        "right" | "arrowright" | "arrow_right" | "dpad_right" => "right".to_string(),
        "select_all" | "selectall" | "ctrl_a" | "cmd_a" => "select_all".to_string(),
        "copy" | "ctrl_c" | "cmd_c" => "copy".to_string(),
        "paste" | "ctrl_v" | "cmd_v" => "paste".to_string(),
        "cut" | "ctrl_x" | "cmd_x" => "cut".to_string(),
        "undo" | "ctrl_z" | "cmd_z" => "undo".to_string(),
        "wake" | "wakeup" | "wake_up" => "wake".to_string(),
        "appswitch" | "app_switch" | "appswitcher" | "app_switcher" | "recents" | "recent"
        | "recentapps" | "recent_apps" | "overview" | "multitask" => "appswitch".to_string(),
        "volumeup" | "volume_up" | "vol_up" => "volume_up".to_string(),
        "volumedown" | "volume_down" | "vol_down" => "volume_down".to_string(),
        other => other.to_string(),
    }
}

fn extract_ios_runner_error_detail(body: &[u8]) -> Option<String> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    let obj = val.as_object()?;
    let err_code = obj.get("error").and_then(|v| v.as_str()).map(str::trim);
    let detail = obj.get("detail").and_then(|v| v.as_str()).map(str::trim);
    let combined = match (err_code, detail) {
        (Some(e), Some(d)) if !e.is_empty() && !d.is_empty() => format!("{e}: {d}"),
        (_, Some(d)) if !d.is_empty() => d.to_string(),
        (Some(e), _) if !e.is_empty() => e.to_string(),
        _ => return None,
    };
    const MAX_DETAIL_CHARS: usize = 240;
    if combined.chars().count() <= MAX_DETAIL_CHARS {
        Some(combined)
    } else {
        Some(combined.chars().take(MAX_DETAIL_CHARS).collect())
    }
}

/// Classifies a non-200 HTTP response from the iOS XCUITest runner into `(BackendError, should_invalidate_pool)`.
///
/// HTTP 4xx responses (such as `400 Bad Request` for an unsupported key or `422 Unprocessable Entity`
/// for an XCUITest focus/action failure) prove the HTTP keep-alive connection is healthy, so
/// `should_invalidate_pool` is `false`. Only 5xx or non-4xx unexpected statuses invalidate the pool.
pub fn classify_ios_runner_http_error(
    path: &str,
    status: u16,
    body: &[u8],
) -> (BackendError, bool) {
    let is_client_error = (400..500).contains(&status);
    let should_invalidate = !is_client_error;
    let msg = match extract_ios_runner_error_detail(body) {
        Some(detail) => format!("iOS XCUITest runner rejected {path} with HTTP {status}: {detail}"),
        None => format!("iOS XCUITest runner rejected {path} with HTTP {status}"),
    };
    let err = if status == 400 {
        BackendError::InvalidInput(msg)
    } else {
        BackendError::Unavailable(msg)
    };
    (err, should_invalidate)
}

/// Returns `true` if `udid` (case-insensitive, hyphen-tolerant) is present in the set of
/// normalized USB serial numbers returned by `usbmuxd` (`ConnectionType == "USB"`).
pub fn resolve_usbmux_usb_attachment(udid: &str, usb_udids: &HashSet<String>) -> bool {
    usb_udids.contains(&normalize_udid(udid))
}

/// Builds an honest `DeviceDescriptor` for a physical iOS device with explicit USB transport
/// verification (via `usbmuxd`) and optional XCUITest runner PNG fallback capability:
/// - `usb_attached && has_capture_toolchain`: CoreMediaIO USB live video is ready.
/// - `runner == Some(health)` with `health.ok`: XCUITest device-level control is connected (and
///   on hosts with `can_runner_stream_fallback`, live PNG stream fallback is available even if
///   CoreMediaIO USB video is unavailable).
/// - If a device is only paired over Wi-Fi/CoreDevice (`!usb_attached`) with no runner connected,
///   it fails closed as `ConnectionState::Unavailable` with `video_stream: false`.
#[allow(clippy::too_many_arguments)]
pub fn build_ios_device_descriptor_with_transport(
    udid: &str,
    name: &str,
    node_id: &str,
    available: bool,
    usb_attached: bool,
    has_capture_toolchain: bool,
    can_runner_stream_fallback: bool,
    runner: Option<&RunnerHealth>,
) -> DeviceDescriptor {
    let effective_available = available || usb_attached;
    let control_ready = effective_available && runner.is_some_and(|r| r.ok);
    let live_usb_video = usb_attached && has_capture_toolchain;
    let runner_stream_video = control_ready && can_runner_stream_fallback;
    let state = if !effective_available {
        ConnectionState::Offline
    } else if live_usb_video || control_ready {
        ConnectionState::Ready
    } else {
        ConnectionState::Unavailable
    };

    let (width, height) = resolve_ios_display_dimensions_px(None, runner).unwrap_or((0, 0));

    let detail = if !effective_available {
        "discovered via xcdevice (offline)".to_string()
    } else if live_usb_video && control_ready {
        let pts = runner
            .and_then(|r| r.screen_points.as_ref())
            .map(|p| format!("{}x{}pt", p.width, p.height))
            .unwrap_or_else(|| "unknown-pt".to_string());
        let scale = runner.and_then(|r| r.scale).unwrap_or(1.0);
        format!("USB CoreMediaIO live video + Apple XCUITest runner connected ({pts} @{scale:.0}x)")
    } else if live_usb_video {
        "USB CoreMediaIO live video ready; Apple XCUITest control runner not connected (control fails closed)".to_string()
    } else if control_ready && can_runner_stream_fallback {
        if usb_attached {
            "Apple XCUITest control runner connected (live PNG stream fallback active; USB CoreMediaIO helper unavailable)".to_string()
        } else {
            "Apple XCUITest control runner connected (live PNG stream fallback active; iPhone not attached via USB usbmuxd)".to_string()
        }
    } else if control_ready {
        "Apple XCUITest control runner connected; USB CoreMediaIO video helper unavailable"
            .to_string()
    } else if !usb_attached {
        "iPhone paired over Wi-Fi/CoreDevice only (not attached via USB usbmuxd); connect USB cable for CoreMediaIO live video or start XCUITest runner (fail-closed)".to_string()
    } else {
        "discovered via xcdevice (read-only); CoreMediaIO video & XCUITest runner unavailable (fail-closed)".to_string()
    };

    let display_corner_radii_px = resolve_ios_display_corner_radii_px(None, runner);

    DeviceDescriptor {
        id: format!("ios:{udid}"),
        name: name.to_string(),
        platform: Platform::Ios,
        target_kind: TargetKind::AttachedPhone,
        state,
        is_mock: false,
        width,
        height,
        node_id: node_id.to_string(),
        remote_peer_id: None,
        capabilities: DeviceCapabilities {
            video_stream: live_usb_video || runner_stream_video,
            screenshot_rgba: live_usb_video || control_ready,
            ui_tree: control_ready,
            touch: control_ready,
            pointer: control_ready,
            keyboard: control_ready,
            text_input: control_ready,
            launch_app: control_ready,
            clipboard_readback: false,
            human_preemption: true,
        },
        detail: Some(detail),
        display_corner_radii_px,
    }
}

/// Builds an honest `DeviceDescriptor` for a physical iOS device based on verified live readiness:
/// - `video_ready == true`: CoreMediaIO USB video stream + screenshot observation are active.
/// - `runner == Some(health)` with `health.ok`: XCUITest device-level control is connected.
/// - Otherwise control capabilities remain `false` (fail-closed).
pub fn build_ios_device_descriptor(
    udid: &str,
    name: &str,
    node_id: &str,
    available: bool,
    video_ready: bool,
    runner: Option<&RunnerHealth>,
) -> DeviceDescriptor {
    build_ios_device_descriptor_with_transport(
        udid,
        name,
        node_id,
        available,
        video_ready,
        video_ready,
        false,
        runner,
    )
}

/// Extracts `(width, height)` from a PNG IHDR chunk without full pixel decompression.
pub fn parse_png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.len() < 24 || png[..8] != PNG_SIG || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

#[cfg(target_os = "macos")]
struct IosStreamState {
    stream_id: u64,
    dims_rx: watch::Receiver<(u32, u32)>,
    tx: broadcast::Sender<FramePacket>,
    cached_config: Arc<RwLock<Option<FramePacket>>>,
    cached_keyframe: Arc<RwLock<Option<FramePacket>>>,
    snap_rx: watch::Receiver<Option<RgbaFrame>>,
    alive: Arc<AtomicBool>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    last_h264_ms: Arc<AtomicU64>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    latency: Arc<Mutex<LatencyTracker>>,
    child: Arc<Mutex<Option<Child>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

#[cfg(target_os = "macos")]
impl LiveStreamSlot for IosStreamState {
    fn stream_id(&self) -> u64 {
        self.stream_id
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && self.tasks.iter().any(|t| !t.is_finished())
    }
}

#[cfg(target_os = "macos")]
impl IosStreamState {
    fn dimensions(&self) -> (u32, u32) {
        *self.dims_rx.borrow()
    }

    fn is_h264_active(&self) -> bool {
        let last = self.last_h264_ms.load(Ordering::Acquire);
        last > 0 && now_ms().saturating_sub(last) < 2_500
    }

    async fn request_keyframe_best_effort(&self) {
        if let Some(stdin) = self.stdin.lock().await.as_mut() {
            let _ = stdin.write_all(b"KEYFRAME\n").await;
        }
    }

    async fn shutdown(&self) {
        mark_stream_dead(&self.alive, &self.shutdown_tx);
        // Send QUIT\n and wait briefly for mgo-ios-capture to run `session.stopRunning()`
        // BEFORE aborting the stdout reader task so the stdout pipe does not break while
        // the helper is processing QUIT.
        {
            let mut stdin_guard = self.stdin.lock().await;
            if let Some(mut stdin) = stdin_guard.take() {
                let _ = stdin.write_all(b"QUIT\n").await;
                let _ = stdin.flush().await;
            }
        }
        let mut child_guard = self.child.lock().await;
        if let Some(mut child) = child_guard.take()
            && timeout(Duration::from_millis(500), child.wait())
                .await
                .is_err()
        {
            let _ = child.kill().await;
            let _ = timeout(Duration::from_millis(300), child.wait()).await;
        }
        drop(child_guard);
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for IosStreamState {
    fn drop(&mut self) {
        mark_stream_dead(&self.alive, &self.shutdown_tx);
        for task in &self.tasks {
            task.abort();
        }
        if let Ok(mut guard) = self.child.try_lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.start_kill();
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[derive(Debug, Clone, Copy)]
struct PointerDragStart {
    x: i32,
    y: i32,
    started_at: std::time::Instant,
}

/// Default idle TTL for a pooled per-UDID HTTP/1.1 keep-alive connection.
pub const POOLED_CONN_MAX_IDLE: Duration = Duration::from_secs(45);

/// Transport stream supporting non-blocking liveness probing before keep-alive reuse.
pub trait KeepAliveStream: AsyncRead + AsyncWrite + Unpin {
    /// Non-blocking liveness probe before reusing an idle keep-alive socket.
    /// Returns `true` if the socket is closed (`Ok(0)`), errored, or has unsolicited bytes (`Ok(1)`).
    fn try_peek_stale(&self) -> bool;
}

impl KeepAliveStream for TcpStream {
    fn try_peek_stale(&self) -> bool {
        let mut byte = [0u8; 1];
        !matches!(
            self.try_read(&mut byte),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        )
    }
}

#[cfg(target_os = "macos")]
impl KeepAliveStream for UnixStream {
    fn try_peek_stale(&self) -> bool {
        let mut byte = [0u8; 1];
        !matches!(
            self.try_read(&mut byte),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        )
    }
}

pub struct PooledKeepAliveConn<S> {
    port: u16,
    stream: S,
    leftover: Vec<u8>,
    last_used_at: std::time::Instant,
}

/// Executes a single HTTP/1.1 keep-alive request using a cancel-safe pooled connection slot.
///
/// Safety guarantees:
/// - Takes ownership of any pooled connection out of `slot` BEFORE any `.await` so timeout
///   cancellation always drops a half-read socket instead of poisoning the next waiter.
/// - Discards idle sockets older than `max_idle` or failing a non-blocking `try_read` probe
///   before writing so closed/stale connections are replaced cleanly before sending a POST.
/// - Never retries non-GET requests after `write_all` has been attempted, and never retries
///   `BackendError::Internal` protocol/size errors.
pub async fn execute_pooled_keepalive_request<S, F, Fut>(
    slot: &tokio::sync::Mutex<Option<PooledKeepAliveConn<S>>>,
    port: u16,
    method: &str,
    req: &[u8],
    max_idle: Duration,
    mut connect: F,
) -> Result<(u16, Vec<u8>), BackendError>
where
    S: KeepAliveStream,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<S, BackendError>>,
{
    let allow_retry_on_reuse = method.eq_ignore_ascii_case("GET");
    let mut guard = slot.lock().await;

    for attempt in 0..2 {
        // Move the pooled connection out of the slot BEFORE any async I/O (cancel-safe).
        let mut candidate = guard.take();
        if let Some(ref c) = candidate {
            let expired = c.last_used_at.elapsed() >= max_idle;
            let wrong_port = c.port != port;
            let stale = c.leftover.is_empty() && c.stream.try_peek_stale();
            if expired || wrong_port || stale {
                candidate = None;
            }
        }

        let (mut conn, reused) = match candidate {
            Some(c) => (c, true),
            None => (
                PooledKeepAliveConn {
                    port,
                    stream: connect().await?,
                    leftover: Vec::new(),
                    last_used_at: std::time::Instant::now(),
                },
                false,
            ),
        };

        if let Err(e) = conn.stream.write_all(req).await {
            drop(conn);
            if reused && attempt == 0 && allow_retry_on_reuse {
                continue;
            }
            return Err(BackendError::Unavailable(format!(
                "runner request write failed: {e}"
            )));
        }

        match read_bounded_keepalive_http_response(
            &mut conn.stream,
            &mut conn.leftover,
            MAX_RUNNER_RESPONSE_BYTES,
        )
        .await
        {
            Ok((status, resp_body, server_closed)) => {
                if !server_closed {
                    conn.last_used_at = std::time::Instant::now();
                    *guard = Some(conn);
                }
                return Ok((status, resp_body));
            }
            Err(err) => {
                drop(conn);
                if reused
                    && attempt == 0
                    && allow_retry_on_reuse
                    && matches!(err, BackendError::Unavailable(_))
                {
                    continue;
                }
                return Err(err);
            }
        }
    }

    Err(BackendError::Unavailable(
        "iOS runner keep-alive connection retry exhausted".into(),
    ))
}

#[cfg(target_os = "macos")]
pub(crate) type UsbmuxTransport = UnixStream;
#[cfg(target_os = "windows")]
pub(crate) type UsbmuxTransport = TcpStream;

pub type RunnerConnSlot<S> = Arc<tokio::sync::Mutex<Option<PooledKeepAliveConn<S>>>>;

/// Per-UDID isolated keep-alive connection pool + readiness tracker + health cache.
///
/// Concurrency & isolation guarantees for multi-iPhone (5+ simultaneous UDIDs):
/// - Outer map locks are synchronous `std::sync::Mutex` held only for O(1) slot lookup/removal
///   and NEVER held across `.await`, so a stalled iPhone #2 NEVER blocks I/O on iPhones #1, #3..#5.
/// - Each UDID owns its own independent `tokio::sync::Mutex<Option<PooledKeepAliveConn<S>>>` slot,
///   its own `ready_at_ms` timestamp, and its own `RunnerHealthCache` slot + probe gate.
/// - `invalidate_device(udid)` atomically invalidates and prunes ONLY that UDID's health cache,
///   readiness timestamp, and pooled keep-alive socket while leaving all other UDIDs warm.
pub struct RunnerConnPool<S> {
    slots: Arc<std::sync::Mutex<HashMap<String, RunnerConnSlot<S>>>>,
    ready_at_ms: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    health_cache: RunnerHealthCache,
}

impl<S> Clone for RunnerConnPool<S> {
    fn clone(&self) -> Self {
        Self {
            slots: Arc::clone(&self.slots),
            ready_at_ms: Arc::clone(&self.ready_at_ms),
            health_cache: self.health_cache.clone(),
        }
    }
}

impl<S> Default for RunnerConnPool<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> RunnerConnPool<S> {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(std::sync::Mutex::new(HashMap::new())),
            ready_at_ms: Arc::new(std::sync::Mutex::new(HashMap::new())),
            health_cache: RunnerHealthCache::new(),
        }
    }

    pub fn slot_for(&self, udid: &str) -> RunnerConnSlot<S> {
        let mut map = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            map.entry(udid.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
        )
    }

    pub fn mark_ready(&self, udid: &str) {
        self.ready_at_ms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(udid.to_string(), now_ms());
    }

    /// Invalidates and prunes ONLY `udid`'s health cache, readiness timestamp, and pooled
    /// keep-alive connection slot without blocking or affecting any other UDID.
    pub fn invalidate_device(&self, udid: &str) {
        self.health_cache.invalidate(udid);
        self.ready_at_ms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(udid);
        let removed_slot = self
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(udid);
        if let Some(slot) = removed_slot
            && let Ok(mut guard) = slot.try_lock()
        {
            // Immediately drop any idle keep-alive socket without blocking on in-flight I/O.
            let _ = guard.take();
        }
    }

    /// Prunes and invalidates any tracked UDIDs absent from `present`, keeping every present
    /// UDID's warm connection pool and health cache completely untouched.
    pub fn prune_absent_udids(&self, present: &HashSet<&str>) {
        let mut stale: HashSet<String> = HashSet::new();
        {
            let slots = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for k in slots.keys() {
                if !present.contains(k.as_str()) {
                    stale.insert(k.clone());
                }
            }
        }
        {
            let ready = self
                .ready_at_ms
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for k in ready.keys() {
                if !present.contains(k.as_str()) {
                    stale.insert(k.clone());
                }
            }
        }
        for k in self.health_cache.cached_udids() {
            if !present.contains(k.as_str()) {
                stale.insert(k);
            }
        }
        for udid in stale {
            self.invalidate_device(&udid);
        }
    }

    pub fn health_cache(&self) -> &RunnerHealthCache {
        &self.health_cache
    }

    pub fn is_recently_ready(&self, udid: &str, max_age_ms: u64) -> bool {
        self.ready_at_ms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(udid)
            .is_some_and(|&ts| now_ms().saturating_sub(ts) <= max_age_ms)
    }

    /// Returns `true` if `udid` currently holds a warm idle keep-alive socket in its pool slot.
    pub fn has_pooled_conn(&self, udid: &str) -> bool {
        let slot = {
            let map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.get(udid).cloned()
        };
        slot.is_some_and(|s| s.try_lock().is_ok_and(|g| g.is_some()))
    }

    /// Returns the number of UDIDs currently tracked in the connection slot table.
    pub fn tracked_slot_count(&self) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Evaluates an HTTP status returned by the iOS runner for `udid`.
    /// Only invalidates the per-UDID pool on 5xx / non-4xx server failures; HTTP 400/422 client
    /// or action-level errors preserve the warm keep-alive socket and readiness state.
    pub fn handle_http_status(
        &self,
        udid: &str,
        path: &str,
        status: u16,
        body: &[u8],
    ) -> Result<(), BackendError> {
        if status == 200 {
            return Ok(());
        }
        let (err, should_invalidate) = classify_ios_runner_http_error(path, status, body);
        if should_invalidate {
            self.invalidate_device(udid);
        }
        Err(err)
    }
}

impl<S: KeepAliveStream> RunnerConnPool<S> {
    /// Executes a bounded HTTP/1.1 keep-alive request strictly isolated to `udid`'s own slot.
    /// Any transport failure or timeout immediately invalidates/prunes ONLY `udid`.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_request<F, Fut>(
        &self,
        udid: &str,
        port: u16,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        req_timeout: Duration,
        max_idle: Duration,
        connect: F,
    ) -> Result<(u16, Vec<u8>), BackendError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<S, BackendError>>,
    {
        let payload = body.unwrap_or(&[]);
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        req.extend_from_slice(payload);

        let slot = self.slot_for(udid);
        let fut = execute_pooled_keepalive_request(&slot, port, method, &req, max_idle, connect);
        let res = timeout(req_timeout, fut).await.map_err(|_| {
            BackendError::Unavailable(format!(
                "iOS XCUITest runner on {udid}:{port} timed out on {path}"
            ))
        });
        match res {
            Ok(Ok(ok)) => {
                self.mark_ready(udid);
                Ok(ok)
            }
            Ok(Err(e)) => {
                self.invalidate_device(udid);
                Err(e)
            }
            Err(timeout_err) => {
                // `execute_pooled_keepalive_request` took ownership out of `slot` before
                // awaiting I/O, so cancellation dropped the stalled socket cleanly.
                self.invalidate_device(udid);
                Err(timeout_err)
            }
        }
    }

    /// Probes `/health` for `udid` using its isolated TTL health cache and keep-alive slot.
    pub async fn probe_health<F, Fut>(
        &self,
        udid: &str,
        port: u16,
        probe_timeout: Duration,
        ttl: Duration,
        max_idle: Duration,
        connect: F,
    ) -> Option<RunnerHealth>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<S, BackendError>>,
    {
        self.health_cache
            .get_or_probe(udid, ttl, || async {
                let (status, body) = self
                    .execute_request(
                        udid,
                        port,
                        "GET",
                        "/health",
                        None,
                        probe_timeout,
                        max_idle,
                        connect,
                    )
                    .await
                    .ok()?;
                if status != 200 {
                    self.invalidate_device(udid);
                    return None;
                }
                let health: RunnerHealth = serde_json::from_slice(&body).ok()?;
                if !health.ok {
                    self.invalidate_device(udid);
                    return None;
                }
                Some(health)
            })
            .await
    }
}

/// Maximum Euclidean drag distance (in video frame pixels) still classified as a crisp tap
/// rather than a swipe so slight mouse/trackpad release jitter on Retina displays (`1170x2532`)
/// always opens app icons cleanly.
pub const IOS_TAP_MAX_DISTANCE_PX: f64 = 20.0;

/// Classified iOS pointer gesture derived from `PointerDown` + `PointerUp` frame coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IosPointerGesture {
    Tap {
        x: i32,
        y: i32,
    },
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u64,
    },
}

/// Minimum/maximum interactive swipe duration (ms) preserved faithfully from real user
/// `PointerDown -> PointerUp` elapsed time (50ms crisp flick .. 1500ms gentle slow drag).
pub const IOS_SWIPE_MIN_DURATION_MS: u64 = 50;
pub const IOS_SWIPE_MAX_DURATION_MS: u64 = 1_500;

/// Classifies a human `PointerUp` (paired with an optional prior `PointerDown`) into either a
/// crisp tap (`distance <= 20px`) or an interactive swipe (`distance > 20px`) preserving the
/// user's real measured elapsed duration (`50..=1500ms`).
pub fn classify_ios_pointer_gesture(
    start: Option<(i32, i32, u64)>,
    end_x: i32,
    end_y: i32,
    now: u64,
) -> IosPointerGesture {
    if let Some((sx, sy, started_at_ms)) = start {
        let dist = ((end_x - sx) as f64).hypot((end_y - sy) as f64);
        if dist > IOS_TAP_MAX_DISTANCE_PX {
            let duration_ms = now
                .saturating_sub(started_at_ms)
                .clamp(IOS_SWIPE_MIN_DURATION_MS, IOS_SWIPE_MAX_DURATION_MS);
            return IosPointerGesture::Swipe {
                x1: sx,
                y1: sy,
                x2: end_x,
                y2: end_y,
                duration_ms,
            };
        }
    }
    IosPointerGesture::Tap { x: end_x, y: end_y }
}

#[cfg(target_os = "macos")]
struct CachedXcdeviceList {
    fetched_at: std::time::Instant,
    usb_udids_sorted: Vec<String>,
    json: Option<String>,
}

/// Honest, clean-room MIT/Apache-2.0 iOS backend (`B2: macOS -> iOS`, `B6: Windows -> iOS`):
/// - macOS USB live mirror via CoreMediaIO (`kCMIOHardwarePropertyAllowScreenCaptureDevices = 1`)
///   + AVFoundation + VideoToolbox H.264 Annex-B helper (`mgo-ios-capture`).
/// - Real device-level control via official Apple XCUITest runner (`ios-runner/`) connected over
///   macOS `/var/run/usbmuxd` Unix socket or Windows AMDS `127.0.0.1:27015` TCP socket
///   (or `MGO_IOS_RUNNER_URL`).
/// - Dynamic fail-closed capabilities: never fakes control if iTunes/AMDS or the XCUITest runner is absent.
pub struct IosBackend {
    node_id: String,
    #[cfg(target_os = "macos")]
    streams: Arc<RwLock<HashMap<String, Arc<IosStreamState>>>>,
    #[cfg(target_os = "macos")]
    stream_start_gates: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    #[cfg(target_os = "macos")]
    next_stream_id: AtomicU64,
    #[cfg(target_os = "macos")]
    capture_bin: Mutex<Option<PathBuf>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pointer_starts: std::sync::Mutex<HashMap<String, PointerDragStart>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    http_client: reqwest::Client,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    runner_pool: RunnerConnPool<UsbmuxTransport>,
    #[cfg(target_os = "macos")]
    runner_supervisor: crate::ios_runner_supervisor::IosRunnerSupervisor,
    #[cfg(target_os = "macos")]
    model_codes: std::sync::Mutex<HashMap<String, String>>,
    #[cfg(target_os = "macos")]
    lockdown_cache: std::sync::Mutex<HashMap<String, LockdownDeviceMetadata>>,
    #[cfg(target_os = "macos")]
    xcdevice_cache: Mutex<Option<CachedXcdeviceList>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    last_discovered_udids: std::sync::Mutex<HashSet<String>>,
    #[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
    test_runner_url: Option<String>,
}

impl IosBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            #[cfg(target_os = "macos")]
            streams: Arc::new(RwLock::new(HashMap::new())),
            #[cfg(target_os = "macos")]
            stream_start_gates: Arc::new(std::sync::Mutex::new(HashMap::new())),
            #[cfg(target_os = "macos")]
            next_stream_id: AtomicU64::new(1),
            #[cfg(target_os = "macos")]
            capture_bin: Mutex::new(None),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            pointer_starts: std::sync::Mutex::new(HashMap::new()),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            http_client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(6))
                .build()
                .expect("ios reqwest client"),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            runner_pool: RunnerConnPool::new(),
            #[cfg(target_os = "macos")]
            runner_supervisor: crate::ios_runner_supervisor::IosRunnerSupervisor::new(),
            #[cfg(target_os = "macos")]
            model_codes: std::sync::Mutex::new(HashMap::new()),
            #[cfg(target_os = "macos")]
            lockdown_cache: std::sync::Mutex::new(HashMap::new()),
            #[cfg(target_os = "macos")]
            xcdevice_cache: Mutex::new(None),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            last_discovered_udids: std::sync::Mutex::new(HashSet::new()),
            #[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
            test_runner_url: None,
        }
    }

    #[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
    fn with_test_runner_url(node_id: impl Into<String>, base_url: String) -> Self {
        let mut backend = Self::new(node_id);
        backend.test_runner_url = Some(base_url.trim_end_matches('/').to_string());
        backend
    }

    #[cfg(target_os = "macos")]
    fn stream_start_gate_for(&self, udid: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self
            .stream_start_gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            gates
                .entry(udid.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn clear_pointer_start(&self, udid: &str) {
        self.pointer_starts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(udid);
    }

    /// Parses raw `xcrun xcdevice list` JSON in read-only fail-closed mode (no live probe).
    pub fn parse_xcdevice_json(raw: &str, node_id: &str) -> Vec<DeviceDescriptor> {
        let Ok(entries) = serde_json::from_str::<Vec<XcDeviceEntry>>(raw) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter(|e| {
                !e.simulator.unwrap_or(false)
                    && e.platform
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains("iphoneos")
            })
            .map(|e| {
                let avail = e.available.unwrap_or(false);
                let name = e.name.unwrap_or_else(|| e.identifier.clone());
                let mut desc =
                    build_ios_device_descriptor(&e.identifier, &name, node_id, avail, false, None);
                if desc.width == 0
                    && let Some((w, h)) =
                        resolve_ios_display_dimensions_px(e.model_code.as_deref(), None)
                {
                    desc.width = w;
                    desc.height = h;
                }
                desc.display_corner_radii_px =
                    resolve_ios_display_corner_radii_px(e.model_code.as_deref(), None);
                desc
            })
            .collect()
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn parse_udid(device_id: &str) -> &str {
        device_id.strip_prefix("ios:").unwrap_or(device_id)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn runner_port() -> u16 {
        std::env::var("MGO_IOS_RUNNER_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(DEFAULT_IOS_RUNNER_PORT)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn runner_url_override() -> Option<String> {
        std::env::var("MGO_IOS_RUNNER_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    }

    #[cfg(target_os = "windows")]
    fn windows_usbmuxd_addr() -> Result<String, BackendError> {
        let env_val = std::env::var("MGO_USBMUXD_ADDR").ok();
        resolve_windows_usbmuxd_addr(env_val.as_deref()).map(|s| s.to_string())
    }

    #[cfg(target_os = "macos")]
    fn has_capture_toolchain() -> bool {
        if let Ok(bin) = std::env::var("MGO_IOS_CAPTURE_BIN")
            && PathBuf::from(bin).is_file()
        {
            return true;
        }
        if resolve_bundled_capture_binary(std::env::current_exe().ok().as_deref()).is_some() {
            return true;
        }
        PathBuf::from("/usr/bin/swiftc").is_file()
            || std::env::var_os("PATH")
                .is_some_and(|pv| std::env::split_paths(&pv).any(|d| d.join("swiftc").is_file()))
    }

    #[cfg(target_os = "macos")]
    async fn detect_capture_conflict_apps() -> Vec<&'static str> {
        let Ok(Ok(out)) = timeout(
            Duration::from_millis(500),
            Command::new("/bin/ps").args(["-eo", "comm="]).output(),
        )
        .await
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_ios_capture_conflict_apps(&String::from_utf8_lossy(&out.stdout))
    }

    #[cfg(target_os = "macos")]
    async fn ensure_capture_binary(&self) -> Result<PathBuf, BackendError> {
        if let Ok(custom) = std::env::var("MGO_IOS_CAPTURE_BIN") {
            let p = PathBuf::from(custom);
            if p.is_file() {
                return Ok(p);
            }
        }
        let mut guard = self.capture_bin.lock().await;
        if let Some(ref existing) = *guard
            && existing.is_file()
        {
            return Ok(existing.clone());
        }

        // Priority 1: Pre-bundled sibling binary next to `current_exe()` (e.g.
        // `mgo.app/Contents/MacOS/mgo-ios-capture`), avoiding runtime swiftc compilation and
        // ephemeral TMPDIR failures completely.
        if let Some(bundled) =
            resolve_bundled_capture_binary(std::env::current_exe().ok().as_deref())
        {
            *guard = Some(bundled.clone());
            return Ok(bundled);
        }

        // Priority 2: Persistent cache directory (`$HOME/Library/Caches/mgo`, fallback
        // `/tmp/mgo-cache`) with explicit `create_dir_all` so deleted subshell `TMPDIR` never
        // causes ENOENT black screens.
        let digest = sha256_hex(CAPTURE_HELPER_SWIFT.as_bytes());
        let short = &digest[..12];
        let cache_dirs = resolve_capture_cache_dirs(std::env::var("HOME").ok().as_deref());
        let cache_dir = prepare_capture_cache_dir(&cache_dirs).await?;
        let bin_path = cache_dir.join(format!("mgo-ios-capture-{short}"));
        if bin_path.is_file() {
            *guard = Some(bin_path.clone());
            return Ok(bin_path);
        }

        let src_path = cache_dir.join(format!("mgo-ios-capture-{short}.swift"));
        let tmp_bin = cache_dir.join(format!(
            "mgo-ios-capture-{short}-{}.tmp",
            std::process::id()
        ));
        tokio::fs::write(&src_path, CAPTURE_HELPER_SWIFT)
            .await
            .map_err(|e| {
                BackendError::Internal(format!(
                    "write swift capture helper to {} failed: {e}",
                    src_path.display()
                ))
            })?;

        let swiftc_bin = if PathBuf::from("/usr/bin/swiftc").is_file() {
            "/usr/bin/swiftc"
        } else {
            "swiftc"
        };
        let out = Command::new(swiftc_bin)
            .env("TMPDIR", &cache_dir)
            .arg("-O")
            .arg(&src_path)
            .arg("-o")
            .arg(&tmp_bin)
            .output()
            .await
            .map_err(|e| BackendError::Unavailable(format!("swiftc invocation failed: {e}")))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let _ = tokio::fs::remove_file(&tmp_bin).await;
            return Err(BackendError::Internal(format!(
                "swiftc failed compiling mgo-ios-capture: {}",
                stderr.trim()
            )));
        }

        tokio::fs::rename(&tmp_bin, &bin_path)
            .await
            .map_err(|e| BackendError::Internal(format!("rename capture binary failed: {e}")))?;
        *guard = Some(bin_path.clone());
        Ok(bin_path)
    }

    #[cfg(target_os = "macos")]
    async fn list_usbmux_usb_devices() -> Vec<UsbmuxUsbDevice> {
        let check_timeout = Duration::from_millis(500);
        let Ok(Ok(mut list_sock)) =
            timeout(check_timeout, UnixStream::connect(USBMUXD_SOCKET_PATH)).await
        else {
            return Vec::new();
        };
        let Ok(list_xml) = usbmux_rpc_with_timeout(
            &mut list_sock,
            build_usbmux_list_devices_plist(),
            1,
            check_timeout,
        )
        .await
        else {
            return Vec::new();
        };
        parse_usbmux_usb_devices(&list_xml)
    }

    #[cfg(target_os = "macos")]
    async fn list_usbmux_usb_udids() -> HashSet<String> {
        Self::list_usbmux_usb_devices()
            .await
            .into_iter()
            .map(|d| normalize_udid(&d.serial_number))
            .collect()
    }

    #[cfg(target_os = "macos")]
    async fn query_lockdown_metadata(dev_id: u32) -> LockdownDeviceMetadata {
        let connect_timeout = Duration::from_millis(500);
        let Ok(Ok(mut sock)) =
            timeout(connect_timeout, UnixStream::connect(USBMUXD_SOCKET_PATH)).await
        else {
            return LockdownDeviceMetadata::default();
        };
        let connect_plist = build_usbmux_connect_plist(dev_id, LOCKDOWND_PORT);
        let Ok(conn_xml) =
            usbmux_rpc_with_timeout(&mut sock, &connect_plist, 2, connect_timeout).await
        else {
            return LockdownDeviceMetadata::default();
        };
        if parse_usbmux_result_code(&conn_xml).unwrap_or(-1) != 0 {
            return LockdownDeviceMetadata::default();
        }
        let op_timeout = Duration::from_millis(350);
        let device_name = lockdown_get_value_over_stream(&mut sock, "DeviceName", op_timeout).await;
        let product_type =
            lockdown_get_value_over_stream(&mut sock, "ProductType", op_timeout).await;
        let product_version =
            lockdown_get_value_over_stream(&mut sock, "ProductVersion", op_timeout).await;
        let device_class =
            lockdown_get_value_over_stream(&mut sock, "DeviceClass", op_timeout).await;
        LockdownDeviceMetadata {
            device_name,
            product_type,
            product_version,
            device_class,
        }
    }

    #[cfg(target_os = "macos")]
    async fn fetch_xcdevice_json_best_effort(&self, usb_udids_sorted: &[String]) -> Option<String> {
        const XCDEVICE_CACHE_TTL: Duration = Duration::from_secs(4);
        {
            let guard = self.xcdevice_cache.lock().await;
            if let Some(cached) = guard.as_ref()
                && cached.fetched_at.elapsed() < XCDEVICE_CACHE_TTL
                && cached.usb_udids_sorted.as_slice() == usb_udids_sorted
            {
                return cached.json.clone();
            }
        }
        let fetched = match timeout(
            Duration::from_millis(2_500),
            Command::new("xcrun")
                .args(["xcdevice", "list", "--timeout", "1"])
                .output(),
        )
        .await
        {
            Ok(Ok(out)) if out.status.success() => String::from_utf8(out.stdout).ok(),
            _ => None,
        };
        let mut guard = self.xcdevice_cache.lock().await;
        *guard = Some(CachedXcdeviceList {
            fetched_at: std::time::Instant::now(),
            usb_udids_sorted: usb_udids_sorted.to_vec(),
            json: fetched.clone(),
        });
        fetched
    }

    #[cfg(target_os = "macos")]
    async fn is_usb_device_connected(udid: &str) -> bool {
        let usb_udids = Self::list_usbmux_usb_udids().await;
        resolve_usbmux_usb_attachment(udid, &usb_udids)
    }

    #[cfg(target_os = "macos")]
    fn spawn_capture_stderr_drain(
        stderr: tokio::process::ChildStderr,
        udid: String,
        last_diag: Arc<Mutex<Option<String>>>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            let mut captured: Vec<String> = Vec::new();
            let mut total_bytes: usize = 0;
            const MAX_LINES: usize = 32;
            const MAX_BYTES: usize = 4096;
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.contains("mgo-ios-capture:") {
                    warn!(udid = %udid, diag = %trimmed, "mgo-ios-capture stderr");
                } else {
                    debug!(udid = %udid, stderr = %trimmed, "mgo-ios-capture stderr");
                }
                if captured.len() < MAX_LINES && total_bytes < MAX_BYTES {
                    total_bytes = total_bytes.saturating_add(trimmed.len());
                    captured.push(trimmed.to_string());
                }
                if let Some(summary) = summarize_capture_stderr(&captured) {
                    *last_diag.lock().await = Some(summary);
                }
            }
        })
    }

    #[cfg(target_os = "macos")]
    async fn usbmux_connect(udid: &str, port: u16) -> Result<UnixStream, BackendError> {
        let mut list_sock = UnixStream::connect(USBMUXD_SOCKET_PATH)
            .await
            .map_err(|e| {
                BackendError::Unavailable(format!("connect /var/run/usbmuxd failed: {e}"))
            })?;
        let list_xml = usbmux_rpc(&mut list_sock, build_usbmux_list_devices_plist(), 1).await?;
        drop(list_sock);

        let dev_id = parse_usbmux_device_id(&list_xml, udid).ok_or_else(|| {
            BackendError::Unavailable(format!("iOS device {udid} not found on USB usbmuxd"))
        })?;

        let mut conn_sock = UnixStream::connect(USBMUXD_SOCKET_PATH)
            .await
            .map_err(|e| {
                BackendError::Unavailable(format!("connect /var/run/usbmuxd failed: {e}"))
            })?;
        let connect_plist = build_usbmux_connect_plist(dev_id, port);
        let conn_xml = usbmux_rpc(&mut conn_sock, &connect_plist, 2).await?;
        let code = parse_usbmux_result_code(&conn_xml).unwrap_or(-1);
        if code != 0 {
            return Err(BackendError::Unavailable(format!(
                "iOS XCUITest runner on {udid}:{port} refused usbmuxd connect (code={code}). {IOS_RUNNER_REMEDIATION_HINT}"
            )));
        }
        Ok(conn_sock)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn connect_usbmux_transport(
        udid: &str,
        port: u16,
    ) -> Result<UsbmuxTransport, BackendError> {
        #[cfg(target_os = "macos")]
        {
            Self::usbmux_connect(udid, port).await
        }
        #[cfg(target_os = "windows")]
        {
            let addr = Self::windows_usbmuxd_addr()?;
            usbmux_connect_tcp(&addr, udid, port).await
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn runner_http_request(
        &self,
        udid: &str,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        req_timeout: Duration,
    ) -> Result<(u16, Vec<u8>), BackendError> {
        #[cfg(test)]
        let override_url = self
            .test_runner_url
            .clone()
            .or_else(Self::runner_url_override);
        #[cfg(not(test))]
        let override_url = Self::runner_url_override();
        Self::runner_http_request_with_override(
            &self.http_client,
            &self.runner_pool,
            udid,
            method,
            path,
            body,
            req_timeout,
            override_url,
        )
        .await
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn runner_http_request_with(
        http_client: &reqwest::Client,
        pool: &RunnerConnPool<UsbmuxTransport>,
        udid: &str,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        req_timeout: Duration,
    ) -> Result<(u16, Vec<u8>), BackendError> {
        Self::runner_http_request_with_override(
            http_client,
            pool,
            udid,
            method,
            path,
            body,
            req_timeout,
            Self::runner_url_override(),
        )
        .await
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[allow(clippy::too_many_arguments)]
    async fn runner_http_request_with_override(
        http_client: &reqwest::Client,
        pool: &RunnerConnPool<UsbmuxTransport>,
        udid: &str,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        req_timeout: Duration,
        runner_url_override: Option<String>,
    ) -> Result<(u16, Vec<u8>), BackendError> {
        if let Some(base) = runner_url_override {
            let url = format!("{base}{path}");
            let req = match method {
                "GET" => http_client.get(&url),
                "POST" => {
                    let mut b = http_client
                        .post(&url)
                        .header("Content-Type", "application/json");
                    if let Some(bytes) = body {
                        b = b.body(bytes.to_vec());
                    }
                    b
                }
                other => {
                    return Err(BackendError::Internal(format!(
                        "unsupported HTTP method {other}"
                    )));
                }
            };
            let fut = async {
                let mut resp = req.send().await.map_err(|e| {
                    BackendError::Unavailable(format!("iOS runner HTTP error: {e}"))
                })?;
                let status = resp.status().as_u16();
                if let Some(cl) = resp.content_length()
                    && cl > MAX_RUNNER_RESPONSE_BYTES as u64
                {
                    return Err(BackendError::Internal(format!(
                        "iOS runner HTTP response Content-Length {cl} exceeds {MAX_RUNNER_RESPONSE_BYTES}-byte limit"
                    )));
                }
                let mut out = Vec::new();
                while let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|e| BackendError::Unavailable(format!("iOS runner read error: {e}")))?
                {
                    if out.len().saturating_add(chunk.len()) > MAX_RUNNER_RESPONSE_BYTES {
                        return Err(BackendError::Internal(format!(
                            "iOS runner HTTP response exceeded {MAX_RUNNER_RESPONSE_BYTES}-byte limit"
                        )));
                    }
                    out.extend_from_slice(&chunk);
                }
                Ok((status, out))
            };
            let res = timeout(req_timeout, fut)
                .await
                .map_err(|_| BackendError::Unavailable(format!("iOS runner timeout on {path}")));
            return match res {
                Ok(Ok(ok)) => {
                    pool.mark_ready(udid);
                    Ok(ok)
                }
                Ok(Err(e)) => {
                    pool.invalidate_device(udid);
                    Err(e)
                }
                Err(timeout_err) => {
                    pool.invalidate_device(udid);
                    Err(timeout_err)
                }
            };
        }

        let port = Self::runner_port();
        pool.execute_request(
            udid,
            port,
            method,
            path,
            body,
            req_timeout,
            POOLED_CONN_MAX_IDLE,
            || Self::connect_usbmux_transport(udid, port),
        )
        .await
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn probe_runner_health(
        &self,
        udid: &str,
        probe_timeout: Duration,
    ) -> Option<RunnerHealth> {
        self.runner_pool
            .health_cache()
            .get_or_probe(udid, DEFAULT_HEALTH_CACHE_TTL, || async {
                let (status, body) = self
                    .runner_http_request(udid, "GET", "/health", None, probe_timeout)
                    .await
                    .ok()?;
                if status != 200 {
                    self.runner_pool.invalidate_device(udid);
                    return None;
                }
                let health: RunnerHealth = serde_json::from_slice(&body).ok()?;
                if !health.ok {
                    self.runner_pool.invalidate_device(udid);
                    return None;
                }
                Some(health)
            })
            .await
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn frame_dimensions_for_input(&self, udid: &str) -> (u32, u32) {
        #[cfg(target_os = "macos")]
        if let Some(state) = get_live_stream_or_prune(&self.streams, udid).await {
            let (w, h) = state.dimensions();
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
        #[cfg(target_os = "macos")]
        let cached_model_code = self
            .model_codes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(udid)
            .cloned();
        #[cfg(not(target_os = "macos"))]
        let cached_model_code: Option<String> = None;

        let health = self
            .probe_runner_health(udid, Duration::from_millis(800))
            .await;
        if let Some((w, h)) =
            resolve_ios_display_dimensions_px(cached_model_code.as_deref(), health.as_ref())
            && w > 0
            && h > 0
        {
            return (w, h);
        }
        (0, 0)
    }

    #[cfg(target_os = "macos")]
    async fn capture_once_png(&self, udid: &str) -> Result<RgbaFrame, BackendError> {
        let bin = self.ensure_capture_binary().await?;
        let mut retry_state = CaptureRetryState::new(CaptureRetryPolicy::default());

        loop {
            let child = Command::new(&bin)
                .args(["--udid", udid, "--once-png"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| {
                    BackendError::Internal(format!("spawn mgo-ios-capture failed: {e}"))
                })?;

            let attempt_res: Result<RgbaFrame, BackendError> =
                match timeout(Duration::from_secs(10), child.wait_with_output()).await {
                    Err(_) => Err(BackendError::Unavailable(
                        "iOS USB frame capture timed out".into(),
                    )),
                    Ok(Err(e)) => Err(BackendError::Unavailable(format!(
                        "mgo-ios-capture wait failed: {e}"
                    ))),
                    Ok(Ok(out)) => {
                        if !out.status.success() || out.stdout.len() < 21 {
                            let err = String::from_utf8_lossy(&out.stderr);
                            Err(BackendError::Unavailable(format!(
                                "iOS USB frame capture failed: {}",
                                err.trim()
                            )))
                        } else {
                            let mut hdr_buf = [0u8; 21];
                            hdr_buf.copy_from_slice(&out.stdout[..21]);
                            let hdr = parse_capture_header(&hdr_buf);
                            let end = 21 + hdr.payload_len as usize;
                            if hdr.kind != 4 || out.stdout.len() < end {
                                Err(BackendError::Internal(
                                    "unexpected capture frame from mgo-ios-capture --once-png"
                                        .into(),
                                ))
                            } else {
                                decode_png_to_rgba(&out.stdout[21..end], hdr.timestamp_ms)
                                    .map_err(BackendError::Internal)
                            }
                        }
                    }
                };

            match attempt_res {
                Ok(frame) => return Ok(frame),
                Err(err @ BackendError::Unavailable(_)) => {
                    let usb_connected = Self::is_usb_device_connected(udid).await;
                    match retry_state.on_capture_exit(true, usb_connected) {
                        CaptureRetryDecision::RetryAfter { attempt, backoff } => {
                            debug!(
                                udid = %udid,
                                attempt,
                                backoff_ms = backoff.as_millis() as u64,
                                "transient mgo-ios-capture --once-png exit; retrying"
                            );
                            sleep(backoff).await;
                        }
                        CaptureRetryDecision::GiveUp(_) => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn runner_screenshot_png(
        http_client: &reqwest::Client,
        pool: &RunnerConnPool<UsbmuxTransport>,
        udid: &str,
        req_timeout: Duration,
    ) -> Result<(u32, u32, Vec<u8>, u64), BackendError> {
        let t0 = now_ms();
        let (status, png_bytes) = Self::runner_http_request_with(
            http_client,
            pool,
            udid,
            "GET",
            "/screenshot",
            None,
            req_timeout,
        )
        .await?;
        if status != 200 || png_bytes.is_empty() {
            pool.invalidate_device(udid);
            return Err(BackendError::Unavailable(format!(
                "iOS runner /screenshot failed (HTTP {status})"
            )));
        }
        let (w, h) = parse_png_dimensions(&png_bytes).ok_or_else(|| {
            BackendError::Internal("iOS runner /screenshot returned invalid PNG header".into())
        })?;
        Ok((w, h, png_bytes, now_ms().saturating_sub(t0)))
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn ensure_runner_ready_fast(
        &self,
        device_id: &str,
        udid: &str,
    ) -> Result<(), BackendError> {
        if self.runner_pool.is_recently_ready(udid, 15_000) {
            return Ok(());
        }
        if self
            .probe_runner_health(udid, Duration::from_millis(600))
            .await
            .is_some()
        {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if Self::runner_url_override().is_none() && Self::is_usb_device_connected(udid).await {
            self.runner_supervisor.ensure_started(
                udid,
                Self::runner_port(),
                self.runner_pool.clone(),
            );
        }
        #[cfg(target_os = "macos")]
        let extra = self
            .runner_supervisor
            .diagnostic(udid)
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        #[cfg(not(target_os = "macos"))]
        let extra = String::new();
        Err(BackendError::Unavailable(format!(
            "iOS human input for {device_id} fails closed: XCUITest runner not connected{extra}. {IOS_RUNNER_REMEDIATION_HINT}"
        )))
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    async fn runner_screenshot_rgba(&self, udid: &str) -> Result<RgbaFrame, BackendError> {
        let (_, _, png_bytes, _) = Self::runner_screenshot_png(
            &self.http_client,
            &self.runner_pool,
            udid,
            Duration::from_secs(5),
        )
        .await?;
        decode_png_to_rgba(&png_bytes, now_ms()).map_err(BackendError::Internal)
    }
}

#[async_trait]
impl ControlBackend for IosBackend {
    fn name(&self) -> &'static str {
        "ios"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "macos")]
        {
            // 1. `/var/run/usbmuxd` (`ConnectionType == "USB"`) is the authoritative, instant
            //    (<2ms), OS-version-independent source of truth for USB-attached iPhones (works on
            //    iOS 12..18, 40-char legacy AND 25-char modern UDIDs, even when `xcdevice` omits
            //    the phone or reports `available: false` while preparing symbols).
            let usbmux_usb = Self::list_usbmux_usb_devices().await;
            let usb_udids: HashSet<String> = usbmux_usb
                .iter()
                .map(|d| normalize_udid(&d.serial_number))
                .collect();
            let mut usb_udids_sorted: Vec<String> = usb_udids.iter().cloned().collect();
            usb_udids_sorted.sort();

            self.runner_supervisor
                .prune_absent_usb_udids(&usb_udids)
                .await;

            // Prune stale `lockdownd` metadata for unplugged phones and identify newly attached
            // USB phones needing a fast (~3ms) unauthenticated `lockdownd` GetValue lookup.
            let missing_lockdown: Vec<(String, u32)> = {
                let mut cache = self
                    .lockdown_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                cache.retain(|k, _| usb_udids.contains(k));
                usbmux_usb
                    .iter()
                    .filter_map(|d| {
                        let norm = normalize_udid(&d.serial_number);
                        let needs_fetch = cache
                            .get(&norm)
                            .is_none_or(|m| m.device_name.is_none() || m.product_type.is_none());
                        needs_fetch.then_some((norm, d.device_id))
                    })
                    .collect()
            };

            // Run `lockdownd` metadata lookups (concurrent across newly plugged USB iPhones) and
            // best-effort `xcdevice` enrichment in parallel. Even if `xcdevice` fails, times out,
            // omits the phone, or says `available: false`, USB-attached phones are NEVER dropped.
            let lockdown_fut = join_all(missing_lockdown.into_iter().map(
                |(norm, dev_id)| async move {
                    let meta = Self::query_lockdown_metadata(dev_id).await;
                    (norm, meta)
                },
            ));
            let xcdevice_fut = self.fetch_xcdevice_json_best_effort(&usb_udids_sorted);
            let (fetched_lockdown, xcdevice_json) = tokio::join!(lockdown_fut, xcdevice_fut);

            let lockdown_snapshot: HashMap<String, LockdownDeviceMetadata> = {
                let mut cache = self
                    .lockdown_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for (norm, meta) in fetched_lockdown {
                    if meta.has_useful_fields() {
                        cache.insert(norm, meta);
                    }
                }
                cache.clone()
            };

            let merged = merge_macos_ios_discovery(
                &usbmux_usb,
                xcdevice_json.as_deref(),
                &lockdown_snapshot,
            );

            // Evict any previously discovered iOS devices that are no longer present from IOS_PROBE_CACHE.
            let current_norm_udids: HashSet<String> = merged
                .iter()
                .map(|d| normalize_udid(&d.udid))
                .filter(|u| !u.is_empty())
                .collect();
            let disconnected_udids: Vec<String> = {
                let mut guard = self
                    .last_discovered_udids
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let gone: Vec<String> = guard.difference(&current_norm_udids).cloned().collect();
                *guard = current_norm_udids;
                gone
            };
            evict_ios_probe_snapshots(disconnected_udids.iter().map(String::as_str));

            let present_udids: HashSet<&str> = merged
                .iter()
                .filter(|d| d.effective_available)
                .map(|d| d.udid.as_str())
                .collect();
            self.runner_pool.prune_absent_udids(&present_udids);
            {
                let mut starts = self
                    .pointer_starts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                starts.retain(|k, _| present_udids.contains(k.as_str()));
            }
            {
                let mut codes = self
                    .model_codes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                codes.retain(|k, _| present_udids.contains(k.as_str()));
                for d in &merged {
                    if let Some(code) = d.model_code.as_deref()
                        && !code.trim().is_empty()
                    {
                        codes.insert(d.udid.clone(), code.trim().to_string());
                    }
                }
            }

            let has_capture = Self::has_capture_toolchain();
            let has_runner_override = Self::runner_url_override().is_some();
            let conflict_apps = if merged.iter().any(|d| d.usb_attached) {
                Self::detect_capture_conflict_apps().await
            } else {
                Vec::new()
            };

            // Probe all attached iPhones concurrently so a stalled iPhone #2 NEVER delays
            // discovery of iPhones #1, #3, #4, #5.
            let futures = merged.into_iter().map(|d| {
                let conflict_apps_ref = &conflict_apps;
                let ld_meta = lockdown_snapshot.get(&normalize_udid(&d.udid)).cloned();
                async move {
                    let avail = d.effective_available;
                    let usb_attached = d.usb_attached;
                    if avail
                        && !usb_attached
                        && d.xcdevice_interface
                            .as_deref()
                            .is_some_and(|i| i.eq_ignore_ascii_case("usb"))
                    {
                        debug!(
                            udid = %d.udid,
                            "xcdevice reported interface=usb but usbmuxd has no USB attachment (Wi-Fi/CoreDevice paired only); failing closed for CoreMediaIO USB video"
                        );
                    }
                    let runner_health = if avail && (usb_attached || has_runner_override) {
                        self.probe_runner_health(&d.udid, Duration::from_millis(500))
                            .await
                    } else {
                        self.runner_pool.invalidate_device(&d.udid);
                        self.clear_pointer_start(&d.udid);
                        None
                    };
                    if avail && usb_attached && !has_runner_override && runner_health.is_none() {
                        self.runner_supervisor.ensure_started(
                            &d.udid,
                            Self::runner_port(),
                            self.runner_pool.clone(),
                        );
                    }
                    let sup_diag = self.runner_supervisor.diagnostic(&d.udid);
                    record_ios_probe_snapshot(IosProbeSnapshot {
                        udid: d.udid.clone(),
                        name: d.name.clone(),
                        model_code: d
                            .model_code
                            .clone()
                            .or_else(|| ld_meta.as_ref().and_then(|m| m.product_type.clone())),
                        os_version: ld_meta.as_ref().and_then(|m| m.product_version.clone()),
                        device_class: ld_meta.as_ref().and_then(|m| m.device_class.clone()),
                        usb_attached,
                        available: avail,
                        has_capture_toolchain: has_capture,
                        runner_connected: runner_health.as_ref().is_some_and(|h| h.ok),
                        supervisor_diagnostic: sup_diag.clone(),
                        xcdevice_busy_note: d.xcdevice_busy_note.clone(),
                        conflict_apps: if usb_attached {
                            conflict_apps_ref.iter().map(|s| (*s).to_string()).collect()
                        } else {
                            Vec::new()
                        },
                        updated_at_ms: now_ms(),
                    });
                    let mut desc = build_ios_device_descriptor_with_transport(
                        &d.udid,
                        &d.name,
                        &self.node_id,
                        avail,
                        usb_attached,
                        has_capture,
                        true,
                        runner_health.as_ref(),
                    );
                    if runner_health.is_none() && avail && usb_attached {
                        if let Some(sup_diag) = sup_diag.as_deref() {
                            desc.detail = Some(format!(
                                "USB CoreMediaIO live video ready; Apple XCUITest runner: {sup_diag}"
                            ));
                        } else if let Some(busy_note) = d.xcdevice_busy_note.as_deref() {
                            desc.detail = Some(format!(
                                "USB CoreMediaIO live video ready; Xcode device prep: {busy_note}"
                            ));
                        }
                    }
                    desc.display_corner_radii_px = resolve_ios_display_corner_radii_px(
                        d.model_code.as_deref(),
                        runner_health.as_ref(),
                    );
                    if let Some((w, h)) = resolve_ios_display_dimensions_px(
                        d.model_code.as_deref(),
                        runner_health.as_ref(),
                    ) {
                        desc.width = w;
                        desc.height = h;
                    }
                    if let Some(st) =
                        get_live_stream_or_prune(&self.streams, &d.udid).await
                    {
                        let (sw, sh) = st.dimensions();
                        if sw > 0
                            && sh > 0
                            && (desc.width == 0
                                || desc.height == 0
                                || (runner_health
                                    .as_ref()
                                    .is_some_and(is_legacy_ios_compat_runner_dims)
                                    && sw.max(sh) > desc.width.max(desc.height)))
                        {
                            desc.width = sw;
                            desc.height = sh;
                        }
                    }
                    if usb_attached && !conflict_apps_ref.is_empty() {
                        let apps = conflict_apps_ref.join(", ");
                        let note = format!(
                            " Note: {apps} is running and may hold an exclusive CoreMediaIO USB capture lock."
                        );
                        desc.detail = Some(match desc.detail {
                            Some(prev) => format!("{prev}{note}"),
                            None => note.trim().to_string(),
                        });
                    }
                    desc
                }
            });
            join_all(futures).await
        }
        #[cfg(target_os = "windows")]
        {
            let Ok(addr) = Self::windows_usbmuxd_addr() else {
                // Non-loopback or invalid MGO_USBMUXD_ADDR fails closed.
                return Vec::new();
            };
            let Ok(devices) = usbmux_list_devices_tcp(&addr).await else {
                // Apple Mobile Device Service (iTunes / usbmuxd TCP 127.0.0.1:27015) not running:
                // strictly fail-closed with zero fabricated devices and evict previously seen snapshots.
                let prev: Vec<String> = {
                    let mut guard = self
                        .last_discovered_udids
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.drain().collect()
                };
                evict_ios_probe_snapshots(prev.iter().map(String::as_str));
                return Vec::new();
            };
            let current_norm_udids: HashSet<String> = devices
                .iter()
                .map(|d| normalize_udid(&d.serial_number))
                .filter(|u| !u.is_empty())
                .collect();
            let disconnected_udids: Vec<String> = {
                let mut guard = self
                    .last_discovered_udids
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let gone: Vec<String> = guard.difference(&current_norm_udids).cloned().collect();
                *guard = current_norm_udids;
                gone
            };
            evict_ios_probe_snapshots(disconnected_udids.iter().map(String::as_str));
            let present_udids: HashSet<&str> =
                devices.iter().map(|d| d.serial_number.as_str()).collect();
            self.runner_pool.prune_absent_udids(&present_udids);
            {
                let mut starts = self
                    .pointer_starts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                starts.retain(|k, _| present_udids.contains(k.as_str()));
            }
            // Probe all attached iPhones concurrently so one stalled device never delays others.
            let futures = devices.into_iter().map(|dev| async move {
                let runner_health = self
                    .probe_runner_health(&dev.serial_number, Duration::from_millis(500))
                    .await;
                record_ios_probe_snapshot(IosProbeSnapshot {
                    udid: dev.serial_number.clone(),
                    name: format!("iPhone ({})", dev.serial_number),
                    model_code: runner_health.as_ref().and_then(|h| h.product_type.clone()),
                    os_version: None,
                    device_class: Some("iPhone".to_string()),
                    usb_attached: true,
                    available: true,
                    has_capture_toolchain: false,
                    runner_connected: runner_health.as_ref().is_some_and(|h| h.ok),
                    supervisor_diagnostic: None,
                    xcdevice_busy_note: None,
                    conflict_apps: Vec::new(),
                    updated_at_ms: now_ms(),
                });
                build_ios_device_descriptor(
                    &dev.serial_number,
                    &format!("iPhone ({})", dev.serial_number),
                    &self.node_id,
                    true,
                    false,
                    runner_health.as_ref(),
                )
            });
            join_all(futures).await
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        #[cfg(target_os = "macos")]
        {
            let udid = Self::parse_udid(device_id).to_string();
            // Proactively kick off the supervised Apple XCUITest control runner when opening a
            // USB-attached iPhone stream so touch/nav control becomes ready automatically even if
            // `start_stream` is called before `discover()`.
            if Self::runner_url_override().is_none()
                && self
                    .runner_pool
                    .health_cache()
                    .get_fresh(&udid, DEFAULT_HEALTH_CACHE_TTL)
                    .is_none()
                && Self::is_usb_device_connected(&udid).await
            {
                self.runner_supervisor.ensure_started(
                    &udid,
                    Self::runner_port(),
                    self.runner_pool.clone(),
                );
            }
            // Serialize concurrent `start_stream` calls strictly per-UDID so 5 different iPhones
            // start streams completely concurrently while duplicate calls for the same UDID coalesce.
            let start_gate = self.stream_start_gate_for(&udid);
            let _start_guard = start_gate.lock().await;
            if let Some(existing) = get_live_stream_or_prune(&self.streams, &udid).await {
                let (w, h) = existing.dimensions();
                if existing.is_h264_active() {
                    existing.request_keyframe_best_effort().await;
                }
                let init_cfg = existing.cached_config.read().await.clone();
                let init_kf = existing.cached_keyframe.read().await.clone();
                let codec = if existing.is_h264_active() || init_cfg.is_some() {
                    VideoCodecKind::H264
                } else {
                    VideoCodecKind::Png
                };
                return Ok(StreamHandle {
                    rx: existing.tx.subscribe(),
                    width: w,
                    height: h,
                    codec,
                    initial_config: init_cfg,
                    initial_keyframe: init_kf,
                });
            }

            let (capture_bin, capture_compile_err) = match self.ensure_capture_binary().await {
                Ok(bin) => (Some(bin), None),
                Err(err) => {
                    warn!(device_id = %device_id, error = %err, "failed to prepare mgo-ios-capture binary");
                    (None, Some(err.to_string()))
                }
            };
            let stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
            let (tx, _) = broadcast::channel::<FramePacket>(128);
            let (dims_tx, dims_rx) = watch::channel::<(u32, u32)>((0, 0));
            let (snap_tx, snap_rx) = watch::channel::<Option<RgbaFrame>>(None);
            let cached_config = Arc::new(RwLock::new(None::<FramePacket>));
            let cached_keyframe = Arc::new(RwLock::new(None::<FramePacket>));
            let alive = Arc::new(AtomicBool::new(true));
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let shutdown_tx = Arc::new(shutdown_tx);
            let last_h264_ms = Arc::new(AtomicU64::new(0));
            let last_runner_frame_ms = Arc::new(AtomicU64::new(0));
            let coremedia_fallback_mode = Arc::new(AtomicBool::new(capture_bin.is_none()));
            let last_capture_diag: Arc<Mutex<Option<String>>> =
                Arc::new(Mutex::new(capture_compile_err));
            let active_producers =
                Arc::new(AtomicUsize::new(if capture_bin.is_some() { 2 } else { 1 }));
            let seq_counter = Arc::new(AtomicU32::new(0));
            let latency = Arc::new(Mutex::new(LatencyTracker::new(64)));
            let stdin_slot: Arc<Mutex<Option<ChildStdin>>> = Arc::new(Mutex::new(None));
            let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

            let mut tasks = Vec::new();

            // Task 1: Hardware-encoded CoreMediaIO USB H.264 stream (60fps) with piped stderr
            // diagnostics, first-frame watchdog, bounded fast retry on transient USB glitches,
            // and automatic handover + periodic recovery when XCUITest runner `/screenshot`
            // fallback is actively delivering live frames.
            if let Some(bin) = capture_bin {
                let tx_c = tx.clone();
                let dims_tx_c = dims_tx.clone();
                let cfg_c = Arc::clone(&cached_config);
                let kf_c = Arc::clone(&cached_keyframe);
                let alive_c = Arc::clone(&alive);
                let shutdown_tx_c = Arc::clone(&shutdown_tx);
                let mut shutdown_rx_c = shutdown_rx.clone();
                let last_h264_c = Arc::clone(&last_h264_ms);
                let last_runner_c = Arc::clone(&last_runner_frame_ms);
                let fallback_mode_c = Arc::clone(&coremedia_fallback_mode);
                let diag_c = Arc::clone(&last_capture_diag);
                let active_producers_c = Arc::clone(&active_producers);
                let seq_c = Arc::clone(&seq_counter);
                let lat_c = Arc::clone(&latency);
                let stdin_c = Arc::clone(&stdin_slot);
                let child_c = Arc::clone(&child_slot);
                let streams_c = Arc::clone(&self.streams);
                let pool_c = self.runner_pool.clone();
                let udid_c = udid.clone();

                tasks.push(tokio::spawn(async move {
                    let _producer_guard = ProducerExitGuard {
                        active_producers: active_producers_c,
                        alive: Arc::clone(&alive_c),
                        shutdown_tx: Arc::clone(&shutdown_tx_c),
                    };
                    let mut retry_state = CaptureRetryState::new(CaptureRetryPolicy::default());
                    while alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow() {
                        // Fast pre-flight: macOS CoreMediaIO screen capture requires USB attachment.
                        if !Self::is_usb_device_connected(&udid_c).await {
                            let msg = format!(
                                "iOS device {udid_c} is not attached via USB usbmuxd (paired over Wi-Fi/CoreDevice only; CoreMediaIO live mirror requires a physical USB cable)"
                            );
                            *diag_c.lock().await = Some(msg.clone());
                            // Give Task 2 a brief window to deliver a runner frame if MGO_IOS_RUNNER_URL is set.
                            if Self::runner_url_override().is_some()
                                && last_runner_c.load(Ordering::Acquire) == 0
                                && sleep_or_shutdown(
                                    Duration::from_millis(500),
                                    &mut shutdown_rx_c,
                                )
                                .await
                            {
                                break;
                            }
                            let still_alive =
                                alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow();
                            let runner_active = is_runner_fallback_fresh(
                                last_runner_c.load(Ordering::Acquire),
                                now_ms(),
                                DEFAULT_RUNNER_FALLBACK_FRESH_MS,
                            );
                            match retry_state.on_capture_exit_with_fallback(
                                still_alive,
                                false,
                                runner_active,
                                DEFAULT_COREMEDIA_RECOVERY_INTERVAL,
                            ) {
                                CaptureStreamAction::HoldForPeriodicRecovery { interval } => {
                                    fallback_mode_c.store(true, Ordering::Release);
                                    warn!(
                                        udid = %udid_c,
                                        interval_s = interval.as_secs(),
                                        diag = %msg,
                                        "CoreMediaIO USB unavailable; keeping XCUITest runner PNG fallback active and retrying periodically"
                                    );
                                    if sleep_or_shutdown(interval, &mut shutdown_rx_c).await {
                                        break;
                                    }
                                    continue;
                                }
                                CaptureStreamAction::RetryFast { backoff, .. } => {
                                    if sleep_or_shutdown(backoff, &mut shutdown_rx_c).await {
                                        break;
                                    }
                                    continue;
                                }
                                CaptureStreamAction::GiveUp(reason) => {
                                    fallback_mode_c.store(true, Ordering::Release);
                                    if reason == CaptureGiveUpReason::DeviceDisconnectedFromUsb
                                        && Self::runner_url_override().is_none()
                                    {
                                        pool_c.invalidate_device(&udid_c);
                                    }
                                    warn!(
                                        udid = %udid_c,
                                        ?reason,
                                        diag = %msg,
                                        "mgo-ios-capture stopped (no USB attachment and no active runner fallback)"
                                    );
                                    break;
                                }
                            }
                        }

                        let spawned = Command::new(&bin)
                            .args([
                                "--udid",
                                &udid_c,
                                "--max-fps",
                                "60",
                                "--device-timeout",
                                "4.5",
                                "--startup-timeout",
                                "5.0",
                            ])
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped())
                            .kill_on_drop(true)
                            .spawn();
                        let mut child = match spawned {
                            Ok(c) => c,
                            Err(err) => {
                                *diag_c.lock().await =
                                    Some(format!("failed to spawn mgo-ios-capture: {err}"));
                                let still_alive =
                                    alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow();
                                let usb_ok = if still_alive {
                                    Self::is_usb_device_connected(&udid_c).await
                                } else {
                                    false
                                };
                                let runner_active = is_runner_fallback_fresh(
                                    last_runner_c.load(Ordering::Acquire),
                                    now_ms(),
                                    DEFAULT_RUNNER_FALLBACK_FRESH_MS,
                                );
                                match retry_state.on_capture_exit_with_fallback(
                                    still_alive,
                                    usb_ok,
                                    runner_active,
                                    DEFAULT_COREMEDIA_RECOVERY_INTERVAL,
                                ) {
                                    CaptureStreamAction::RetryFast { attempt, backoff } => {
                                        warn!(
                                            udid = %udid_c,
                                            error = %err,
                                            attempt,
                                            backoff_ms = backoff.as_millis() as u64,
                                            "mgo-ios-capture spawn failed; bounded retry"
                                        );
                                        if sleep_or_shutdown(backoff, &mut shutdown_rx_c).await {
                                            break;
                                        }
                                        continue;
                                    }
                                    CaptureStreamAction::HoldForPeriodicRecovery { interval } => {
                                        fallback_mode_c.store(true, Ordering::Release);
                                        warn!(
                                            udid = %udid_c,
                                            error = %err,
                                            interval_s = interval.as_secs(),
                                            "mgo-ios-capture spawn failed; keeping runner PNG fallback active and retrying periodically"
                                        );
                                        if sleep_or_shutdown(interval, &mut shutdown_rx_c).await {
                                            break;
                                        }
                                        continue;
                                    }
                                    CaptureStreamAction::GiveUp(reason) => {
                                        fallback_mode_c.store(true, Ordering::Release);
                                        if reason == CaptureGiveUpReason::DeviceDisconnectedFromUsb
                                            && Self::runner_url_override().is_none()
                                        {
                                            pool_c.invalidate_device(&udid_c);
                                        }
                                        warn!(
                                            udid = %udid_c,
                                            error = %err,
                                            ?reason,
                                            "mgo-ios-capture spawn recovery stopped"
                                        );
                                        break;
                                    }
                                }
                            }
                        };

                        let Some(c_stdin) = child.stdin.take() else {
                            let _ = child.kill().await;
                            let _ = timeout(Duration::from_millis(200), child.wait()).await;
                            break;
                        };
                        let Some(mut c_stdout) = child.stdout.take() else {
                            let _ = child.kill().await;
                            let _ = timeout(Duration::from_millis(200), child.wait()).await;
                            break;
                        };
                        let stderr_task = child.stderr.take().map(|c_stderr| {
                            Self::spawn_capture_stderr_drain(
                                c_stderr,
                                udid_c.clone(),
                                Arc::clone(&diag_c),
                            )
                        });

                        *stdin_c.lock().await = Some(c_stdin);
                        *child_c.lock().await = Some(child);

                        let mut hdr_buf = [0u8; 21];
                        let mut got_first_frame_from_child = false;
                        while alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow() {
                            let read_res = if !got_first_frame_from_child {
                                match timeout(
                                    DEFAULT_CAPTURE_FIRST_FRAME_TIMEOUT,
                                    c_stdout.read_exact(&mut hdr_buf),
                                )
                                .await
                                {
                                    Ok(r) => r,
                                    Err(_) => {
                                        let msg = format!(
                                            "mgo-ios-capture produced 0 frames within {}s (CoreMediaIO silent, locked, or blocked)",
                                            DEFAULT_CAPTURE_FIRST_FRAME_TIMEOUT.as_secs()
                                        );
                                        warn!(udid = %udid_c, diag = %msg, "CoreMediaIO startup watchdog triggered");
                                        *diag_c.lock().await = Some(msg);
                                        break;
                                    }
                                }
                            } else {
                                c_stdout.read_exact(&mut hdr_buf).await
                            };
                            if read_res.is_err() {
                                debug!(udid = %udid_c, "mgo-ios-capture stdout closed");
                                break;
                            }
                            let hdr = parse_capture_header(&hdr_buf);
                            if hdr.payload_len == 0 || hdr.payload_len > 32 * 1024 * 1024 {
                                warn!(udid = %udid_c, len = hdr.payload_len, "invalid capture payload length");
                                break;
                            }
                            let mut payload = vec![0u8; hdr.payload_len as usize];
                            if c_stdout.read_exact(&mut payload).await.is_err() {
                                break;
                            }

                            match hdr.kind {
                                1..=3 => {
                                    let is_config = hdr.kind == 1;
                                    let is_keyframe = hdr.kind == 2;
                                    let seq = seq_c.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                    let pkt = FramePacket {
                                        seq,
                                        timestamp_ms: hdr.timestamp_ms,
                                        codec: VideoCodecKind::H264,
                                        is_config,
                                        is_keyframe,
                                        width: hdr.width,
                                        height: hdr.height,
                                        payload: Bytes::from(payload),
                                    };
                                    if is_config {
                                        *cfg_c.write().await = Some(pkt.clone());
                                    } else {
                                        if !got_first_frame_from_child {
                                            got_first_frame_from_child = true;
                                            if fallback_mode_c.swap(false, Ordering::AcqRel) {
                                                info!(
                                                    udid = %udid_c,
                                                    width = hdr.width,
                                                    height = hdr.height,
                                                    "CoreMediaIO USB H.264 recovered; upgrading stream from runner PNG fallback"
                                                );
                                            }
                                        }
                                        retry_state.record_live_frame();
                                        last_h264_c.store(now_ms(), Ordering::Release);
                                        let delta = now_ms().saturating_sub(hdr.timestamp_ms);
                                        lat_c.lock().await.record(delta);
                                        if is_keyframe {
                                            *kf_c.write().await = Some(pkt.clone());
                                        }
                                    }
                                    let _ = tx_c.send(pkt);
                                    if !is_config && hdr.width > 0 && hdr.height > 0 {
                                        let _ = dims_tx_c.send((hdr.width, hdr.height));
                                    }
                                }
                                4 => {
                                    if hdr.width > 0 && hdr.height > 0 {
                                        let _ = dims_tx_c.send((hdr.width, hdr.height));
                                    }
                                    if let Ok(rgba) = decode_png_to_rgba(&payload, hdr.timestamp_ms) {
                                        let _ = snap_tx.send(Some(rgba));
                                    }
                                }
                                other => {
                                    debug!(udid = %udid_c, kind = other, "ignoring unknown ios capture packet kind");
                                }
                            }
                        }

                        // Cleanly release and reap child handles before evaluating recovery/fallback.
                        *stdin_c.lock().await = None;
                        if let Some(mut c) = child_c.lock().await.take()
                            && timeout(Duration::from_millis(500), c.wait()).await.is_err()
                        {
                            let _ = c.kill().await;
                            let _ = timeout(Duration::from_millis(200), c.wait()).await;
                        }
                        if let Some(st) = stderr_task {
                            let _ = timeout(Duration::from_millis(150), st).await;
                        }

                        let still_alive =
                            alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow();
                        let usb_ok = if still_alive {
                            Self::is_usb_device_connected(&udid_c).await
                        } else {
                            false
                        };
                        let runner_active = is_runner_fallback_fresh(
                            last_runner_c.load(Ordering::Acquire),
                            now_ms(),
                            DEFAULT_RUNNER_FALLBACK_FRESH_MS,
                        );
                        let latest_diag = diag_c.lock().await.clone().unwrap_or_default();
                        match retry_state.on_capture_exit_with_fallback(
                            still_alive,
                            usb_ok,
                            runner_active,
                            DEFAULT_COREMEDIA_RECOVERY_INTERVAL,
                        ) {
                            CaptureStreamAction::RetryFast { attempt, backoff } => {
                                warn!(
                                    udid = %udid_c,
                                    attempt,
                                    backoff_ms = backoff.as_millis() as u64,
                                    diag = %latest_diag,
                                    "mgo-ios-capture transient exit/EOF with USB connected; retrying"
                                );
                                if sleep_or_shutdown(backoff, &mut shutdown_rx_c).await {
                                    break;
                                }
                            }
                            CaptureStreamAction::HoldForPeriodicRecovery { interval } => {
                                fallback_mode_c.store(true, Ordering::Release);
                                warn!(
                                    udid = %udid_c,
                                    interval_s = interval.as_secs(),
                                    diag = %latest_diag,
                                    "CoreMediaIO capture unavailable; keeping live XCUITest runner PNG fallback active and retrying periodically"
                                );
                                if sleep_or_shutdown(interval, &mut shutdown_rx_c).await {
                                    break;
                                }
                            }
                            CaptureStreamAction::GiveUp(reason) => {
                                fallback_mode_c.store(true, Ordering::Release);
                                if reason == CaptureGiveUpReason::DeviceDisconnectedFromUsb
                                    && Self::runner_url_override().is_none()
                                {
                                    pool_c.invalidate_device(&udid_c);
                                }
                                warn!(
                                    udid = %udid_c,
                                    ?reason,
                                    diag = %latest_diag,
                                    "mgo-ios-capture recovery stopped"
                                );
                                // If runner fallback has never delivered a live frame, mark dead
                                // immediately so startup / reconnect never hangs waiting on Task 2.
                                if !runner_active && last_runner_c.load(Ordering::Acquire) == 0 {
                                    mark_stream_dead(&alive_c, &shutdown_tx_c);
                                }
                                break;
                            }
                        }
                    }
                    // Generation-checked removal only when the stream is actually dead.
                    if !alive_c.load(Ordering::Acquire) || *shutdown_rx_c.borrow() {
                        let _ = remove_stream_if_matching_id(&streams_c, &udid_c, stream_id).await;
                    }
                }));
            }

            // Task 2: Instant XCUITest runner PNG warm-up (~250ms first frame) and automatic
            // graceful fallback whenever CoreMediaIO H.264 is warming up, unavailable, or blocked.
            {
                let http_c = self.http_client.clone();
                let pool_c = self.runner_pool.clone();
                let tx_c = tx.clone();
                let dims_tx_c = dims_tx.clone();
                let kf_c = Arc::clone(&cached_keyframe);
                let alive_c = Arc::clone(&alive);
                let shutdown_tx_c = Arc::clone(&shutdown_tx);
                let mut shutdown_rx_c = shutdown_rx.clone();
                let last_h264_c = Arc::clone(&last_h264_ms);
                let last_runner_c = Arc::clone(&last_runner_frame_ms);
                let fallback_mode_c = Arc::clone(&coremedia_fallback_mode);
                let active_producers_c = Arc::clone(&active_producers);
                let streams_c = Arc::clone(&self.streams);
                let seq_c = Arc::clone(&seq_counter);
                let lat_c = Arc::clone(&latency);
                let udid_c = udid.clone();

                tasks.push(tokio::spawn(async move {
                    let _producer_guard = ProducerExitGuard {
                        active_producers: active_producers_c,
                        alive: Arc::clone(&alive_c),
                        shutdown_tx: Arc::clone(&shutdown_tx_c),
                    };
                    let mut consecutive_runner_failures: u32 = 0;
                    while alive_c.load(Ordering::Acquire) && !*shutdown_rx_c.borrow() {
                        let last_h264 = last_h264_c.load(Ordering::Acquire);
                        if last_h264 > 0 && now_ms().saturating_sub(last_h264) < 2_500 {
                            // Live 60fps CoreMediaIO H.264 is healthy; stay idle with zero overhead.
                            consecutive_runner_failures = 0;
                            if sleep_or_shutdown(Duration::from_millis(400), &mut shutdown_rx_c)
                                .await
                            {
                                break;
                            }
                            continue;
                        }
                        match Self::runner_screenshot_png(
                            &http_c,
                            &pool_c,
                            &udid_c,
                            Duration::from_secs(3),
                        )
                        .await
                        {
                            Ok((w, h, png, elapsed_ms)) => {
                                consecutive_runner_failures = 0;
                                // Skip broadcasting PNG if H.264 came online while /screenshot was in flight.
                                let recent_h264 = last_h264_c.load(Ordering::Acquire);
                                if recent_h264 > 0 && now_ms().saturating_sub(recent_h264) < 2_500 {
                                    continue;
                                }
                                let frame_ts = now_ms();
                                last_runner_c.store(frame_ts, Ordering::Release);
                                lat_c.lock().await.record(elapsed_ms);
                                let seq = seq_c.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                let pkt = FramePacket {
                                    seq,
                                    timestamp_ms: frame_ts,
                                    codec: VideoCodecKind::Png,
                                    is_config: false,
                                    is_keyframe: true,
                                    width: w,
                                    height: h,
                                    payload: Bytes::from(png),
                                };
                                *kf_c.write().await = Some(pkt.clone());
                                let _ = tx_c.send(pkt);
                                let _ = dims_tx_c.send((w, h));
                                if sleep_or_shutdown(Duration::from_millis(120), &mut shutdown_rx_c)
                                    .await
                                {
                                    break;
                                }
                            }
                            Err(err) => {
                                consecutive_runner_failures =
                                    consecutive_runner_failures.saturating_add(1);
                                if fallback_mode_c.load(Ordering::Acquire)
                                    && (last_runner_c.load(Ordering::Acquire) == 0
                                        || consecutive_runner_failures
                                            >= DEFAULT_RUNNER_MAX_CONSECUTIVE_FAILURES)
                                {
                                    warn!(
                                        udid = %udid_c,
                                        failures = consecutive_runner_failures,
                                        error = %err,
                                        "iOS XCUITest runner PNG fallback unavailable while CoreMediaIO inactive; stopping stream"
                                    );
                                    mark_stream_dead(&alive_c, &shutdown_tx_c);
                                    break;
                                }
                                if sleep_or_shutdown(Duration::from_millis(600), &mut shutdown_rx_c)
                                    .await
                                {
                                    break;
                                }
                            }
                        }
                    }
                    if !alive_c.load(Ordering::Acquire) || *shutdown_rx_c.borrow() {
                        let _ = remove_stream_if_matching_id(&streams_c, &udid_c, stream_id).await;
                    }
                }));
            }

            // Construct `state` BEFORE awaiting startup frames so dropping/cancelling
            // `start_stream` mid-startup runs `IosStreamState::drop` immediately (signaling
            // `shutdown_tx`, aborting both tasks, and killing any spawned capture helper).
            let mut startup_dims_rx = dims_rx.clone();
            let mut startup_shutdown_rx = shutdown_rx;
            let state = Arc::new(IosStreamState {
                stream_id,
                dims_rx,
                tx,
                cached_config,
                cached_keyframe,
                snap_rx,
                alive,
                shutdown_tx,
                last_h264_ms,
                stdin: stdin_slot,
                latency,
                child: child_slot,
                tasks,
            });

            // Wait for the first non-black frame (typically ~250ms from runner PNG warm-up
            // or ~2.5s H.264 IDR from CoreMediaIO; bounded at 12s to exceed helper 4.5s+5.0s watchdogs).
            let got_first = tokio::select! {
                res = timeout(
                    Duration::from_secs(12),
                    startup_dims_rx.wait_for(|&(w, h)| w > 0 && h > 0),
                ) => matches!(res, Ok(Ok(_))),
                _ = async {
                    loop {
                        if *startup_shutdown_rx.borrow() {
                            break;
                        }
                        if startup_shutdown_rx.changed().await.is_err() {
                            break;
                        }
                    }
                } => false,
            };

            let (w, h) = state.dimensions();
            let rx = state.tx.subscribe();
            let init_cfg = state.cached_config.read().await.clone();
            let init_kf = state.cached_keyframe.read().await.clone();
            let codec = if state.last_h264_ms.load(Ordering::Acquire) > 0 || init_cfg.is_some() {
                VideoCodecKind::H264
            } else {
                VideoCodecKind::Png
            };

            if !got_first || w == 0 || h == 0 || !state.is_alive() {
                state.shutdown().await;
                let diag = last_capture_diag.lock().await.clone();
                let conflicts = Self::detect_capture_conflict_apps().await;
                let conflict_hint = if conflicts.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Detected conflicting app(s) running: {} (quit them to release CoreMediaIO USB capture).",
                        conflicts.join(", ")
                    )
                };
                let err_msg = match diag {
                    Some(reason) => {
                        format!(
                            "live iOS video stream unavailable for {device_id}: {reason}{conflict_hint}"
                        )
                    }
                    None => format!(
                        "timed out waiting for live iOS video frame from {device_id} (CoreMediaIO USB capture produced 0 frames and XCUITest runner /screenshot unavailable){conflict_hint}"
                    ),
                };
                warn!(device_id = %device_id, error = %err_msg, "iOS start_stream failed");
                return Err(BackendError::Unavailable(err_msg));
            }

            self.streams.write().await.insert(udid, state);
            Ok(StreamHandle {
                rx,
                width: w,
                height: h,
                codec,
                initial_config: init_cfg,
                initial_keyframe: init_kf,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(BackendError::Unavailable(format!(
                "iOS USB live video stream for {device_id} is only available on macOS hosts"
            )))
        }
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let udid = Self::parse_udid(device_id);
            // Invalidate and prune ONLY this UDID's pool, health cache, and drag state.
            self.runner_pool.invalidate_device(udid);
            self.clear_pointer_start(udid);
            #[cfg(target_os = "macos")]
            {
                // Release the global streams write lock BEFORE awaiting `st.shutdown().await`
                // so stopping iPhone #2 NEVER blocks iPhones #1, #3, #4, #5!
                let removed = { self.streams.write().await.remove(udid) };
                if let Some(st) = removed {
                    st.shutdown().await;
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = device_id;
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        #[cfg(target_os = "macos")]
        {
            let streams: Vec<_> = { self.streams.write().await.drain().collect() };
            let count = streams.len();
            for (udid, st) in streams {
                self.runner_pool.invalidate_device(&udid);
                self.clear_pointer_start(&udid);
                st.shutdown().await;
            }
            let _ = self.runner_supervisor.stop_all().await;
            count
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        self.fresh_rgba_after(device_id, 0).await
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        #[cfg(target_os = "macos")]
        {
            let udid = Self::parse_udid(device_id);
            if min_timestamp_ms > 0 {
                let now = now_ms();
                if now < min_timestamp_ms {
                    sleep(Duration::from_millis((min_timestamp_ms - now).min(500))).await;
                }
            }

            // Priority 1: Live CoreMediaIO stream instant PNG snapshot via stdin "SNAP\n"
            // Only query CoreMediaIO SNAP when H.264 capture is actively delivering frames;
            // otherwise skip straight to runner /screenshot (~240ms) with zero stall.
            if let Some(state) = get_live_stream_or_prune(&self.streams, udid).await
                && state.is_h264_active()
            {
                let target_ts = min_timestamp_ms.max(now_ms());
                let mut snap_rx = state.snap_rx.clone();
                let _ = snap_rx.borrow_and_update();
                let sent = {
                    let mut guard = state.stdin.lock().await;
                    if let Some(stdin) = guard.as_mut() {
                        stdin.write_all(b"SNAP\n").await.is_ok()
                    } else {
                        false
                    }
                };
                if sent {
                    let wait = timeout(
                        Duration::from_secs(2),
                        snap_rx.wait_for(|opt| {
                            opt.as_ref()
                                .is_some_and(|f| f.captured_at_ms >= target_ts.saturating_sub(50))
                        }),
                    )
                    .await;
                    if let Ok(Ok(guard)) = wait
                        && let Some(frame) = guard.clone()
                        && (min_timestamp_ms == 0 || frame.captured_at_ms >= min_timestamp_ms)
                    {
                        return Ok(frame);
                    }
                }
            }

            // Priority 2: XCUITest runner /screenshot over usbmuxd (fast, ~250ms)
            if let Ok(frame) = self.runner_screenshot_rgba(udid).await {
                return Ok(frame);
            }

            // Priority 3: One-shot CoreMediaIO USB capture helper (--once-png)
            self.capture_once_png(udid).await
        }
        #[cfg(target_os = "windows")]
        {
            let udid = Self::parse_udid(device_id);
            if min_timestamp_ms > 0 {
                let now = now_ms();
                if now < min_timestamp_ms {
                    sleep(Duration::from_millis((min_timestamp_ms - now).min(500))).await;
                }
            }
            self.runner_screenshot_rgba(udid).await
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = min_timestamp_ms;
            Err(BackendError::Unavailable(format!(
                "iOS screenshot capture for {device_id} is unavailable on this host"
            )))
        }
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let udid = Self::parse_udid(device_id);
            let (status, body) = self
                .runner_http_request(udid, "GET", "/tree", None, Duration::from_secs(5))
                .await?;
            self.runner_pool
                .handle_http_status(udid, "/tree", status, &body)?;
            let resp: RunnerTreeResponse = serde_json::from_slice(&body)
                .map_err(|e| BackendError::Internal(format!("invalid /tree JSON: {e}")))?;
            Ok(resp.nodes)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Err(BackendError::Unavailable(format!(
                "iOS UI tree for {device_id} fails closed on this host"
            )))
        }
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let udid = Self::parse_udid(device_id);
            match event {
                HumanInputEvent::PointerDown { x, y } => {
                    // Fail closed if the XCUITest runner is not attached, while skipping redundant
                    // /health round-trips on hot pointer events when the runner responded recently.
                    self.ensure_runner_ready_fast(device_id, udid).await?;
                    self.pointer_starts
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(
                            udid.to_string(),
                            PointerDragStart {
                                x: *x,
                                y: *y,
                                started_at: std::time::Instant::now(),
                            },
                        );
                    Ok(())
                }
                HumanInputEvent::PointerMove { .. } => Ok(()),
                HumanInputEvent::PointerUp { x, y } => {
                    let start = self
                        .pointer_starts
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(udid);
                    let (start_tuple, elapsed_ms) = match start {
                        Some(st) => (
                            Some((st.x, st.y, 0u64)),
                            st.started_at.elapsed().as_millis() as u64,
                        ),
                        None => (None, 0u64),
                    };
                    let (fw, fh) = self.frame_dimensions_for_input(udid).await;
                    let (path, payload) =
                        match classify_ios_pointer_gesture(start_tuple, *x, *y, elapsed_ms) {
                            IosPointerGesture::Swipe {
                                x1,
                                y1,
                                x2,
                                y2,
                                duration_ms,
                            } => (
                                "/swipe",
                                serde_json::json!({
                                    "x1": x1,
                                    "y1": y1,
                                    "x2": x2,
                                    "y2": y2,
                                    "duration_ms": duration_ms,
                                    "interactive": true,
                                    "frame_width": (fw > 0).then_some(fw),
                                    "frame_height": (fh > 0).then_some(fh),
                                }),
                            ),
                            IosPointerGesture::Tap { x: tx, y: ty } => (
                                "/tap",
                                serde_json::json!({
                                    "x": tx,
                                    "y": ty,
                                    "frame_width": (fw > 0).then_some(fw),
                                    "frame_height": (fh > 0).then_some(fh),
                                }),
                            ),
                        };
                    let body = serde_json::to_vec(&payload)
                        .map_err(|e| BackendError::Internal(e.to_string()))?;
                    let (status, resp_body) = self
                        .runner_http_request(
                            udid,
                            "POST",
                            path,
                            Some(&body),
                            Duration::from_secs(5),
                        )
                        .await?;
                    self.runner_pool
                        .handle_http_status(udid, path, status, &resp_body)?;
                    Ok(())
                }
                HumanInputEvent::KeyPress { key } => {
                    let normalized = normalize_ios_key_name(key);
                    let body = serde_json::to_vec(&serde_json::json!({ "key": normalized }))
                        .map_err(|e| BackendError::Internal(e.to_string()))?;
                    let res = self
                        .runner_http_request(
                            udid,
                            "POST",
                            "/key",
                            Some(&body),
                            Duration::from_secs(5),
                        )
                        .await;
                    let (status, resp_body) = match res {
                        Ok(ok) => ok,
                        Err(err) => {
                            #[cfg(target_os = "macos")]
                            if Self::runner_url_override().is_none()
                                && Self::is_usb_device_connected(udid).await
                            {
                                self.runner_supervisor.ensure_started(
                                    udid,
                                    Self::runner_port(),
                                    self.runner_pool.clone(),
                                );
                            }
                            return Err(err);
                        }
                    };
                    self.runner_pool
                        .handle_http_status(udid, "/key", status, &resp_body)?;
                    Ok(())
                }
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = event;
            Err(BackendError::Unavailable(format!(
                "iOS input injection for {device_id} is fail-closed on this host"
            )))
        }
    }

    async fn inject_human_text(&self, device_id: &str, text: &str) -> Result<(), BackendError> {
        if text.is_empty() {
            return Err(BackendError::InvalidInput("text must not be empty".into()));
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let udid = Self::parse_udid(device_id);
            // Fast path: reuse `is_recently_ready(udid, 15_000)` to skip blocking `GET /health`
            // round-trips before every keystroke while still failing closed when runner is offline.
            self.ensure_runner_ready_fast(device_id, udid).await?;
            let body = serde_json::to_vec(&serde_json::json!({ "text": text }))
                .map_err(|e| BackendError::Internal(e.to_string()))?;
            let res = self
                .runner_http_request(udid, "POST", "/text", Some(&body), Duration::from_secs(6))
                .await;
            let (status, resp_body) = match res {
                Ok(ok) => ok,
                Err(err) => {
                    #[cfg(target_os = "macos")]
                    if Self::runner_url_override().is_none()
                        && Self::is_usb_device_connected(udid).await
                    {
                        self.runner_supervisor.ensure_started(
                            udid,
                            Self::runner_port(),
                            self.runner_pool.clone(),
                        );
                    }
                    return Err(err);
                }
            };
            self.runner_pool
                .handle_http_status(udid, "/text", status, &resp_body)?;
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = text;
            Err(BackendError::Unavailable(format!(
                "iOS text injection for {device_id} is fail-closed on this host"
            )))
        }
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let udid = Self::parse_udid(device_id);
            if self
                .probe_runner_health(udid, Duration::from_millis(800))
                .await
                .is_none()
            {
                return Err(BackendError::Unavailable(format!(
                    "iOS control action for {device_id} fails closed: Apple XCUITest runner not connected. {IOS_RUNNER_REMEDIATION_HINT}"
                )));
            }
            if simulate_unknown {
                return Ok(ActionExecResult::unknown(
                    "simulated_unknown_outcome_for_ios_runner",
                ));
            }

            let (fw, fh) = self.frame_dimensions_for_input(udid).await;
            let (path, payload, detail) = match action {
                Action::Tap { x, y } => (
                    "/tap",
                    serde_json::json!({
                        "x": x,
                        "y": y,
                        "frame_width": (fw > 0).then_some(fw),
                        "frame_height": (fh > 0).then_some(fh),
                    }),
                    format!("xcuitest_tap({x},{y})"),
                ),
                Action::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms,
                } => (
                    "/swipe",
                    serde_json::json!({
                        "x1": x1,
                        "y1": y1,
                        "x2": x2,
                        "y2": y2,
                        "duration_ms": duration_ms,
                        "frame_width": (fw > 0).then_some(fw),
                        "frame_height": (fh > 0).then_some(fh),
                    }),
                    format!("xcuitest_swipe({x1},{y1}->{x2},{y2})"),
                ),
                Action::Home => (
                    "/key",
                    serde_json::json!({ "key": "home" }),
                    "xcuitest_key(home)".to_string(),
                ),
                Action::Back => (
                    "/key",
                    serde_json::json!({ "key": "back" }),
                    "xcuitest_key(back)".to_string(),
                ),
                Action::Key { key } => {
                    let normalized = normalize_ios_key_name(key);
                    (
                        "/key",
                        serde_json::json!({ "key": normalized }),
                        format!("xcuitest_key({normalized})"),
                    )
                }
                Action::Text { text } => (
                    "/text",
                    serde_json::json!({ "text": text }),
                    "xcuitest_text(redacted)".to_string(),
                ),
                Action::LaunchApp { app_id } => {
                    if !validate_app_id(app_id) {
                        return Err(BackendError::InvalidInput(format!(
                            "invalid iOS bundle_id: {app_id}"
                        )));
                    }
                    (
                        "/launch",
                        serde_json::json!({ "bundle_id": app_id }),
                        format!("xcuitest_launch({app_id})"),
                    )
                }
            };

            let body =
                serde_json::to_vec(&payload).map_err(|e| BackendError::Internal(e.to_string()))?;
            let (status, resp_body) = self
                .runner_http_request(udid, "POST", path, Some(&body), Duration::from_secs(8))
                .await?;
            self.runner_pool
                .handle_http_status(udid, path, status, &resp_body)?;
            Ok(ActionExecResult::ok(detail))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (action, simulate_unknown);
            Err(BackendError::Unavailable(format!(
                "iOS control action for {device_id} is fail-closed on this host"
            )))
        }
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        #[cfg(target_os = "macos")]
        {
            let udid = Self::parse_udid(device_id);
            let state = { self.streams.read().await.get(udid).cloned() };
            if let Some(st) = state {
                return st.latency.lock().await.stats();
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = device_id;
        LatencyStats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xcdevice_parser_filters_physical_ios_and_marks_fail_closed() {
        let json = r#"[
            {"identifier":"SIM-1","name":"iPhone 16","platform":"com.apple.platform.iphonesimulator","available":true,"simulator":true},
            {"identifier":"00008130-ABCD","name":"Owner iPhone","platform":"com.apple.platform.iphoneos","available":true,"simulator":false}
        ]"#;
        let devs = IosBackend::parse_xcdevice_json(json, "node-mac");
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].id, "ios:00008130-ABCD");
        assert_eq!(devs[0].state, ConnectionState::Unavailable);
        assert!(!devs[0].capabilities.touch);
        assert!(!devs[0].capabilities.video_stream);
    }

    #[test]
    fn descriptor_advertises_honest_dynamic_capabilities() {
        // Video only (no XCUITest runner): live_video true, control fail-closed
        let video_only =
            build_ios_device_descriptor("UDID-1", "Test iPhone", "node-mac", true, true, None);
        assert_eq!(video_only.state, ConnectionState::Ready);
        assert!(video_only.capabilities.video_stream);
        assert!(video_only.capabilities.screenshot_rgba);
        assert!(!video_only.capabilities.touch);
        assert!(!video_only.capabilities.launch_app);
        assert!(!video_only.capabilities.ui_tree);

        // Video + XCUITest runner connected: full capabilities + true pixel dimensions
        let health = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: Some(RunnerDimensions {
                width: 390,
                height: 844,
            }),
            screen_pixels: Some(RunnerDimensions {
                width: 1170,
                height: 2532,
            }),
            scale: Some(3.0),
            product_type: None,
            display_corner_radius_px: None,
            display_corner_radius_pt: None,
        };
        let full = build_ios_device_descriptor(
            "UDID-1",
            "Test iPhone",
            "node-mac",
            true,
            true,
            Some(&health),
        );
        assert_eq!(full.state, ConnectionState::Ready);
        assert_eq!(full.width, 1170);
        assert_eq!(full.height, 2532);
        assert!(full.capabilities.video_stream);
        assert!(full.capabilities.touch);
        assert!(full.capabilities.ui_tree);
        assert!(full.capabilities.launch_app);
    }

    #[test]
    fn usbmux_xml_parsers_extract_usb_device_id_and_result() {
        let list_xml = r#"
        <plist version="1.0"><dict><key>DeviceList</key><array>
          <dict>
            <key>DeviceID</key><integer>26</integer>
            <key>Properties</key><dict>
              <key>ConnectionType</key><string>Network</string>
              <key>DeviceID</key><integer>26</integer>
              <key>SerialNumber</key><string>00008101-000D0D9622B9003A</string>
            </dict>
          </dict>
          <dict>
            <key>DeviceID</key><integer>32</integer>
            <key>Properties</key><dict>
              <key>ConnectionSpeed</key><integer>480000000</integer>
              <key>ConnectionType</key><string>USB</string>
              <key>DeviceID</key><integer>32</integer>
              <key>SerialNumber</key><string>00008101-000D0D9622B9003A</string>
            </dict>
          </dict>
        </array></dict></plist>"#;
        assert_eq!(
            parse_usbmux_device_id(list_xml, "00008101-000D0D9622B9003A"),
            Some(32)
        );
        assert_eq!(
            parse_usbmux_device_id(list_xml, "00008101000d0d9622b9003a"),
            Some(32)
        );
        assert_eq!(parse_usbmux_device_id(list_xml, "UNKNOWN"), None);

        let res_xml = "<plist><dict><key>MessageType</key><string>Result</string><key>Number</key><integer>0</integer></dict></plist>";
        assert_eq!(parse_usbmux_result_code(res_xml), Some(0));
    }

    #[test]
    fn capture_header_and_http_response_parse_cleanly() {
        let mut buf = [0u8; 21];
        buf[0] = 2;
        buf[1..5].copy_from_slice(&1170u32.to_be_bytes());
        buf[5..9].copy_from_slice(&2532u32.to_be_bytes());
        buf[9..17].copy_from_slice(&1_733_846_000_123u64.to_be_bytes());
        buf[17..21].copy_from_slice(&4096u32.to_be_bytes());
        let hdr = parse_capture_header(&buf);
        assert_eq!(hdr.kind, 2);
        assert_eq!(hdr.width, 1170);
        assert_eq!(hdr.height, 2532);
        assert_eq!(hdr.timestamp_ms, 1_733_846_000_123);
        assert_eq!(hdr.payload_len, 4096);

        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        let (code, body) = parse_http_response(raw).unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"{\"ok\":true}");
    }

    #[test]
    fn http_response_rejects_invalid_and_oversized_content_length() {
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: -5\r\n\r\n").is_err(),
            "negative Content-Length must be rejected"
        );
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: abc\r\n\r\n").is_err(),
            "non-numeric Content-Length must be rejected"
        );
        assert!(
            parse_http_response(
                b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\n"
            )
            .is_err(),
            "overflowing Content-Length must be rejected"
        );
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n").is_err(),
            "Content-Length above MAX_RUNNER_RESPONSE_BYTES must be rejected"
        );
        assert!(
            parse_http_response(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\ntest"
            )
            .is_err(),
            "conflicting duplicate Content-Length headers must be rejected"
        );
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\nshort").is_err(),
            "truncated body shorter than Content-Length must be rejected"
        );
    }

    #[tokio::test]
    async fn bounded_http_reader_enforces_max_response_bytes() {
        let ok_raw = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npong";
        let mut cur = std::io::Cursor::new(&ok_raw[..]);
        let (code, body) = read_bounded_http_response(&mut cur, 128).await.unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"pong");

        let mut oversized = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        oversized.extend(vec![b'x'; 256]);
        let mut cur_big = std::io::Cursor::new(&oversized[..]);
        let err = read_bounded_http_response(&mut cur_big, 128)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("exceeded 128-byte limit"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn dead_stream_slot_is_pruned_and_generation_guarded() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FakeSlot {
            id: u64,
            alive: AtomicBool,
        }
        impl LiveStreamSlot for FakeSlot {
            fn stream_id(&self) -> u64 {
                self.id
            }
            fn is_alive(&self) -> bool {
                self.alive.load(Ordering::Acquire)
            }
        }

        let streams: RwLock<HashMap<String, Arc<FakeSlot>>> = RwLock::new(HashMap::new());
        let slot1 = Arc::new(FakeSlot {
            id: 1,
            alive: AtomicBool::new(true),
        });
        streams
            .write()
            .await
            .insert("UDID-A".to_string(), Arc::clone(&slot1));

        // Live stream is returned
        assert_eq!(
            get_live_stream_or_prune(&streams, "UDID-A")
                .await
                .unwrap()
                .stream_id(),
            1
        );

        // Once stream exits, lookup automatically prunes the zombie entry
        slot1.alive.store(false, Ordering::Release);
        assert!(get_live_stream_or_prune(&streams, "UDID-A").await.is_none());
        assert!(!streams.read().await.contains_key("UDID-A"));

        // Reconnected stream #2 must NOT be removed by late cleanup of stream #1
        let slot2 = Arc::new(FakeSlot {
            id: 2,
            alive: AtomicBool::new(true),
        });
        streams.write().await.insert("UDID-A".to_string(), slot2);
        assert!(!remove_stream_if_matching_id(&streams, "UDID-A", 1).await);
        assert!(streams.read().await.contains_key("UDID-A"));
        assert!(remove_stream_if_matching_id(&streams, "UDID-A", 2).await);
        assert!(!streams.read().await.contains_key("UDID-A"));
    }

    #[tokio::test]
    async fn keepalive_http_reader_handles_back_to_back_responses_and_close() {
        let stream_bytes = concat!(
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\n{\"ok\":true}",
            "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n{\"action\":\"ok\"}"
        )
        .as_bytes();
        let mut cur = std::io::Cursor::new(stream_bytes);
        let mut leftover = Vec::new();

        let (c1, b1, closed1) = read_bounded_keepalive_http_response(&mut cur, &mut leftover, 1024)
            .await
            .unwrap();
        assert_eq!(c1, 200);
        assert_eq!(b1, b"{\"ok\":true}");
        assert!(!closed1);

        let (c2, b2, closed2) = read_bounded_keepalive_http_response(&mut cur, &mut leftover, 1024)
            .await
            .unwrap();
        assert_eq!(c2, 200);
        assert_eq!(b2, b"{\"action\":\"ok\"}");
        assert!(closed2);
        assert!(leftover.is_empty());
    }

    #[test]
    fn png_ihdr_dimension_parser_validates_signature_and_bounds() {
        let mut fake_png = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&1170u32.to_be_bytes());
        fake_png.extend_from_slice(&2532u32.to_be_bytes());
        assert_eq!(parse_png_dimensions(&fake_png), Some((1170, 2532)));
        assert_eq!(parse_png_dimensions(&fake_png[..12]), None);
        assert_eq!(parse_png_dimensions(b"not a png file at all 123456"), None);
    }

    #[tokio::test]
    async fn usbmux_tcp_transport_lists_and_connects_cleanly_over_loopback() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let server = tokio::spawn(async move {
            // Serve 1: ListDevices (called by usbmux_list_devices_tcp)
            // Serve 2: ListDevices + Connect (called by usbmux_connect_tcp)
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut hdr = [0u8; 16];
                sock.read_exact(&mut hdr).await.unwrap();
                let len = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
                let tag = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
                let mut req_body = vec![0u8; len - 16];
                sock.read_exact(&mut req_body).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_body);

                let (resp_xml, is_connect) = if req_str.contains("<string>ListDevices</string>") {
                    (
                        concat!(
                            "<plist version=\"1.0\"><dict><key>DeviceList</key><array>",
                            "<dict><key>DeviceID</key><integer>7</integer><key>Properties</key><dict>",
                            "<key>ConnectionType</key><string>USB</string>",
                            "<key>DeviceID</key><integer>7</integer>",
                            "<key>SerialNumber</key><string>00008101-WIN-TEST</string>",
                            "</dict></dict></array></dict></plist>"
                        )
                        .to_string(),
                        false,
                    )
                } else {
                    (
                        "<plist><dict><key>MessageType</key><string>Result</string><key>Number</key><integer>0</integer></dict></plist>".to_string(),
                        true,
                    )
                };

                let resp_len = (16 + resp_xml.len()) as u32;
                let mut out = Vec::with_capacity(resp_len as usize);
                out.extend_from_slice(&resp_len.to_le_bytes());
                out.extend_from_slice(&1u32.to_le_bytes());
                out.extend_from_slice(&8u32.to_le_bytes());
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(resp_xml.as_bytes());
                sock.write_all(&out).await.unwrap();

                if is_connect {
                    // After Connect succeeds, stream tunnels directly to the iOS runner HTTP server.
                    let mut req_buf = [0u8; 512];
                    let n = sock.read(&mut req_buf).await.unwrap();
                    assert!(String::from_utf8_lossy(&req_buf[..n]).starts_with("GET /health"));
                    let http = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
                    sock.write_all(http).await.unwrap();
                }
            }
        });

        let devices = usbmux_list_devices_tcp(&addr).await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, 7);
        assert_eq!(devices[0].serial_number, "00008101-WIN-TEST");

        let mut tunneled = usbmux_connect_tcp(&addr, "00008101-WIN-TEST", DEFAULT_IOS_RUNNER_PORT)
            .await
            .unwrap();
        tunneled
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let (status, body) = read_bounded_http_response(&mut tunneled, 1024)
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"{\"ok\":true}");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn usbmux_tcp_rejects_non_loopback_addresses_fail_closed() {
        // Loopback IPv4 & IPv6 succeed
        assert!(parse_loopback_usbmuxd_addr("127.0.0.1:27015").is_ok());
        assert!(parse_loopback_usbmuxd_addr("[::1]:27015").is_ok());
        assert!(resolve_windows_usbmuxd_addr(None).is_ok());
        assert!(resolve_windows_usbmuxd_addr(Some("127.0.0.1:27015")).is_ok());
        assert!(resolve_windows_usbmuxd_addr(Some("[::1]:27015")).is_ok());

        // Remote IPs, wildcard binds, zero port, and hostnames MUST fail closed
        for bad in [
            "192.168.1.50:27015",
            "10.0.0.1:27015",
            "8.8.8.8:27015",
            "0.0.0.0:27015",
            "[::]:27015",
            "[2001:db8::1]:27015",
            "localhost:27015",
            "evil.example.com:27015",
            "127.0.0.1:0",
            "not-an-addr",
        ] {
            assert!(
                matches!(
                    parse_loopback_usbmuxd_addr(bad),
                    Err(BackendError::InvalidInput(_))
                ),
                "expected non-loopback/invalid address to fail closed: {bad}"
            );
            assert!(
                matches!(
                    resolve_windows_usbmuxd_addr(Some(bad)),
                    Err(BackendError::InvalidInput(_))
                ),
                "expected MGO_USBMUXD_ADDR override to fail closed: {bad}"
            );
        }

        // Async TCP helpers reject non-loopback immediately without connecting
        assert!(matches!(
            usbmux_list_devices_tcp("192.168.1.50:27015").await,
            Err(BackendError::InvalidInput(_))
        ));
        assert!(matches!(
            usbmux_connect_tcp("192.168.1.50:27015", "UDID-1", DEFAULT_IOS_RUNNER_PORT).await,
            Err(BackendError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn usbmux_tcp_times_out_promptly_on_stalled_local_listener() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        // Accept connections and hold sockets open without replying to simulate a stalled listener.
        let _stall_server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });

        let t0 = std::time::Instant::now();
        let list_err = usbmux_list_devices_tcp_with_timeout(&addr, Duration::from_millis(150))
            .await
            .unwrap_err();
        assert!(
            matches!(list_err, BackendError::Unavailable(_))
                && list_err.to_string().contains("timed out"),
            "expected timeout error from stalled ListDevices, got: {list_err}"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "ListDevices timeout took too long: {:?}",
            t0.elapsed()
        );

        let t1 = std::time::Instant::now();
        let conn_err = usbmux_connect_tcp_with_timeout(
            &addr,
            "00008101-STALLED",
            DEFAULT_IOS_RUNNER_PORT,
            Duration::from_millis(150),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(conn_err, BackendError::Unavailable(_))
                && conn_err.to_string().contains("timed out"),
            "expected timeout error from stalled Connect, got: {conn_err}"
        );
        assert!(
            t1.elapsed() < Duration::from_secs(2),
            "Connect timeout took too long: {:?}",
            t1.elapsed()
        );
    }

    #[tokio::test]
    async fn pooled_keepalive_discards_stale_closed_socket_before_post_without_double_exec() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let post_count = Arc::new(AtomicUsize::new(0));
        let post_count_srv = Arc::clone(&post_count);

        let server = tokio::spawn(async move {
            // Conn 1: serve GET /health (keep-alive), then close server-side right away to make
            // the client's pooled socket stale before the next POST.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf).await.unwrap();
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\n{\"ok\":true}",
            )
            .await
            .unwrap();
            drop(s1);

            // Conn 2: receives the POST exactly once.
            let (mut s2, _) = listener.accept().await.unwrap();
            let n = s2.read(&mut buf).await.unwrap();
            assert!(
                std::str::from_utf8(&buf[..n])
                    .unwrap()
                    .starts_with("POST /swipe")
            );
            post_count_srv.fetch_add(1, Ordering::SeqCst);
            s2.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\n{\"ok\":true}",
            )
            .await
            .unwrap();
        });

        let slot = tokio::sync::Mutex::new(None);
        let get_req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
        let (code, body) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            || async {
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            },
        )
        .await
        .unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"{\"ok\":true}");

        // Wait briefly for peer FIN to arrive so try_read detects stale EOF before POST write.
        tokio::time::sleep(Duration::from_millis(30)).await;

        let post_req = b"POST /swipe HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n{}";
        let (code2, _) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "POST",
            post_req,
            Duration::from_secs(45),
            || async {
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            },
        )
        .await
        .unwrap();
        assert_eq!(code2, 200);
        assert_eq!(post_count.load(Ordering::SeqCst), 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pooled_keepalive_never_retries_post_after_write_when_peer_drops() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connects = Arc::new(AtomicUsize::new(0));
        let post_received = Arc::new(AtomicUsize::new(0));
        let post_received_srv = Arc::clone(&post_received);

        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf).await.unwrap();
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\n{\"ok\":true}",
            )
            .await
            .unwrap();

            // Receive POST on reused socket, then drop BEFORE responding.
            let n = s1.read(&mut buf).await.unwrap();
            if n > 0 {
                post_received_srv.fetch_add(1, Ordering::SeqCst);
            }
            drop(s1);
        });

        let slot = tokio::sync::Mutex::new(None);
        let get_req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";
        let _ = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            || {
                let c = Arc::clone(&connects);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    TcpStream::connect(addr)
                        .await
                        .map_err(|e| BackendError::Unavailable(e.to_string()))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        let post_req = b"POST /tap HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n{}";
        let err = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "POST",
            post_req,
            Duration::from_secs(45),
            || {
                let c = Arc::clone(&connects);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    TcpStream::connect(addr)
                        .await
                        .map_err(|e| BackendError::Unavailable(e.to_string()))
                }
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackendError::Unavailable(_)));
        // Must NOT have opened a second connection or retried the POST.
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        assert_eq!(post_received.load(Ordering::SeqCst), 1);
        assert!(slot.lock().await.is_none());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pooled_keepalive_retries_get_once_on_unavailable_and_never_retries_internal() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connects = Arc::new(AtomicUsize::new(0));

        let server = tokio::spawn(async move {
            // Conn 1: serve first GET, then drop on second GET after reading it -> GET should retry once.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf).await.unwrap();
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok",
            )
            .await
            .unwrap();
            let _ = s1.read(&mut buf).await.unwrap();
            drop(s1);

            // Conn 2: serve retried GET cleanly, then on third GET return invalid Content-Length (Internal).
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            s2.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nretry",
            )
            .await
            .unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: -99\r\n\r\n")
                .await
                .unwrap();
        });

        let slot = tokio::sync::Mutex::new(None);
        let get_req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";

        let make_conn = || {
            let c = Arc::clone(&connects);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            }
        };

        let (_, b1) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            make_conn,
        )
        .await
        .unwrap();
        assert_eq!(b1, b"ok");
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // Second GET sees EOF after write on reused conn -> retries once on fresh conn 2.
        let (_, b2) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            make_conn,
        )
        .await
        .unwrap();
        assert_eq!(b2, b"retry");
        assert_eq!(connects.load(Ordering::SeqCst), 2);

        // Third GET receives malformed header (BackendError::Internal) -> must NOT retry.
        let err = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            make_conn,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, BackendError::Internal(_)));
        assert_eq!(connects.load(Ordering::SeqCst), 2);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn pooled_keepalive_timeout_cancellation_drops_stalled_conn_without_desync() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // Conn 1: serve request 1, then send half a response on request 2 and stall.
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s1.read(&mut buf).await.unwrap();
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: keep-alive\r\n\r\nreq1",
            )
            .await
            .unwrap();
            let _ = s1.read(&mut buf).await.unwrap();
            // Partial response body (declared 20 bytes, only 4 sent) then stall until cancelled.
            s1.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nConnection: keep-alive\r\n\r\npart",
            )
            .await
            .unwrap();

            // Conn 2: fresh connection after timeout must receive a clean request 3 without desync.
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            s2.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: keep-alive\r\n\r\nfresh",
            )
            .await
            .unwrap();
            drop(s1);
        });

        let slot = tokio::sync::Mutex::new(None);
        let get_req = b"GET /health HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n";

        let (_, b1) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            || async {
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            },
        )
        .await
        .unwrap();
        assert_eq!(b1, b"req1");

        // Request 2 stalls mid-body and is cancelled by timeout -> slot must be empty afterwards.
        let timed_out = timeout(
            Duration::from_millis(80),
            execute_pooled_keepalive_request(
                &slot,
                addr.port(),
                "GET",
                get_req,
                Duration::from_secs(45),
                || async {
                    TcpStream::connect(addr)
                        .await
                        .map_err(|e| BackendError::Unavailable(e.to_string()))
                },
            ),
        )
        .await;
        assert!(timed_out.is_err(), "expected request 2 to time out");
        assert!(
            slot.lock().await.is_none(),
            "cancelled stalled connection must never remain in slot"
        );

        // Request 3 opens a fresh connection cleanly without any framing desync.
        let (code3, b3) = execute_pooled_keepalive_request(
            &slot,
            addr.port(),
            "GET",
            get_req,
            Duration::from_secs(45),
            || async {
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            },
        )
        .await
        .unwrap();
        assert_eq!(code3, 200);
        assert_eq!(b3, b"fresh");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn health_probe_ttl_cache_hits_coalesces_expires_and_invalidates_immediately_on_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cache = RunnerHealthCache::new();
        let probes = Arc::new(AtomicUsize::new(0));
        let ok_health = || RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: Some(RunnerDimensions {
                width: 390,
                height: 844,
            }),
            screen_pixels: Some(RunnerDimensions {
                width: 1170,
                height: 2532,
            }),
            scale: Some(3.0),
            product_type: None,
            display_corner_radius_px: None,
            display_corner_radius_pt: None,
        };

        // 1. Cold miss invokes probe once and caches within TTL
        let p1 = Arc::clone(&probes);
        let h1 = cache
            .get_or_probe("UDID-CACHE-1", Duration::from_millis(500), || async move {
                p1.fetch_add(1, Ordering::SeqCst);
                Some(ok_health())
            })
            .await
            .expect("expected healthy response");
        assert!(h1.ok);
        assert_eq!(probes.load(Ordering::SeqCst), 1);

        // 2. Rapid subsequent polls hit cache without probing usbmuxd again
        for _ in 0..5 {
            let p_hit = Arc::clone(&probes);
            let h = cache
                .get_or_probe("UDID-CACHE-1", Duration::from_millis(500), || async move {
                    p_hit.fetch_add(1, Ordering::SeqCst);
                    Some(ok_health())
                })
                .await
                .expect("expected cached health hit");
            assert_eq!(h.screen_pixels.unwrap().width, 1170);
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1);

        // 3. Immediate invalidation on transport error (Unavailable) preserves fail-closed semantics
        let transport_err: Result<(), BackendError> =
            Err(BackendError::Unavailable("runner disconnected".into()));
        cache.invalidate_on_error("UDID-CACHE-1", &transport_err);
        assert!(
            cache
                .get_fresh("UDID-CACHE-1", Duration::from_secs(10))
                .is_none()
        );

        // Next poll MUST re-probe and return None when runner is actually down (fail closed!)
        let p_down = Arc::clone(&probes);
        let h_down = cache
            .get_or_probe("UDID-CACHE-1", Duration::from_millis(500), || async move {
                p_down.fetch_add(1, Ordering::SeqCst);
                None
            })
            .await;
        assert!(h_down.is_none());
        assert_eq!(probes.load(Ordering::SeqCst), 2);

        // 4. Short TTL expiry forces a fresh probe after TTL elapses
        let p_short = Arc::clone(&probes);
        assert!(
            cache
                .get_or_probe("UDID-TTL", Duration::from_millis(40), || async move {
                    p_short.fetch_add(1, Ordering::SeqCst);
                    Some(ok_health())
                })
                .await
                .is_some()
        );
        assert_eq!(probes.load(Ordering::SeqCst), 3);
        tokio::time::sleep(Duration::from_millis(60)).await;
        let p_expired = Arc::clone(&probes);
        assert!(
            cache
                .get_or_probe("UDID-TTL", Duration::from_millis(40), || async move {
                    p_expired.fetch_add(1, Ordering::SeqCst);
                    Some(ok_health())
                })
                .await
                .is_some()
        );
        assert_eq!(probes.load(Ordering::SeqCst), 4);

        // 5. Concurrent invalidation while an in-flight probe is running must NOT resurrect stale health
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let cache_c = cache.clone();
        let started_c = Arc::clone(&started);
        let proceed_c = Arc::clone(&proceed);
        let inflight = tokio::spawn(async move {
            cache_c
                .get_or_probe("UDID-RACE", Duration::from_secs(5), || async move {
                    started_c.notify_one();
                    proceed_c.notified().await;
                    Some(ok_health())
                })
                .await
        });
        started.notified().await;
        cache.invalidate("UDID-RACE");
        proceed.notify_one();
        let _ = inflight.await.unwrap();
        assert!(
            cache
                .get_fresh("UDID-RACE", Duration::from_secs(5))
                .is_none(),
            "stale in-flight probe must not overwrite a concurrent transport-error invalidation"
        );
    }

    #[test]
    fn capture_retry_state_enforces_bounded_backoff_usb_presence_and_shutdown() {
        let policy = CaptureRetryPolicy {
            max_consecutive_retries: 2,
            initial_backoff: Duration::from_millis(350),
            max_backoff: Duration::from_millis(1_000),
        };
        let mut state = CaptureRetryState::new(policy);

        // Attempt 1 & 2 retry with bounded exponential backoff while USB is still connected
        assert_eq!(
            state.on_capture_exit(true, true),
            CaptureRetryDecision::RetryAfter {
                attempt: 1,
                backoff: Duration::from_millis(350),
            }
        );
        assert_eq!(state.consecutive_failures(), 1);

        assert_eq!(
            state.on_capture_exit(true, true),
            CaptureRetryDecision::RetryAfter {
                attempt: 2,
                backoff: Duration::from_millis(700),
            }
        );
        assert_eq!(state.consecutive_failures(), 2);

        // Attempt 3 exhausts bounded budget -> gives up cleanly (no infinite respawn loop)
        assert_eq!(
            state.on_capture_exit(true, true),
            CaptureRetryDecision::GiveUp(CaptureGiveUpReason::RetriesExhausted)
        );

        // Receiving a live frame resets retry budget for future transient USB re-enumeration
        state.record_live_frame();
        assert_eq!(state.consecutive_failures(), 0);
        assert_eq!(
            state.on_capture_exit(true, true),
            CaptureRetryDecision::RetryAfter {
                attempt: 1,
                backoff: Duration::from_millis(350),
            }
        );

        // Unplugging USB gives up immediately without wasting backoff or leaking processes
        assert_eq!(
            state.on_capture_exit(true, false),
            CaptureRetryDecision::GiveUp(CaptureGiveUpReason::DeviceDisconnectedFromUsb)
        );

        // Shutdown gives up immediately even when USB is still connected
        assert_eq!(
            state.on_capture_exit(false, true),
            CaptureRetryDecision::GiveUp(CaptureGiveUpReason::ShutdownRequested)
        );

        // Backoff cap is strictly respected even with larger retry budgets
        let mut capped = CaptureRetryState::new(CaptureRetryPolicy {
            max_consecutive_retries: 4,
            initial_backoff: Duration::from_millis(600),
            max_backoff: Duration::from_millis(1_000),
        });
        assert_eq!(
            capped.on_capture_exit(true, true),
            CaptureRetryDecision::RetryAfter {
                attempt: 1,
                backoff: Duration::from_millis(600),
            }
        );
        assert_eq!(
            capped.on_capture_exit(true, true),
            CaptureRetryDecision::RetryAfter {
                attempt: 2,
                backoff: Duration::from_millis(1_000),
            }
        );
    }

    #[tokio::test]
    async fn watch_shutdown_helper_exits_immediately_when_sender_dropped_without_spinning() {
        use std::sync::atomic::AtomicUsize;

        let (tx, mut rx) = watch::channel(false);
        let iterations = Arc::new(AtomicUsize::new(0));
        let iterations_c = Arc::clone(&iterations);

        let worker = tokio::spawn(async move {
            loop {
                iterations_c.fetch_add(1, Ordering::SeqCst);
                if sleep_or_shutdown(Duration::from_secs(60), &mut rx).await {
                    break;
                }
            }
        });

        // Give the loop a moment to enter `sleep_or_shutdown`, then drop `tx` without sending `true`.
        sleep(Duration::from_millis(20)).await;
        drop(tx);

        timeout(Duration::from_millis(300), worker)
            .await
            .expect("watch loop must exit promptly when sender is dropped")
            .unwrap();
        assert_eq!(
            iterations.load(Ordering::SeqCst),
            1,
            "watch loop must never busy-spin after sender drop"
        );

        // Also confirm explicit `send_replace(true)` exits immediately
        let (tx2, mut rx2) = watch::channel(false);
        let worker2 = tokio::spawn(async move {
            assert!(sleep_or_shutdown(Duration::from_secs(60), &mut rx2).await);
        });
        sleep(Duration::from_millis(20)).await;
        tx2.send_replace(true);
        timeout(Duration::from_millis(300), worker2)
            .await
            .expect("watch loop must exit promptly on send_replace(true)")
            .unwrap();
    }

    #[tokio::test]
    async fn capture_give_up_marks_stream_dead_stops_sibling_task_and_allows_prune_and_recreate() {
        struct SimulatedStreamSlot {
            id: u64,
            alive: Arc<AtomicBool>,
            tasks: Vec<tokio::task::JoinHandle<()>>,
        }

        impl LiveStreamSlot for SimulatedStreamSlot {
            fn stream_id(&self) -> u64 {
                self.id
            }

            fn is_alive(&self) -> bool {
                self.alive.load(Ordering::Acquire) && self.tasks.iter().any(|t| !t.is_finished())
            }
        }

        let streams: RwLock<HashMap<String, Arc<SimulatedStreamSlot>>> =
            RwLock::new(HashMap::new());
        let alive = Arc::new(AtomicBool::new(true));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let shutdown_tx = Arc::new(shutdown_tx);
        let trigger_disconnect = Arc::new(tokio::sync::Notify::new());

        // Simulated Task 1: waits for USB disconnect, sees `GiveUp(DeviceDisconnectedFromUsb)`,
        // and calls `mark_stream_dead` so sibling Task 2 exits and slot becomes prunable.
        let alive_t1 = Arc::clone(&alive);
        let tx_t1 = Arc::clone(&shutdown_tx);
        let trigger_t1 = Arc::clone(&trigger_disconnect);
        let t1 = tokio::spawn(async move {
            let mut retry_state = CaptureRetryState::new(CaptureRetryPolicy::default());
            trigger_t1.notified().await;
            let decision = retry_state.on_capture_exit(true, false);
            assert_eq!(
                decision,
                CaptureRetryDecision::GiveUp(CaptureGiveUpReason::DeviceDisconnectedFromUsb)
            );
            mark_stream_dead(&alive_t1, &tx_t1);
        });

        // Simulated Task 2 (runner PNG fallback sibling): loops on `sleep_or_shutdown`.
        let alive_t2 = Arc::clone(&alive);
        let mut rx_t2 = shutdown_rx.clone();
        let t2 = tokio::spawn(async move {
            while alive_t2.load(Ordering::Acquire) && !*rx_t2.borrow() {
                if sleep_or_shutdown(Duration::from_secs(30), &mut rx_t2).await {
                    break;
                }
            }
        });

        let slot1 = Arc::new(SimulatedStreamSlot {
            id: 1,
            alive: Arc::clone(&alive),
            tasks: vec![t1, t2],
        });
        streams
            .write()
            .await
            .insert("UDID-REPLUG".to_string(), Arc::clone(&slot1));

        // While running, slot 1 is live
        assert!(slot1.is_alive());
        assert_eq!(
            get_live_stream_or_prune(&streams, "UDID-REPLUG")
                .await
                .unwrap()
                .stream_id(),
            1
        );

        // Trigger USB disconnect in Task 1 -> must mark stream dead and stop Task 2 promptly
        trigger_disconnect.notify_one();
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while slot1.is_alive() || slot1.tasks.iter().any(|t| !t.is_finished()) {
            assert!(
                std::time::Instant::now() < deadline,
                "zombie stream stayed alive after capture give-up"
            );
            sleep(Duration::from_millis(10)).await;
        }
        assert!(!slot1.is_alive());

        // `get_live_stream_or_prune` prunes the dead stream automatically
        assert!(
            get_live_stream_or_prune(&streams, "UDID-REPLUG")
                .await
                .is_none()
        );
        assert!(!streams.read().await.contains_key("UDID-REPLUG"));

        // Re-creating a fresh stream after USB replug succeeds cleanly
        let fresh_alive = Arc::new(AtomicBool::new(true));
        let fresh_task = tokio::spawn(async { sleep(Duration::from_secs(30)).await });
        let slot2 = Arc::new(SimulatedStreamSlot {
            id: 2,
            alive: fresh_alive,
            tasks: vec![fresh_task],
        });
        streams
            .write()
            .await
            .insert("UDID-REPLUG".to_string(), Arc::clone(&slot2));
        assert_eq!(
            get_live_stream_or_prune(&streams, "UDID-REPLUG")
                .await
                .unwrap()
                .stream_id(),
            2
        );
        for t in &slot2.tasks {
            t.abort();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn five_concurrent_iphones_maintain_isolated_pools_health_caches_and_streams() {
        use futures_util::future::join_all;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        struct FakeIphoneRunner {
            udid: String,
            addr: std::net::SocketAddr,
            accepts: Arc<AtomicUsize>,
            requests: Arc<AtomicUsize>,
            stall_next: Arc<AtomicBool>,
            drop_next: Arc<AtomicBool>,
            server_task: tokio::task::JoinHandle<()>,
        }

        struct FakeStreamSlot {
            id: u64,
            alive: Arc<AtomicBool>,
            shutdown_tx: Arc<watch::Sender<bool>>,
            task: tokio::task::JoinHandle<()>,
        }

        impl LiveStreamSlot for FakeStreamSlot {
            fn stream_id(&self) -> u64 {
                self.id
            }

            fn is_alive(&self) -> bool {
                self.alive.load(Ordering::Acquire) && !self.task.is_finished()
            }
        }

        // Spin up 5 independent loopback fake iOS XCUITest runner servers (one per iPhone UDID).
        let mut phones: Vec<FakeIphoneRunner> = Vec::with_capacity(5);
        for i in 1..=5usize {
            let udid = format!("00008101-IPHONE-{i:02}");
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let accepts = Arc::new(AtomicUsize::new(0));
            let requests = Arc::new(AtomicUsize::new(0));
            let stall_next = Arc::new(AtomicBool::new(false));
            let drop_next = Arc::new(AtomicBool::new(false));

            let accepts_s = Arc::clone(&accepts);
            let requests_s = Arc::clone(&requests);
            let stall_s = Arc::clone(&stall_next);
            let drop_s = Arc::clone(&drop_next);
            let width = 1170u32 + i as u32;
            let height = 2532u32 + i as u32;
            let udid_s = udid.clone();

            let server_task = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    accepts_s.fetch_add(1, Ordering::SeqCst);
                    let requests_c = Arc::clone(&requests_s);
                    let stall_c = Arc::clone(&stall_s);
                    let drop_c = Arc::clone(&drop_s);
                    let udid_c = udid_s.clone();
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        loop {
                            let n = match sock.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            if drop_c.load(Ordering::Acquire) {
                                // Simulate sudden USB/usbmuxd disconnect on this iPhone.
                                break;
                            }
                            if stall_c.load(Ordering::Acquire) {
                                // Simulate a stalled/unresponsive iPhone holding its socket open.
                                sleep(Duration::from_secs(5)).await;
                                break;
                            }
                            requests_c.fetch_add(1, Ordering::SeqCst);
                            let req_str = String::from_utf8_lossy(&buf[..n]);
                            let body = if req_str.starts_with("GET /health") {
                                format!(
                                    "{{\"ok\":true,\"runner\":\"{udid_c}\",\"screen_pixels\":{{\"width\":{width},\"height\":{height}}}}}"
                                )
                            } else {
                                format!("{{\"ok\":true,\"udid\":\"{udid_c}\"}}")
                            };
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                                body.len()
                            );
                            if sock.write_all(resp.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });

            phones.push(FakeIphoneRunner {
                udid,
                addr,
                accepts,
                requests,
                stall_next,
                drop_next,
                server_task,
            });
        }

        let pool: RunnerConnPool<TcpStream> = RunnerConnPool::new();
        let streams: RwLock<HashMap<String, Arc<FakeStreamSlot>>> = RwLock::new(HashMap::new());

        // Start 5 independent live streams (one per UDID).
        for (idx, phone) in phones.iter().enumerate() {
            let alive = Arc::new(AtomicBool::new(true));
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
            let alive_t = Arc::clone(&alive);
            let task = tokio::spawn(async move {
                while alive_t.load(Ordering::Acquire) && !*shutdown_rx.borrow() {
                    if sleep_or_shutdown(Duration::from_secs(30), &mut shutdown_rx).await {
                        break;
                    }
                }
            });
            streams.write().await.insert(
                phone.udid.clone(),
                Arc::new(FakeStreamSlot {
                    id: (idx + 1) as u64,
                    alive,
                    shutdown_tx: Arc::new(shutdown_tx),
                    task,
                }),
            );
        }

        // Phase 1: Concurrently probe /health on all 5 UDIDs -> all 5 populate isolated caches + keep-alive slots.
        let health_results = join_all(phones.iter().map(|p| {
            let pool_c = pool.clone();
            let udid = p.udid.clone();
            let addr = p.addr;
            async move {
                pool_c
                    .probe_health(
                        &udid,
                        addr.port(),
                        Duration::from_secs(2),
                        Duration::from_secs(10),
                        POOLED_CONN_MAX_IDLE,
                        move || async move {
                            TcpStream::connect(addr)
                                .await
                                .map_err(|e| BackendError::Unavailable(e.to_string()))
                        },
                    )
                    .await
            }
        }))
        .await;

        for (idx, (res, phone)) in health_results.into_iter().zip(phones.iter()).enumerate() {
            let h = res.expect("every iPhone /health probe must succeed");
            assert!(h.ok);
            assert_eq!(h.runner.as_deref(), Some(phone.udid.as_str()));
            assert_eq!(h.screen_pixels.unwrap().width, 1171 + idx as u32);
            assert_eq!(phone.accepts.load(Ordering::SeqCst), 1);
            assert!(pool.has_pooled_conn(&phone.udid));
            assert!(pool.is_recently_ready(&phone.udid, 10_000));
            assert!(
                pool.health_cache()
                    .get_fresh(&phone.udid, Duration::from_secs(10))
                    .is_some()
            );
        }
        assert_eq!(pool.tracked_slot_count(), 5);

        // Concurrent POST /tap across all 5 iPhones reuses each UDID's existing keep-alive connection.
        let tap_results = join_all(phones.iter().map(|p| {
            let pool_c = pool.clone();
            let udid = p.udid.clone();
            let addr = p.addr;
            async move {
                for _ in 0..3 {
                    let (status, body) = pool_c
                        .execute_request(
                            &udid,
                            addr.port(),
                            "POST",
                            "/tap",
                            Some(b"{\"x\":100,\"y\":200}"),
                            Duration::from_secs(2),
                            POOLED_CONN_MAX_IDLE,
                            move || async move {
                                TcpStream::connect(addr)
                                    .await
                                    .map_err(|e| BackendError::Unavailable(e.to_string()))
                            },
                        )
                        .await?;
                    assert_eq!(status, 200);
                    assert!(
                        String::from_utf8_lossy(&body).contains(&udid),
                        "response must match exact UDID {udid}"
                    );
                }
                Ok::<(), BackendError>(())
            }
        }))
        .await;
        for (res, phone) in tap_results.into_iter().zip(phones.iter()) {
            res.expect("concurrent keep-alive taps must succeed");
            assert_eq!(
                phone.accepts.load(Ordering::SeqCst),
                1,
                "{} must reuse its single keep-alive socket",
                phone.udid
            );
            assert_eq!(phone.requests.load(Ordering::SeqCst), 4); // 1 /health + 3 /tap
        }

        // Phase 2: Stall iPhone #2 (index 1) and prove iPhones #1, #3, #4, #5 run concurrently
        // without waiting behind iPhone #2's stalled socket!
        phones[1].stall_next.store(true, Ordering::Release);
        let pool_stall = pool.clone();
        let udid2 = phones[1].udid.clone();
        let addr2 = phones[1].addr;
        let stalled_req = tokio::spawn(async move {
            pool_stall
                .execute_request(
                    &udid2,
                    addr2.port(),
                    "POST",
                    "/tap",
                    Some(b"{\"x\":1,\"y\":1}"),
                    Duration::from_millis(250),
                    POOLED_CONN_MAX_IDLE,
                    move || async move {
                        TcpStream::connect(addr2)
                            .await
                            .map_err(|e| BackendError::Unavailable(e.to_string()))
                    },
                )
                .await
        });
        sleep(Duration::from_millis(20)).await;

        let t_other = std::time::Instant::now();
        let other_results = join_all([0usize, 2, 3, 4].into_iter().map(|i| {
            let pool_c = pool.clone();
            let udid = phones[i].udid.clone();
            let addr = phones[i].addr;
            async move {
                pool_c
                    .execute_request(
                        &udid,
                        addr.port(),
                        "POST",
                        "/tap",
                        Some(b"{\"x\":50,\"y\":60}"),
                        Duration::from_secs(2),
                        POOLED_CONN_MAX_IDLE,
                        move || async move {
                            TcpStream::connect(addr)
                                .await
                                .map_err(|e| BackendError::Unavailable(e.to_string()))
                        },
                    )
                    .await
            }
        }))
        .await;
        let other_elapsed = t_other.elapsed();
        assert!(
            other_elapsed < Duration::from_millis(180),
            "siblings #1,#3,#4,#5 must NOT block behind stalled iPhone #2 (took {other_elapsed:?})"
        );
        for res in other_results {
            assert_eq!(res.unwrap().0, 200);
        }

        // Phase 3: iPhone #2 times out / disconnects -> ONLY iPhone #2's pool, health cache,
        // and stream are invalidated/pruned while iPhones #1, #3, #4, #5 stay warm and live!
        let err2 = stalled_req.await.unwrap().unwrap_err();
        assert!(matches!(err2, BackendError::Unavailable(_)));

        // Also stop/disconnect iPhone #2's stream slot cleanly.
        if let Some(st2) = streams.read().await.get(&phones[1].udid).cloned() {
            mark_stream_dead(&st2.alive, &st2.shutdown_tx);
            let _ = timeout(Duration::from_millis(200), async {
                while !st2.task.is_finished() {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
        }
        assert!(
            get_live_stream_or_prune(&streams, &phones[1].udid)
                .await
                .is_none(),
            "disconnected iPhone #2 stream must be pruned"
        );

        // Verify iPhone #2 is completely invalidated & pruned.
        assert!(
            pool.health_cache()
                .get_fresh(&phones[1].udid, Duration::from_secs(10))
                .is_none(),
            "iPhone #2 health cache must be invalidated immediately on failure"
        );
        assert!(!pool.is_recently_ready(&phones[1].udid, 10_000));
        assert!(!pool.has_pooled_conn(&phones[1].udid));
        assert_eq!(pool.tracked_slot_count(), 4);

        // Verify transport drop on iPhone #2 also stays fail-closed on fresh probe.
        phones[1].stall_next.store(false, Ordering::Release);
        phones[1].drop_next.store(true, Ordering::Release);
        let probe2 = pool
            .probe_health(
                &phones[1].udid,
                phones[1].addr.port(),
                Duration::from_millis(300),
                Duration::from_secs(10),
                POOLED_CONN_MAX_IDLE,
                || {
                    let a = phones[1].addr;
                    async move {
                        TcpStream::connect(a)
                            .await
                            .map_err(|e| BackendError::Unavailable(e.to_string()))
                    }
                },
            )
            .await;
        assert!(probe2.is_none(), "disconnected iPhone #2 must fail closed");

        // Verify iPhones #1, #3, #4, #5 are STILL completely warm, cached, pooled, and streaming!
        for i in [0usize, 2, 3, 4] {
            let p = &phones[i];
            assert!(
                pool.health_cache()
                    .get_fresh(&p.udid, Duration::from_secs(10))
                    .is_some(),
                "sibling {} health cache must remain warm",
                p.udid
            );
            assert!(pool.is_recently_ready(&p.udid, 10_000));
            assert!(
                pool.has_pooled_conn(&p.udid),
                "sibling {} keep-alive pool entry must remain warm",
                p.udid
            );
            let live_st = get_live_stream_or_prune(&streams, &p.udid)
                .await
                .expect("sibling stream must stay live");
            assert_eq!(live_st.stream_id(), (i + 1) as u64);

            let (status, _) = pool
                .execute_request(
                    &p.udid,
                    p.addr.port(),
                    "POST",
                    "/tap",
                    Some(b"{\"x\":9,\"y\":9}"),
                    Duration::from_secs(2),
                    POOLED_CONN_MAX_IDLE,
                    || {
                        let a = p.addr;
                        async move {
                            TcpStream::connect(a)
                                .await
                                .map_err(|e| BackendError::Unavailable(e.to_string()))
                        }
                    },
                )
                .await
                .expect("sibling iPhone must continue executing actions uninterrupted");
            assert_eq!(status, 200);
            assert_eq!(
                p.accepts.load(Ordering::SeqCst),
                1,
                "sibling {} must still be on its original warm keep-alive TCP connection",
                p.udid
            );
        }

        // Verify `prune_absent_udids` evicts ONLY absent UDIDs while keeping present ones warm.
        let keep_subset: HashSet<&str> = [phones[0].udid.as_str(), phones[2].udid.as_str()]
            .into_iter()
            .collect();
        pool.prune_absent_udids(&keep_subset);
        assert!(pool.has_pooled_conn(&phones[0].udid));
        assert!(pool.has_pooled_conn(&phones[2].udid));
        assert!(!pool.has_pooled_conn(&phones[3].udid));
        assert!(!pool.has_pooled_conn(&phones[4].udid));
        assert!(
            pool.health_cache()
                .get_fresh(&phones[3].udid, Duration::from_secs(10))
                .is_none()
        );
        assert!(
            pool.health_cache()
                .get_fresh(&phones[0].udid, Duration::from_secs(10))
                .is_some()
        );

        // Clean up background server & stream tasks.
        for (_, st) in streams.write().await.drain() {
            mark_stream_dead(&st.alive, &st.shutdown_tx);
            st.task.abort();
        }
        for p in phones {
            p.server_task.abort();
        }
    }

    #[test]
    fn wifi_only_ios_device_without_usbmux_attachment_fails_closed_instead_of_advertising_ready() {
        let usb_udids: HashSet<String> = ["00008101000d0d9622b9003a".to_string()]
            .into_iter()
            .collect();
        assert!(resolve_usbmux_usb_attachment(
            "00008101-000D0D9622B9003A",
            &usb_udids
        ));
        assert!(!resolve_usbmux_usb_attachment(
            "00008101-OTHER-WIFI-ONLY",
            &usb_udids
        ));

        // Wi-Fi/CoreDevice paired iPhone (not in usbmuxd USB list, no runner) MUST fail closed
        // as Unavailable with video_stream=false so mgo-desktop never opens a black mirror window.
        let wifi_only = build_ios_device_descriptor_with_transport(
            "00008101-WIFI-ONLY",
            "Wi-Fi iPhone",
            "node-mac",
            true,
            false,
            true,
            true,
            None,
        );
        assert_eq!(wifi_only.state, ConnectionState::Unavailable);
        assert!(!wifi_only.capabilities.video_stream);
        assert!(!wifi_only.capabilities.screenshot_rgba);
        assert!(!wifi_only.capabilities.touch);
        let detail = wifi_only.detail.as_deref().unwrap_or("");
        assert!(
            detail.contains("Wi-Fi/CoreDevice") && detail.contains("USB usbmuxd"),
            "unexpected detail: {detail}"
        );

        // When XCUITest runner IS reachable on a host supporting PNG fallback, device is Ready
        // with live PNG fallback video_stream=true even if USB CoreMediaIO is unavailable.
        let health = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: Some(RunnerDimensions {
                width: 390,
                height: 844,
            }),
            screen_pixels: Some(RunnerDimensions {
                width: 1170,
                height: 2532,
            }),
            scale: Some(3.0),
            product_type: None,
            display_corner_radius_px: None,
            display_corner_radius_pt: None,
        };
        let runner_fallback = build_ios_device_descriptor_with_transport(
            "00008101-WIFI-ONLY",
            "Wi-Fi iPhone",
            "node-mac",
            true,
            false,
            true,
            true,
            Some(&health),
        );
        assert_eq!(runner_fallback.state, ConnectionState::Ready);
        assert!(runner_fallback.capabilities.video_stream);
        assert!(runner_fallback.capabilities.screenshot_rgba);
        assert!(runner_fallback.capabilities.touch);
        assert_eq!(runner_fallback.width, 1170);
        assert_eq!(runner_fallback.height, 2532);
        assert!(
            runner_fallback
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("live PNG stream fallback active")
        );

        // When physically attached over USB + capture toolchain present -> Ready with USB CoreMediaIO.
        let usb_attached = build_ios_device_descriptor_with_transport(
            "00008101-000D0D9622B9003A",
            "USB iPhone",
            "node-mac",
            true,
            true,
            true,
            true,
            None,
        );
        assert_eq!(usb_attached.state, ConnectionState::Ready);
        assert!(usb_attached.capabilities.video_stream);
        assert!(!usb_attached.capabilities.touch);
    }

    #[test]
    fn capture_fallback_policy_holds_periodic_recovery_when_runner_active_and_gives_up_when_inactive()
     {
        let policy = CaptureRetryPolicy {
            max_consecutive_retries: 2,
            initial_backoff: Duration::from_millis(300),
            max_backoff: Duration::from_millis(1_000),
        };
        let recovery_interval = Duration::from_secs(10);
        let mut state = CaptureRetryState::new(policy);

        // Runner fallback active + USB connected: 2 fast retries, then HoldForPeriodicRecovery
        // (NEVER killing the active runner PNG fallback stream!).
        assert_eq!(
            state.on_capture_exit_with_fallback(true, true, true, recovery_interval),
            CaptureStreamAction::RetryFast {
                attempt: 1,
                backoff: Duration::from_millis(300),
            }
        );
        assert_eq!(
            state.on_capture_exit_with_fallback(true, true, true, recovery_interval),
            CaptureStreamAction::RetryFast {
                attempt: 2,
                backoff: Duration::from_millis(600),
            }
        );
        assert_eq!(
            state.on_capture_exit_with_fallback(true, true, true, recovery_interval),
            CaptureStreamAction::HoldForPeriodicRecovery {
                interval: recovery_interval,
            }
        );

        // CoreMediaIO recovers and delivers a live H.264 frame -> retry budget resets.
        state.record_live_frame();
        assert_eq!(state.consecutive_failures(), 0);

        // Runner fallback active + USB disconnected -> hold for periodic USB/CoreMediaIO recovery.
        assert_eq!(
            state.on_capture_exit_with_fallback(true, false, true, recovery_interval),
            CaptureStreamAction::HoldForPeriodicRecovery {
                interval: recovery_interval,
            }
        );

        // Runner fallback inactive + USB disconnected -> immediate GiveUp(DeviceDisconnectedFromUsb).
        assert_eq!(
            state.on_capture_exit_with_fallback(true, false, false, recovery_interval),
            CaptureStreamAction::GiveUp(CaptureGiveUpReason::DeviceDisconnectedFromUsb)
        );

        // Shutdown ALWAYS gives up immediately even when runner fallback is active.
        assert_eq!(
            state.on_capture_exit_with_fallback(false, true, true, recovery_interval),
            CaptureStreamAction::GiveUp(CaptureGiveUpReason::ShutdownRequested)
        );
    }

    #[test]
    fn runner_fallback_freshness_and_stderr_diagnostic_summarizer_are_deterministic() {
        assert!(!is_runner_fallback_fresh(0, 10_000, 5_000));
        assert!(is_runner_fallback_fresh(6_000, 10_000, 5_000));
        assert!(!is_runner_fallback_fresh(5_000, 10_000, 5_000));
        assert!(!is_runner_fallback_fresh(1_000, 10_000, 5_000));

        assert_eq!(summarize_capture_stderr(&[]), None);
        let lines = vec![
            "2026-12-11 WARNING: AVCaptureDeviceTypeExternal is deprecated for Continuity Cameras."
                .to_string(),
            "mgo-ios-capture: iOS USB screen capture device not found for udid TEST (camera_auth=authorized, muxed_devices=0, continuity_camera_seen=true)"
                .to_string(),
            "some trailing unrelated line".to_string(),
        ];
        let summary = summarize_capture_stderr(&lines).expect("expected summary");
        assert!(
            summary.starts_with("mgo-ios-capture: iOS USB screen capture device not found"),
            "expected mgo-ios-capture line to be prioritized, got: {summary}"
        );

        let long_line = vec![format!("mgo-ios-capture: {}", "x".repeat(700))];
        let truncated = summarize_capture_stderr(&long_line).expect("expected truncated");
        assert_eq!(truncated.chars().count(), 512);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn producer_exit_guard_keeps_stream_alive_while_fallback_producer_runs() {
        let alive = Arc::new(AtomicBool::new(true));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let shutdown_tx = Arc::new(shutdown_tx);
        let active_producers = Arc::new(AtomicUsize::new(2));

        let g1 = ProducerExitGuard {
            active_producers: Arc::clone(&active_producers),
            alive: Arc::clone(&alive),
            shutdown_tx: Arc::clone(&shutdown_tx),
        };
        let g2 = ProducerExitGuard {
            active_producers: Arc::clone(&active_producers),
            alive: Arc::clone(&alive),
            shutdown_tx: Arc::clone(&shutdown_tx),
        };

        // Producer 1 (CoreMediaIO) exits while Producer 2 (runner PNG fallback) is still running ->
        // stream MUST stay alive and shutdown_tx MUST stay false.
        drop(g1);
        assert!(alive.load(Ordering::Acquire));
        assert!(!*shutdown_rx.borrow());
        assert_eq!(active_producers.load(Ordering::Acquire), 1);

        // Once Producer 2 also exits, stream is marked dead and shutdown_tx fires immediately.
        drop(g2);
        assert!(!alive.load(Ordering::Acquire));
        assert!(*shutdown_rx.borrow_and_update());
        assert_eq!(active_producers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn apple_product_type_table_maps_exact_hardware_corner_radii_in_pixels() {
        // iPhone X / XS / 11 Pro / XS Max / 11 Pro Max (39.0pt @3x = 117px)
        for pt in [
            "iPhone10,3",
            "iPhone10,6",
            "iPhone11,2",
            "iPhone11,4",
            "iPhone11,6",
            "iPhone12,3",
            "iPhone12,5",
        ] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([117.0; 4]),
                "unexpected radius for {pt}"
            );
        }

        // iPhone XR / 11 (41.5pt @2x = 83px)
        for pt in ["iPhone11,8", "iPhone12,1"] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([83.0; 4])
            );
        }

        // iPhone 12 mini / 13 mini (44.0pt @3x = 132px)
        for pt in ["iPhone13,1", "iPhone14,4"] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([132.0; 4])
            );
        }

        // iPhone 12 / 12 Pro / 13 / 13 Pro / 14 / 16e (47.33pt @3x = 142px)
        for pt in [
            "iPhone13,2",
            "iPhone13,3",
            "iPhone14,2",
            "iPhone14,5",
            "iPhone14,7",
            "iPhone17,5",
        ] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([142.0; 4])
            );
        }

        // iPhone 12 Pro Max / 13 Pro Max / 14 Plus (53.33pt @3x = 160px)
        for pt in ["iPhone13,4", "iPhone14,3", "iPhone14,8"] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([160.0; 4])
            );
        }

        // iPhone 14 Pro / 15 / 15 Pro / 16 / 16 Plus (55.0pt @3x = 165px)
        for pt in [
            "iPhone15,2",
            "iPhone15,3",
            "iPhone15,4",
            "iPhone15,5",
            "iPhone16,1",
            "iPhone16,2",
            "iPhone17,3",
            "iPhone17,4",
        ] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([165.0; 4])
            );
        }

        // iPhone 16 Pro / 16 Pro Max (62.0pt @3x = 186px)
        for pt in ["iPhone17,1", "iPhone17,2"] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([186.0; 4])
            );
        }

        // Home-button iPhones (SE 1/2/3, 6/7/8): exact 0.0px square corners!
        for pt in [
            "iPhone8,4",
            "iPhone9,1",
            "iPhone10,1",
            "iPhone12,8",
            "iPhone14,6",
        ] {
            assert_eq!(
                ios_display_corner_radii_px_for_product_type(pt),
                Some([0.0; 4]),
                "home-button iPhone {pt} must have 0.0px square corners"
            );
        }

        // Modern rounded iPads (18.0pt @2x = 36px) vs Home-button iPads (0.0px)
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("iPad8,1"),
            Some([36.0; 4])
        );
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("iPad16,3"),
            Some([36.0; 4])
        );
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("iPad12,1"),
            Some([0.0; 4])
        );
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("iPad7,11"),
            Some([0.0; 4])
        );
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("UnknownDevice1,1"),
            None
        );
    }

    #[test]
    fn resolve_ios_corner_radii_prefers_runner_measurement_and_parses_xcdevice_model_code() {
        let xcdevice_json = r#"[
            {
                "identifier": "00008101-000D0D9622B9003A",
                "name": "Test iPhone 12 Pro",
                "platform": "com.apple.platform.iphoneos",
                "available": true,
                "simulator": false,
                "modelCode": "iPhone13,3"
            },
            {
                "identifier": "00008110-SE3",
                "name": "iPhone SE 3",
                "platform": "com.apple.platform.iphoneos",
                "available": true,
                "simulator": false,
                "modelCode": "iPhone14,6"
            }
        ]"#;
        let devices = IosBackend::parse_xcdevice_json(xcdevice_json, "node-mac");
        assert_eq!(devices.len(), 2);
        assert_eq!(
            devices[0].display_corner_radii_px,
            Some([142.0, 142.0, 142.0, 142.0])
        );
        assert_eq!(
            devices[1].display_corner_radii_px,
            Some([0.0, 0.0, 0.0, 0.0])
        );

        // Runner-measured physical pixels take precedence over static table lookup.
        let runner_measured = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: None,
            screen_pixels: None,
            scale: Some(3.0),
            product_type: Some("iPhone13,3".into()),
            display_corner_radius_px: Some(144.0),
            display_corner_radius_pt: Some(47.33),
        };
        assert_eq!(
            resolve_ios_display_corner_radii_px(Some("iPhone13,3"), Some(&runner_measured)),
            Some([144.0; 4])
        );

        // Runner pt * scale fallback when px is omitted.
        let runner_pt = RunnerHealth {
            display_corner_radius_px: None,
            display_corner_radius_pt: Some(55.0),
            ..runner_measured.clone()
        };
        assert_eq!(
            resolve_ios_display_corner_radii_px(None, Some(&runner_pt)),
            Some([165.0; 4])
        );

        // Runner product_type fallback (e.g. Windows without xcdevice).
        let runner_pt_only = RunnerHealth {
            display_corner_radius_px: None,
            display_corner_radius_pt: None,
            product_type: Some("iPhone17,1".into()),
            ..runner_measured
        };
        assert_eq!(
            resolve_ios_display_corner_radii_px(None, Some(&runner_pt_only)),
            Some([186.0; 4])
        );
    }

    #[test]
    fn ios_key_normalization_maps_app_switch_home_and_back_consistently() {
        for (input, expected) in [
            ("AppSwitch", "appswitch"),
            ("appswitch", "appswitch"),
            ("app_switch", "appswitch"),
            ("AppSwitcher", "appswitch"),
            ("app_switcher", "appswitch"),
            ("Recents", "appswitch"),
            ("RecentApps", "appswitch"),
            ("recent_apps", "appswitch"),
            ("Overview", "appswitch"),
            ("overview", "appswitch"),
            ("Multitask", "appswitch"),
            ("KEYCODE_APP_SWITCH", "appswitch"),
            ("Home", "home"),
            ("home", "home"),
            ("KEYCODE_HOME", "home"),
            ("Back", "back"),
            ("Escape", "escape"),
            ("Esc", "escape"),
            ("Enter", "enter"),
            ("Return", "enter"),
            ("Backspace", "backspace"),
            ("Del", "backspace"),
            ("Delete", "delete"),
            ("ForwardDelete", "delete"),
            ("forward_del", "delete"),
            ("Tab", "tab"),
            ("Space", "space"),
            ("ArrowUp", "up"),
            ("ArrowDown", "down"),
            ("ArrowLeft", "left"),
            ("ArrowRight", "right"),
            ("up", "up"),
            ("down", "down"),
            ("left", "left"),
            ("right", "right"),
            ("SelectAll", "select_all"),
            ("select_all", "select_all"),
            ("Copy", "copy"),
            ("Paste", "paste"),
            ("Cut", "cut"),
            ("Undo", "undo"),
            ("Wake", "wake"),
            ("WakeUp", "wake"),
            ("VolumeUp", "volume_up"),
            ("VolumeDown", "volume_down"),
        ] {
            assert_eq!(
                normalize_ios_key_name(input),
                expected,
                "iOS key {input:?} should normalize to {expected:?}"
            );
        }
    }

    #[test]
    fn ios_product_type_dimensions_and_conflict_detection_work_when_runner_offline() {
        assert_eq!(
            ios_display_dimensions_px_for_product_type("iPhone13,3"),
            Some((1170, 2532))
        );
        assert_eq!(
            ios_display_dimensions_px_for_product_type("iPhone17,1"),
            Some((1206, 2622))
        );
        assert_eq!(
            ios_display_dimensions_px_for_product_type("iPhone14,6"),
            Some((750, 1334))
        );
        assert_eq!(ios_display_dimensions_px_for_product_type(""), None);

        // xcdevice JSON populates ProductType width/height even when runner is not running.
        let json = r#"[{
            "identifier":"00008101-000D0D9622B9003A",
            "name":"iPhone 12 Pro",
            "platform":"com.apple.platform.iphoneos",
            "modelCode":"iPhone13,3",
            "available":true,
            "simulator":false
        }]"#;
        let devs = IosBackend::parse_xcdevice_json(json, "node-mac");
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].width, 1170);
        assert_eq!(devs[0].height, 2532);

        // Conflict app detector identifies iPhone Mirroring & QuickTime Player deterministically.
        let ps_out = "/System/Applications/iPhone Mirroring.app/Contents/MacOS/iPhone Mirroring\n\
                      /System/Applications/QuickTime Player.app/Contents/MacOS/QuickTime Player\n\
                      /usr/sbin/usbmuxd\n";
        assert_eq!(
            parse_ios_capture_conflict_apps(ps_out),
            vec!["iPhone Mirroring", "QuickTime Player"]
        );
        assert!(parse_ios_capture_conflict_apps("/usr/sbin/usbmuxd\n").is_empty());
    }

    #[tokio::test]
    async fn ios_capture_cache_dir_creates_persistent_dir_and_prefers_bundled_sibling() {
        let base =
            std::env::temp_dir().join(format!("mgo-ios-cache-unit-{}", uuid::Uuid::new_v4()));
        // 1. Sibling bundled binary detection next to current_exe().
        let macos_dir = base.join("mgo.app").join("Contents").join("MacOS");
        tokio::fs::create_dir_all(&macos_dir).await.unwrap();
        let fake_exe = macos_dir.join("mgo");
        let bundled_helper = macos_dir.join("mgo-ios-capture");
        tokio::fs::write(&fake_exe, b"bin").await.unwrap();
        assert_eq!(resolve_bundled_capture_binary(Some(&fake_exe)), None);
        tokio::fs::write(&bundled_helper, b"helper").await.unwrap();
        assert_eq!(
            resolve_bundled_capture_binary(Some(&fake_exe)),
            Some(bundled_helper.clone())
        );

        // 2. Persistent cache dir resolution prefers $HOME/Library/Caches/mgo and falls back
        //    to a per-UID `/tmp/mgo-cache-{uid}` path on Unix.
        let fake_home = base.join("home");
        let dirs =
            resolve_capture_cache_dirs_with_uid(Some(fake_home.to_str().unwrap()), Some(501));
        assert_eq!(
            dirs[0],
            fake_home.join("Library").join("Caches").join("mgo")
        );
        assert!(dirs.len() >= 2);
        #[cfg(unix)]
        assert_eq!(dirs[1], std::path::PathBuf::from("/tmp/mgo-cache-501"));
        let default_dirs = resolve_capture_cache_dirs(Some(fake_home.to_str().unwrap()));
        assert!(default_dirs.len() >= 2);
        #[cfg(unix)]
        assert!(
            default_dirs[1]
                .to_string_lossy()
                .starts_with("/tmp/mgo-cache-"),
            "Unix fallback must be UID-scoped, got {:?}",
            default_dirs[1]
        );

        // 3. prepare_capture_cache_dir creates missing directories and falls back when first fails.
        let file_blocker = base.join("not-a-dir");
        tokio::fs::write(&file_blocker, b"x").await.unwrap();
        let fallback_dir = base.join("fallback-cache");
        let chosen = prepare_capture_cache_dir(&[file_blocker.clone(), fallback_dir.clone()])
            .await
            .expect("must fall back and create second cache candidate");
        assert_eq!(chosen, fallback_dir);
        assert!(chosen.is_dir());

        let _ = tokio::fs::remove_dir_all(&base).await;
    }

    #[test]
    fn ios_pointer_gesture_classifies_short_jitter_clicks_as_tap_and_drags_as_swipe() {
        // Exact click (distance = 0, duration = 60ms) -> Tap
        assert_eq!(
            classify_ios_pointer_gesture(Some((585, 1266, 1_000)), 585, 1266, 1_060),
            IosPointerGesture::Tap { x: 585, y: 1266 }
        );
        // Diagonal release jitter (dx=12, dy=12 -> Euclidean 16.97px <= 20px) -> Tap
        assert_eq!(
            classify_ios_pointer_gesture(Some((585, 1266, 1_000)), 597, 1278, 1_080),
            IosPointerGesture::Tap { x: 597, y: 1278 }
        );
        // Boundary (dx=20, dy=0 -> Euclidean 20.0px <= 20px) -> Tap
        assert_eq!(
            classify_ios_pointer_gesture(Some((100, 200, 1_000)), 120, 200, 1_120),
            IosPointerGesture::Tap { x: 120, y: 200 }
        );
        // Intentional brisk drag (dx=21, dy=0 -> Euclidean 21.0px > 20px) -> Swipe with min clamp 50ms
        assert_eq!(
            classify_ios_pointer_gesture(Some((100, 200, 1_000)), 121, 200, 1_040),
            IosPointerGesture::Swipe {
                x1: 100,
                y1: 200,
                x2: 121,
                y2: 200,
                duration_ms: 50,
            }
        );
        // Deliberate 600ms drag preserves real measured 600ms pace (never artificially accelerated!)
        assert_eq!(
            classify_ios_pointer_gesture(Some((900, 1200, 1_000)), 250, 1210, 1_600),
            IosPointerGesture::Swipe {
                x1: 900,
                y1: 1200,
                x2: 250,
                y2: 1210,
                duration_ms: 600,
            }
        );
        // Very slow 2400ms drag clamps cleanly to 1500ms upper bound
        assert_eq!(
            classify_ios_pointer_gesture(Some((500, 2000, 1_000)), 500, 800, 3_400),
            IosPointerGesture::Swipe {
                x1: 500,
                y1: 2000,
                x2: 500,
                y2: 800,
                duration_ms: 1_500,
            }
        );
        // Standalone PointerUp -> Tap
        assert_eq!(
            classify_ios_pointer_gesture(None, 300, 400, 1_000),
            IosPointerGesture::Tap { x: 300, y: 400 }
        );
    }

    #[test]
    fn iphone13_3_corner_radii_native_dims_and_legacy_320x480_guards() {
        // 1. iPhone13,3 (iPhone 12 Pro) with runner reporting all-zero corner radii MUST preserve [142.0; 4].
        let runner_zero_corners = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: Some(RunnerDimensions {
                width: 390,
                height: 844,
            }),
            screen_pixels: Some(RunnerDimensions {
                width: 1170,
                height: 2532,
            }),
            scale: Some(3.0),
            product_type: Some("iPhone13,3".into()),
            display_corner_radius_px: Some(0.0),
            display_corner_radius_pt: Some(0.0),
        };
        assert_eq!(
            resolve_ios_display_corner_radii_px(Some("iPhone13,3"), Some(&runner_zero_corners)),
            Some([142.0; 4])
        );
        assert_eq!(
            resolve_ios_display_corner_radii_px(None, Some(&runner_zero_corners)),
            Some([142.0; 4])
        );
        // Home-button iPhone SE 3 still resolves exact [0.0; 4] square corners.
        let se3_runner = RunnerHealth {
            product_type: Some("iPhone14,6".into()),
            ..runner_zero_corners.clone()
        };
        assert_eq!(
            resolve_ios_display_corner_radii_px(Some("iPhone14,6"), Some(&se3_runner)),
            Some([0.0; 4])
        );

        // 2. iPhone13,3 with native 390x844pt @3x yields 1170x2532 and maps pixel (193, 924) -> (64.33pt, 308.0pt).
        let dims =
            resolve_ios_display_dimensions_px(Some("iPhone13,3"), Some(&runner_zero_corners));
        assert_eq!(dims, Some((1170, 2532)));
        let (pt_x, pt_y) = map_ios_pixel_to_logical_points(
            193.0,
            924.0,
            (1170, 2532),
            Some("iPhone13,3"),
            Some(&runner_zero_corners),
        )
        .expect("logical point mapping");
        assert!(
            (pt_x - (193.0 / 3.0)).abs() < 0.01,
            "expected ~64.33pt, got {pt_x}"
        );
        assert!((pt_y - 308.0).abs() < 0.01, "expected 308.0pt, got {pt_y}");

        // 3. Even if an older runner reports legacy 320x480pt @3x (960x1440px), sanity guard
        //    prevents shrinking known 1170x2532 iPhone13,3 dimensions or distorting coordinate mapping.
        let legacy_compat_runner = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: Some(RunnerDimensions {
                width: 320,
                height: 480,
            }),
            screen_pixels: Some(RunnerDimensions {
                width: 960,
                height: 1440,
            }),
            scale: Some(3.0),
            product_type: Some("iPhone13,3".into()),
            display_corner_radius_px: Some(0.0),
            display_corner_radius_pt: Some(0.0),
        };
        assert!(is_legacy_ios_compat_runner_dims(&legacy_compat_runner));
        assert_eq!(
            resolve_ios_display_dimensions_px(Some("iPhone13,3"), Some(&legacy_compat_runner)),
            Some((1170, 2532))
        );
        let desc = build_ios_device_descriptor_with_transport(
            "00008101-000D0D9622B9003A",
            "iPhone 12 Pro",
            "node-mac",
            true,
            true,
            true,
            true,
            Some(&legacy_compat_runner),
        );
        assert_eq!(desc.width, 1170);
        assert_eq!(desc.height, 2532);
        assert_eq!(desc.display_corner_radii_px, Some([142.0; 4]));

        let (guarded_x, guarded_y) = map_ios_pixel_to_logical_points(
            193.0,
            924.0,
            (1170, 2532),
            Some("iPhone13,3"),
            Some(&legacy_compat_runner),
        )
        .expect("guarded logical point mapping");
        assert!(
            (guarded_x - (193.0 / 3.0)).abs() < 0.01 && (guarded_y - 308.0).abs() < 0.01,
            "legacy 320x480 runner must not shrink coordinate space: got ({guarded_x}, {guarded_y})"
        );
    }

    #[test]
    fn usbmuxd_legacy_40char_udid_network_and_usb_keeps_usb_and_marks_ready() {
        // Exact live macOS usbmuxd payload shape for iPhone 8 Plus (40-char legacy hex UDID)
        // where BOTH a Network entry (271) and a USB entry (270) exist for the same device.
        let list_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>DeviceList</key>
	<array>
		<dict>
			<key>DeviceID</key>
			<integer>271</integer>
			<key>MessageType</key>
			<string>Attached</string>
			<key>Properties</key>
			<dict>
				<key>ConnectionType</key>
				<string>Network</string>
				<key>DeviceID</key>
				<integer>271</integer>
				<key>SerialNumber</key>
				<string>c0242e3e55435f344b5e933ce3dc67988e07d4e0</string>
			</dict>
		</dict>
		<dict>
			<key>DeviceID</key>
			<integer>270</integer>
			<key>MessageType</key>
			<string>Attached</string>
			<key>Properties</key>
			<dict>
				<key>ConnectionSpeed</key>
				<integer>480000000</integer>
				<key>ConnectionType</key>
				<string>USB</string>
				<key>DeviceID</key>
				<integer>270</integer>
				<key>SerialNumber</key>
				<string>c0242e3e55435f344b5e933ce3dc67988e07d4e0</string>
				<key>UDID</key>
				<string>c0242e3e55435f344b5e933ce3dc67988e07d4e0</string>
			</dict>
		</dict>
	</array>
</dict>
</plist>"#;

        let usb_devices = parse_usbmux_usb_devices(list_xml);
        assert_eq!(usb_devices.len(), 1);
        assert_eq!(usb_devices[0].device_id, 270);
        assert_eq!(
            usb_devices[0].serial_number,
            "c0242e3e55435f344b5e933ce3dc67988e07d4e0"
        );
        assert_eq!(
            parse_usbmux_device_id(list_xml, "c0242e3e55435f344b5e933ce3dc67988e07d4e0"),
            Some(270)
        );

        // UDID canonicalization: 40-char legacy stays unhyphenated; 24-char modern gets hyphen.
        assert_eq!(
            canonicalize_ios_udid("c0242e3e55435f344b5e933ce3dc67988e07d4e0"),
            "c0242e3e55435f344b5e933ce3dc67988e07d4e0"
        );
        assert_eq!(
            canonicalize_ios_udid("00008101000D0D9622B9003A"),
            "00008101-000D0D9622B9003A"
        );
        assert_eq!(
            canonicalize_ios_udid("00008101-000D0D9622B9003A"),
            "00008101-000D0D9622B9003A"
        );

        // Even when xcdevice --timeout 1 completely OMITS the USB phone (only reporting an offline
        // iPhone 12 Pro), usbmuxd + lockdownd still discovers the USB iPhone 8 Plus as Ready!
        let xcdevice_missing_new_phone = r#"[
            {
                "identifier": "00008101-000D0D9622B9003A",
                "name": "詹平的iPhone",
                "platform": "com.apple.platform.iphoneos",
                "available": false,
                "simulator": false,
                "modelCode": "iPhone13,3",
                "interface": "usb"
            }
        ]"#;
        let mut ld = HashMap::new();
        ld.insert(
            normalize_udid("c0242e3e55435f344b5e933ce3dc67988e07d4e0"),
            LockdownDeviceMetadata {
                device_name: Some("詹平的iPhone 8 Plus".into()),
                product_type: Some("iPhone10,2".into()),
                product_version: Some("16.7.12".into()),
                device_class: Some("iPhone".into()),
            },
        );
        let merged = merge_macos_ios_discovery(&usb_devices, Some(xcdevice_missing_new_phone), &ld);
        assert_eq!(merged.len(), 2);
        let iphone8p = &merged[0];
        assert_eq!(iphone8p.udid, "c0242e3e55435f344b5e933ce3dc67988e07d4e0");
        assert_eq!(iphone8p.name, "詹平的iPhone 8 Plus");
        assert_eq!(iphone8p.model_code.as_deref(), Some("iPhone10,2"));
        assert!(iphone8p.usb_attached);
        assert!(iphone8p.effective_available);

        let desc = build_ios_device_descriptor_with_transport(
            &iphone8p.udid,
            &iphone8p.name,
            "node-mac",
            iphone8p.effective_available,
            iphone8p.usb_attached,
            true,
            true,
            None,
        );
        assert_eq!(desc.id, "ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0");
        assert_eq!(desc.state, ConnectionState::Ready);
        assert!(desc.capabilities.video_stream);
        assert!(desc.capabilities.screenshot_rgba);

        // The unplugged iPhone 12 Pro remains honestly Offline.
        let offline_12p = &merged[1];
        assert_eq!(offline_12p.udid, "00008101-000D0D9622B9003A");
        assert!(!offline_12p.usb_attached);
        assert!(!offline_12p.effective_available);
    }

    #[test]
    fn usbmuxd_usb_overrides_xcdevice_busy_preparing_available_false() {
        let usb_devices = vec![UsbmuxUsbDevice {
            device_id: 270,
            serial_number: "c0242e3e55435f344b5e933ce3dc67988e07d4e0".into(),
        }];
        let xcdevice_busy_json = r#"[
            {
                "identifier": "c0242e3e55435f344b5e933ce3dc67988e07d4e0",
                "name": "詹平的iPhone 8 Plus",
                "platform": "com.apple.platform.iphoneos",
                "available": false,
                "simulator": false,
                "modelCode": "iPhone10,2",
                "interface": "usb",
                "error": {
                    "code": -10,
                    "description": "is busy: Preparing 詹平的iPhone 8 Plus for development (100% completed)"
                }
            }
        ]"#;

        let merged =
            merge_macos_ios_discovery(&usb_devices, Some(xcdevice_busy_json), &HashMap::new());
        assert_eq!(merged.len(), 1);
        assert!(merged[0].usb_attached);
        assert!(merged[0].effective_available);
        assert_eq!(merged[0].name, "詹平的iPhone 8 Plus");
        assert_eq!(merged[0].model_code.as_deref(), Some("iPhone10,2"));
        assert!(
            merged[0]
                .xcdevice_busy_note
                .as_deref()
                .unwrap_or("")
                .contains("Preparing")
        );

        // Even if called directly with available=false, usb_attached=true MUST yield Ready + video_stream!
        let mut desc = build_ios_device_descriptor_with_transport(
            &merged[0].udid,
            &merged[0].name,
            "node-mac",
            false,
            true,
            true,
            true,
            None,
        );
        desc.display_corner_radii_px =
            resolve_ios_display_corner_radii_px(merged[0].model_code.as_deref(), None);
        if let Some((w, h)) =
            resolve_ios_display_dimensions_px(merged[0].model_code.as_deref(), None)
        {
            desc.width = w;
            desc.height = h;
        }
        assert_eq!(desc.state, ConnectionState::Ready);
        assert!(desc.capabilities.video_stream);
        assert_eq!(desc.width, 1080);
        assert_eq!(desc.height, 1920);
        assert_eq!(desc.display_corner_radii_px, Some([0.0; 4]));
    }

    #[test]
    fn iphone_plus_downsampled_3x_coordinates_and_square_corners() {
        // iPhone 8 Plus (iPhone10,2): Home-button rectangular screen, 414x736pt logical,
        // 1080x1920 physical / CoreMediaIO stream (@~2.6087x downsampled nativeScale).
        assert_eq!(
            ios_display_corner_radii_px_for_product_type("iPhone10,2"),
            Some([0.0; 4])
        );
        assert_eq!(
            ios_display_dimensions_px_for_product_type("iPhone10,2"),
            Some((1080, 1920))
        );
        let (pt_w, pt_h, native_scale) =
            ios_logical_screen_points_for_product_type("iPhone10,2").expect("iPhone10,2 metrics");
        assert_eq!((pt_w, pt_h), (414.0, 736.0));
        assert!((native_scale - (1080.0 / 414.0)).abs() < 1e-6);

        // Portrait 1080x1920 CoreMediaIO video -> exact 414x736pt logical space (NO 1.15x offset!).
        let (cx, cy) =
            map_ios_pixel_to_logical_points(540.0, 960.0, (1080, 1920), Some("iPhone10,2"), None)
                .expect("portrait center");
        assert!((cx - 207.0).abs() < 0.01, "expected 207.0pt, got {cx}");
        assert!((cy - 368.0).abs() < 0.01, "expected 368.0pt, got {cy}");

        // Landscape 1920x1080 -> 736x414pt logical space.
        let (lx, ly) =
            map_ios_pixel_to_logical_points(960.0, 540.0, (1920, 1080), Some("iPhone10,2"), None)
                .expect("landscape center");
        assert!((lx - 368.0).abs() < 0.01, "expected 368.0pt, got {lx}");
        assert!((ly - 207.0).abs() < 0.01, "expected 207.0pt, got {ly}");

        // Scale-only fallback (when product_type & screen_points absent) with nativeScale 1080/414
        // maps 1080x1920 -> 414x736pt with zero 1.15x drift.
        let scale_only_runner = RunnerHealth {
            ok: true,
            runner: Some("mgo-ios-xcuitest".into()),
            screen_points: None,
            screen_pixels: None,
            scale: Some(1080.0 / 414.0),
            product_type: None,
            display_corner_radius_px: None,
            display_corner_radius_pt: None,
        };
        let (sx, sy) = map_ios_pixel_to_logical_points(
            540.0,
            960.0,
            (1080, 1920),
            None,
            Some(&scale_only_runner),
        )
        .expect("scale-only center");
        assert!((sx - 207.0).abs() < 0.01, "expected 207.0pt, got {sx}");
        assert!((sy - 368.0).abs() < 0.01, "expected 368.0pt, got {sy}");
    }

    #[tokio::test]
    async fn lockdown_get_value_parses_xml_entities_rejects_errors_and_reads_framed_stream() {
        let ok_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
    <key>Key</key><string>DeviceName</string>
    <key>Request</key><string>GetValue</string>
    <key>Value</key><string>Zhanping&apos;s iPhone 8 &amp; Plus</string>
</dict></plist>"#;
        assert_eq!(
            parse_lockdown_get_value_string(ok_xml).as_deref(),
            Some("Zhanping's iPhone 8 & Plus")
        );

        let err_xml = r#"<plist version="1.0"><dict>
            <key>Error</key><string>InvalidHostID</string>
            <key>Request</key><string>GetValue</string>
        </dict></plist>"#;
        assert_eq!(parse_lockdown_get_value_string(err_xml), None);

        // Full framed async roundtrip over an in-memory duplex stream.
        let (mut client, mut server) = tokio::io::duplex(4096);
        let srv = tokio::spawn(async move {
            let mut hdr = [0u8; 4];
            server.read_exact(&mut hdr).await.unwrap();
            let req_len = u32::from_be_bytes(hdr) as usize;
            let mut req_buf = vec![0u8; req_len];
            server.read_exact(&mut req_buf).await.unwrap();
            let req_str = String::from_utf8(req_buf).unwrap();
            assert!(req_str.contains("<key>Key</key><string>ProductType</string>"));

            let resp = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Key</key><string>ProductType</string>
<key>Request</key><string>GetValue</string>
<key>Value</key><string>iPhone10,2</string>
</dict></plist>"#;
            let len_be = (resp.len() as u32).to_be_bytes();
            server.write_all(&len_be).await.unwrap();
            server.write_all(resp.as_bytes()).await.unwrap();
        });
        let val =
            lockdown_get_value_over_stream(&mut client, "ProductType", Duration::from_secs(1))
                .await;
        assert_eq!(val.as_deref(), Some("iPhone10,2"));
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn ios_runner_http_400_and_422_preserve_warm_pool_while_500_invalidates() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];

            // 1. 400 Bad Request (unsupported_key) on keep-alive connection
            let _ = sock.read(&mut buf).await.unwrap();
            let body_400 = r#"{"ok":false,"error":"unsupported_key"}"#;
            let resp_400 = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body_400}",
                body_400.len()
            );
            sock.write_all(resp_400.as_bytes()).await.unwrap();

            // 2. 422 Unprocessable Entity (xcuitest_failure) reused on SAME keep-alive socket!
            let _ = sock.read(&mut buf).await.unwrap();
            let body_422 =
                r#"{"ok":false,"error":"xcuitest_failure","detail":"No keyboard focus"}"#;
            let resp_422 = format!(
                "HTTP/1.1 422 Unprocessable Entity\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body_422}",
                body_422.len()
            );
            sock.write_all(resp_422.as_bytes()).await.unwrap();

            // 3. 500 Internal Server Error -> MUST invalidate the pool!
            let _ = sock.read(&mut buf).await.unwrap();
            let body_500 = r#"{"ok":false,"error":"internal"}"#;
            let resp_500 = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body_500}",
                body_500.len()
            );
            sock.write_all(resp_500.as_bytes()).await.unwrap();
        });

        let pool: RunnerConnPool<TcpStream> = RunnerConnPool::new();
        let udid = "00008101-POOL-4XX-TEST";
        let connect_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let make_conn = || {
            let c = Arc::clone(&connect_count);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                TcpStream::connect(addr)
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))
            }
        };

        // Request 1 -> HTTP 400 -> InvalidInput, pool remains warm & ready
        let (s1, b1) = pool
            .execute_request(
                udid,
                addr.port(),
                "POST",
                "/key",
                Some(br#"{"key":"bogus"}"#),
                Duration::from_secs(2),
                POOLED_CONN_MAX_IDLE,
                make_conn,
            )
            .await
            .unwrap();
        let err1 = pool
            .handle_http_status(udid, "/key", s1, &b1)
            .expect_err("400 must error");
        assert!(matches!(err1, BackendError::InvalidInput(m) if m.contains("unsupported_key")));
        assert!(
            pool.is_recently_ready(udid, 15_000),
            "HTTP 400 must NOT clear readiness"
        );
        assert!(
            pool.has_pooled_conn(udid),
            "HTTP 400 must NOT invalidate pooled keep-alive socket"
        );

        // Request 2 -> HTTP 422 -> Unavailable with real XCTIssue detail, pool STILL warm!
        let (s2, b2) = pool
            .execute_request(
                udid,
                addr.port(),
                "POST",
                "/text",
                Some(br#"{"text":"hi"}"#),
                Duration::from_secs(2),
                POOLED_CONN_MAX_IDLE,
                make_conn,
            )
            .await
            .unwrap();
        let err2 = pool
            .handle_http_status(udid, "/text", s2, &b2)
            .expect_err("422 must error");
        assert!(matches!(err2, BackendError::Unavailable(m) if m.contains("No keyboard focus")));
        assert!(
            pool.is_recently_ready(udid, 15_000),
            "HTTP 422 must NOT clear readiness"
        );
        assert!(
            pool.has_pooled_conn(udid),
            "HTTP 422 must NOT invalidate pooled keep-alive socket"
        );
        assert_eq!(
            connect_count.load(Ordering::SeqCst),
            1,
            "both requests must reuse the same single keep-alive socket"
        );

        // Request 3 -> HTTP 500 -> Unavailable AND invalidates pool + readiness!
        let (s3, b3) = pool
            .execute_request(
                udid,
                addr.port(),
                "POST",
                "/text",
                Some(br#"{"text":"hi"}"#),
                Duration::from_secs(2),
                POOLED_CONN_MAX_IDLE,
                make_conn,
            )
            .await
            .unwrap();
        let err3 = pool
            .handle_http_status(udid, "/text", s3, &b3)
            .expect_err("500 must error");
        assert!(matches!(err3, BackendError::Unavailable(_)));
        assert!(
            !pool.is_recently_ready(udid, 15_000),
            "HTTP 500 MUST clear readiness"
        );
        assert!(
            !pool.has_pooled_conn(udid),
            "HTTP 500 MUST invalidate pooled keep-alive socket"
        );

        server.await.unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[tokio::test]
    async fn ios_fast_inject_human_text_skips_health_when_recently_ready() {
        use std::sync::atomic::AtomicUsize;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let health_calls = Arc::new(AtomicUsize::new(0));
        let text_calls = Arc::new(AtomicUsize::new(0));
        let health_srv = Arc::clone(&health_calls);
        let text_srv = Arc::clone(&text_calls);

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /health") {
                    health_srv.fetch_add(1, Ordering::SeqCst);
                    r#"{"ok":true,"runner":"mgo-ios-xcuitest"}"#
                } else if req.starts_with("POST /text") {
                    text_srv.fetch_add(1, Ordering::SeqCst);
                    r#"{"ok":true,"action":"text"}"#
                } else {
                    r#"{"ok":false,"error":"not_found"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let backend = IosBackend::with_test_runner_url("node-ios-fast", format!("http://{addr}"));
        let dev_id = "ios:00008101-FAST-TEXT";

        // First call probes `/health` once (cold), then sends `/text`.
        backend
            .inject_human_text(dev_id, "你")
            .await
            .expect("first fast text ok");
        assert_eq!(health_calls.load(Ordering::SeqCst), 1);
        assert_eq!(text_calls.load(Ordering::SeqCst), 1);

        // Next two calls reuse `is_recently_ready(udid, 15_000)` -> ZERO extra `/health` calls!
        backend
            .inject_human_text(dev_id, "好")
            .await
            .expect("second fast text ok");
        backend
            .inject_human_text(dev_id, "123")
            .await
            .expect("third fast text ok");
        assert_eq!(
            health_calls.load(Ordering::SeqCst),
            1,
            "inject_human_text must skip /health round-trips while runner is recently ready"
        );
        assert_eq!(text_calls.load(Ordering::SeqCst), 3);

        server.await.unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "live read-only probe against locally attached physical USB iPhone"]
    async fn live_readonly_ios_backend_discover_probe() {
        let backend = IosBackend::new("node-live-probe");
        let t0 = std::time::Instant::now();
        let devs1 = backend.discover().await;
        let d1_ms = t0.elapsed().as_millis();
        let t1 = std::time::Instant::now();
        let devs2 = backend.discover().await;
        let d2_ms = t1.elapsed().as_millis();
        println!("discover_poll_1_ms={d1_ms} count={}", devs1.len());
        for d in &devs1 {
            println!(
                "  id={} name={:?} state={:?} video_stream={} screenshot_rgba={} dims={}x{} corners={:?} detail={:?}",
                d.id,
                d.name,
                d.state,
                d.capabilities.video_stream,
                d.capabilities.screenshot_rgba,
                d.width,
                d.height,
                d.display_corner_radii_px,
                d.detail
            );
        }
        println!("discover_poll_2_cached_ms={d2_ms} count={}", devs2.len());
        assert!(
            devs1
                .iter()
                .any(|d| d.state == ConnectionState::Ready && d.capabilities.video_stream),
            "expected at least one Ready USB iPhone with video_stream=true"
        );
    }
}
