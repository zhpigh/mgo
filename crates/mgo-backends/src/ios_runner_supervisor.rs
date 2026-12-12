//! Automatic macOS iOS XCUITest control runner supervisor (`MgoRunnerUITests`).
//!
//! When a physical iPhone is attached via USB on macOS and the on-device XCUITest control server
//! (default port `8187` over `/var/run/usbmuxd`) is not yet reachable, this supervisor:
//! 1. Locates a cached prebuilt `.xctestrun` bundle in `~/Library/Caches/mgo/ios-runner-dd/Build/Products/`
//!    for fast (~2-4s) `xcodebuild test-without-building` launches.
//! 2. If no cached `.xctestrun` exists yet (or source files changed), locates
//!    `ios-runner/MgoIosRunner.xcodeproj`, discovers the local Apple Development team ID and
//!    provisioning bundle IDs automatically, and runs `xcodebuild build-for-testing` ONCE into the
//!    persistent cache directory.
//! 3. Supervises one `xcodebuild` child process per connected UDID with `kill_on_drop(true)`,
//!    bounded backoff + actionable non-fatal diagnostics (never loop-spinning), and clean teardown
//!    on USB unplug or daemon shutdown so zero orphan `xcodebuild` processes remain.
//! 4. Supports opt-out via `MGO_IOS_AUTO_RUNNER=0` (or when `MGO_IOS_RUNNER_URL` is explicitly set).

use mgo_core::sha256_hex;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::ios::{
    DEFAULT_IOS_RUNNER_PORT, RunnerConnPool, RunnerHealth, UsbmuxTransport,
    build_usbmux_connect_plist, build_usbmux_list_devices_plist, parse_usbmux_device_id,
    parse_usbmux_result_code, read_bounded_http_response, sleep_or_shutdown,
    usbmux_rpc_with_timeout,
};
#[cfg(target_os = "macos")]
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::process::Stdio;
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(target_os = "macos")]
use tokio::net::UnixStream;
#[cfg(target_os = "macos")]
use tokio::process::{Child, Command};
#[cfg(target_os = "macos")]
use tokio::sync::{Mutex, watch};
#[cfg(target_os = "macos")]
use tokio::time::{sleep, timeout};
#[cfg(target_os = "macos")]
use tracing::{debug, info, warn};

/// Environment variable to opt out of automatic iOS XCUITest runner supervision (`0`/`false`/`no`/`off`).
pub const ENV_IOS_AUTO_RUNNER: &str = "MGO_IOS_AUTO_RUNNER";
/// Environment variable pointing explicitly to `ios-runner/MgoIosRunner.xcodeproj` (or its parent dir).
pub const ENV_IOS_RUNNER_PROJECT: &str = "MGO_IOS_RUNNER_PROJECT";
/// Environment variable overriding the persistent DerivedData cache directory.
pub const ENV_IOS_RUNNER_CACHE_DIR: &str = "MGO_IOS_RUNNER_CACHE_DIR";
/// Environment variable overriding the Apple Development Team ID for signing.
pub const ENV_IOS_DEVELOPMENT_TEAM: &str = "MGO_IOS_DEVELOPMENT_TEAM";
/// Environment variable overriding the host app bundle identifier (`MGO_HOST_BUNDLE_ID`).
pub const ENV_IOS_HOST_BUNDLE_ID: &str = "MGO_HOST_BUNDLE_ID";
/// Environment variable overriding the UI test runner bundle identifier (`MGO_RUNNER_BUNDLE_ID`).
pub const ENV_IOS_RUNNER_BUNDLE_ID: &str = "MGO_RUNNER_BUNDLE_ID";

/// Xcode scheme name inside `ios-runner/MgoIosRunner.xcodeproj`.
pub const IOS_RUNNER_SCHEME: &str = "MgoRunnerUITests";
/// Exact `-only-testing` test identifier matching `MgoRunnerServer.swift`.
pub const IOS_RUNNER_ONLY_TESTING: &str =
    "MgoRunnerUITests/MgoRunnerServerTests/testRunMgoControlServer";
/// Fingerprint file stored inside the DerivedData cache dir to detect `ios-runner/` source updates.
pub const SOURCE_FINGERPRINT_FILE: &str = ".mgo-runner-source.hash";

/// Default maximum consecutive transient launch failures before long cooldown (prevents spin loops).
pub const DEFAULT_SUPERVISOR_MAX_FAST_ATTEMPTS: u32 = 4;
/// Default initial backoff for transient launch failures (3s).
pub const DEFAULT_SUPERVISOR_INITIAL_BACKOFF: Duration = Duration::from_secs(3);
/// Default maximum transient backoff cap (30s).
pub const DEFAULT_SUPERVISOR_MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Cooldown when user action is required on the host or iPhone (60s; cleared on USB unplug/replug).
pub const DEFAULT_ACTION_REQUIRED_COOLDOWN: Duration = Duration::from_secs(60);
/// Cooldown when the iPhone screen is locked (15s; quick recovery after unlock).
pub const DEFAULT_DEVICE_LOCKED_COOLDOWN: Duration = Duration::from_secs(15);
/// Cooldown after exhausting consecutive transient attempts (120s).
pub const DEFAULT_EXHAUSTED_COOLDOWN: Duration = Duration::from_secs(120);

/// Returns `true` when automatic iOS XCUITest runner supervision is enabled by environment config.
///
/// Explicitly disabled when:
/// - `MGO_IOS_RUNNER_URL` is non-empty (caller configured an explicit runner endpoint), or
/// - `MGO_IOS_AUTO_RUNNER` is set to `"0"`, `"false"`, `"no"`, or `"off"` (case-insensitive).
pub fn is_auto_runner_enabled_from_env(auto_env: Option<&str>, url_override: Option<&str>) -> bool {
    if url_override.is_some_and(|u| !u.trim().is_empty()) {
        return false;
    }
    !auto_env.is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// Evaluates process environment variables to determine if automatic runner supervision is active.
pub fn is_auto_runner_enabled() -> bool {
    let auto_env = std::env::var(ENV_IOS_AUTO_RUNNER).ok();
    let url_override = std::env::var("MGO_IOS_RUNNER_URL").ok();
    is_auto_runner_enabled_from_env(auto_env.as_deref(), url_override.as_deref())
}

/// Resolves the persistent DerivedData cache directory for prebuilt iOS runner `.xctestrun` products.
///
/// Priority:
/// 1. `MGO_IOS_RUNNER_CACHE_DIR` override
/// 2. `~/Library/Caches/mgo/ios-runner-dd`
/// 3. `<temp_dir>/mgo-ios-runner-dd` fallback when `HOME` is unset
pub fn default_ios_runner_cache_dir(home: Option<&str>, override_dir: Option<&str>) -> PathBuf {
    if let Some(ov) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(ov);
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h)
            .join("Library")
            .join("Caches")
            .join("mgo")
            .join("ios-runner-dd");
    }
    std::env::temp_dir().join("mgo-ios-runner-dd")
}

/// Resolves the active cache directory from the current process environment.
pub fn resolve_ios_runner_cache_dir() -> PathBuf {
    let home = std::env::var("HOME").ok();
    let override_dir = std::env::var(ENV_IOS_RUNNER_CACHE_DIR).ok();
    default_ios_runner_cache_dir(home.as_deref(), override_dir.as_deref())
}

/// Resolves an isolated per-UDID `-derivedDataPath` under `<cache_dir>/runs/<normalized_udid>`
/// for `xcodebuild test-without-building` so multiple simultaneously plugged iPhones never collide
/// on shared DerivedData `Logs/Test` locks while still sharing the prebuilt `.xctestrun` bundle.
pub fn runner_session_derived_data_dir(cache_dir: &Path, udid: &str) -> PathBuf {
    let norm = normalize_udid_local(udid);
    let safe_key: String = norm
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(64)
        .collect();
    let leaf = if safe_key.is_empty() {
        "default".to_string()
    } else {
        safe_key
    };
    cache_dir.join("runs").join(leaf)
}

/// Locates the newest device (`iphoneos`) `.xctestrun` manifest inside `<cache_dir>/Build/Products/`.
///
/// Prefers physical `iphoneos` manifests over `iphonesimulator`, breaking ties by most recent mtime.
pub fn find_cached_xctestrun(cache_dir: &Path) -> Option<PathBuf> {
    let products_dir = cache_dir.join("Build").join("Products");
    let entries = std::fs::read_dir(&products_dir).ok()?;

    let mut candidates: Vec<(bool, std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".xctestrun") {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.contains("iphonesimulator") {
            continue;
        }
        let is_device = lower.contains("iphoneos");
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        candidates.push((is_device, mtime, path));
    }

    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    candidates.into_iter().next().map(|(_, _, p)| p)
}

fn is_valid_xcodeproj(path: &Path) -> bool {
    path.is_dir() && path.join("project.pbxproj").is_file()
}

fn resolve_xcodeproj_candidate(hint: &Path) -> Option<PathBuf> {
    if is_valid_xcodeproj(hint) {
        return Some(hint.to_path_buf());
    }
    let direct = hint.join("MgoIosRunner.xcodeproj");
    if is_valid_xcodeproj(&direct) {
        return Some(direct);
    }
    let nested = hint.join("ios-runner").join("MgoIosRunner.xcodeproj");
    if is_valid_xcodeproj(&nested) {
        return Some(nested);
    }
    None
}

/// Searches explicit override, executable bundle/repo ancestors, working directory, and optional
/// compile-time manifest directory to locate `ios-runner/MgoIosRunner.xcodeproj`.
pub fn find_ios_runner_project_from_hints(
    env_override: Option<&Path>,
    exe_path: Option<&Path>,
    cwd: Option<&Path>,
    manifest_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(ov) = env_override
        && let Some(found) = resolve_xcodeproj_candidate(ov)
    {
        return Some(found);
    }

    if let Some(exe) = exe_path
        && let Some(exe_dir) = exe.parent()
    {
        // Inside macOS `.app` bundle: `Contents/MacOS/mgo` -> `Contents/Resources/ios-runner/...`
        if let Some(contents_dir) = exe_dir.parent() {
            let resources = contents_dir.join("Resources");
            if let Some(found) = resolve_xcodeproj_candidate(&resources) {
                return Some(found);
            }
        }
        // Binary inside `target/{debug,release}/` or adjacent to repo root
        let mut cur = Some(exe_dir);
        for _ in 0..5 {
            if let Some(dir) = cur {
                if let Some(found) = resolve_xcodeproj_candidate(dir) {
                    return Some(found);
                }
                cur = dir.parent();
            } else {
                break;
            }
        }
    }

    if let Some(dir) = cwd {
        let mut cur = Some(dir);
        for _ in 0..4 {
            if let Some(d) = cur {
                if let Some(found) = resolve_xcodeproj_candidate(d) {
                    return Some(found);
                }
                cur = d.parent();
            } else {
                break;
            }
        }
    }

    if let Some(mdir) = manifest_dir {
        let mut cur = Some(mdir);
        for _ in 0..4 {
            if let Some(d) = cur {
                if let Some(found) = resolve_xcodeproj_candidate(d) {
                    return Some(found);
                }
                cur = d.parent();
            } else {
                break;
            }
        }
    }

    None
}

/// Locates `ios-runner/MgoIosRunner.xcodeproj` from the current process environment and paths.
pub fn find_ios_runner_project() -> Option<PathBuf> {
    let env_override = std::env::var(ENV_IOS_RUNNER_PROJECT)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let exe_path = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    find_ios_runner_project_from_hints(
        env_override.as_deref(),
        exe_path.as_deref(),
        cwd.as_deref(),
        Some(manifest_dir.as_path()),
    )
}

const MAX_RUNNER_SOURCE_HASH_DEPTH: usize = 16;

fn is_regular_non_symlink_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
        .unwrap_or(false)
}

fn is_regular_non_symlink_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
        .unwrap_or(false)
}

fn collect_source_files_recursive(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_RUNNER_SOURCE_HASH_DEPTH || !is_regular_non_symlink_dir(dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with('.')
        {
            continue;
        }
        if ft.is_dir() {
            collect_source_files_recursive(&path, depth + 1, out);
        } else if ft.is_file() {
            out.push(path);
        }
    }
}

/// Computes a deterministic SHA-256 content hash over all `ios-runner/` source files
/// (`project.yml`, `project.pbxproj`, `MgoHostApp/**`, `MgoRunnerUITests/**`) so any edit to
/// `MgoRunnerServer.swift`, `MgoHostApp/Info.plist`, `project.yml`, or `project.pbxproj`
/// automatically invalidates the cached `.xctestrun` and triggers a clean rebuild.
///
/// Strictly skips all symlinks and caps directory traversal depth (`MAX_RUNNER_SOURCE_HASH_DEPTH`)
/// to prevent symlink escape outside `ios-runner/` or symlink-cycle stack overflows.
pub fn compute_ios_runner_source_fingerprint(project_path: &Path) -> Option<String> {
    let runner_dir = project_path.parent()?;
    let mut files: Vec<PathBuf> = Vec::new();

    let project_yml = runner_dir.join("project.yml");
    if is_regular_non_symlink_file(&project_yml) {
        files.push(project_yml);
    }
    if is_regular_non_symlink_dir(project_path) {
        let pbxproj = project_path.join("project.pbxproj");
        if is_regular_non_symlink_file(&pbxproj) {
            files.push(pbxproj);
        }
    }
    collect_source_files_recursive(&runner_dir.join("MgoHostApp"), 0, &mut files);
    collect_source_files_recursive(&runner_dir.join("MgoRunnerUITests"), 0, &mut files);

    if files.is_empty() {
        return None;
    }

    let mut normalized: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|p| {
            let rel = p.strip_prefix(runner_dir).unwrap_or(&p);
            let rel_key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            (rel_key, p)
        })
        .collect();
    normalized.sort_by(|a, b| a.0.cmp(&b.0));
    normalized.dedup_by(|a, b| a.0 == b.0);

    let mut combined = Vec::new();
    for (rel_key, file) in &normalized {
        let bytes = std::fs::read(file).ok()?;
        combined.extend_from_slice(rel_key.as_bytes());
        combined.push(0);
        combined.extend_from_slice(bytes.len().to_string().as_bytes());
        combined.push(0);
        combined.extend_from_slice(&bytes);
        combined.push(b'\n');
    }
    Some(sha256_hex(&combined))
}

/// Checks whether a cached `.xctestrun` is still fresh with respect to `project_path` sources.
///
/// - When `project_path` is `None` (standalone packaged binary with no `ios-runner/` source dir),
///   returns `true` so any prebuilt cached `.xctestrun` is reused.
/// - When `project_path` is present and readable, ONLY returns `true` if `.mgo-runner-source.hash`
///   exists inside `cache_dir` and matches the current source hash; missing or mismatched stamps
///   invalidate the cache so `xcodebuild build-for-testing` refreshes the bundle automatically.
pub fn is_cached_xctestrun_fresh(cache_dir: &Path, project_path: Option<&Path>) -> bool {
    let Some(project) = project_path else {
        return true;
    };
    let Some(current) = compute_ios_runner_source_fingerprint(project) else {
        return true;
    };
    let fp_path = cache_dir.join(SOURCE_FINGERPRINT_FILE);
    let Ok(stored) = std::fs::read_to_string(&fp_path) else {
        return false;
    };
    stored.trim() == current
}

/// Extracted metadata from an Apple `.mobileprovision` CMS-signed XML plist blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobileProvisionInfo {
    pub team_id: String,
    pub application_identifier: String,
    pub expiration_date: Option<String>,
    pub provisioned_devices: Vec<String>,
}

/// Resolved Xcode automatic signing coordinates for `xcodebuild build-for-testing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerSigningConfig {
    pub team_id: String,
    pub host_bundle_id: String,
    pub runner_bundle_id: String,
}

fn is_valid_apple_team_id(candidate: &str) -> bool {
    let s = candidate.trim();
    s.len() == 10
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn extract_tag_slice<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

fn extract_plist_string_after_key<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("<key>{key}</key>");
    let idx = xml.find(&needle)? + needle.len();
    extract_tag_slice(&xml[idx..], "string")
}

fn extract_plist_date_after_key<'a>(xml: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("<key>{key}</key>");
    let idx = xml.find(&needle)? + needle.len();
    extract_tag_slice(&xml[idx..], "date")
}

fn extract_plist_string_array_after_key(xml: &str, key: &str) -> Vec<String> {
    let needle = format!("<key>{key}</key>");
    let Some(idx) = xml.find(&needle) else {
        return Vec::new();
    };
    let rest = &xml[idx + needle.len()..];
    let Some(arr_start) = rest.find("<array>") else {
        return Vec::new();
    };
    let after_open = &rest[arr_start + "<array>".len()..];
    let Some(arr_end) = after_open.find("</array>") else {
        return Vec::new();
    };
    let mut slice = &after_open[..arr_end];
    let mut out = Vec::new();
    while let Some(open) = slice.find("<string>") {
        let after = &slice[open + "<string>".len()..];
        let Some(close) = after.find("</string>") else {
            break;
        };
        let val = after[..close].trim();
        if !val.is_empty() {
            out.push(val.to_string());
        }
        slice = &after[close + "</string>".len()..];
    }
    out
}

/// Parses an embedded XML plist from a raw `.mobileprovision` file without calling external tools.
pub fn parse_mobileprovision_bytes(raw: &[u8]) -> Option<MobileProvisionInfo> {
    let start = raw.windows(5).position(|w| w == b"<?xml")?;
    let end_rel = raw[start..].windows(8).position(|w| w == b"</plist>")?;
    let xml_bytes = &raw[start..start + end_rel + 8];
    let xml = std::str::from_utf8(xml_bytes).ok()?;

    let team_id = extract_plist_string_array_after_key(xml, "TeamIdentifier")
        .into_iter()
        .find(|t| is_valid_apple_team_id(t))?;
    let application_identifier =
        extract_plist_string_after_key(xml, "application-identifier")?.to_string();
    let expiration_date = extract_plist_date_after_key(xml, "ExpirationDate").map(str::to_string);
    let provisioned_devices = extract_plist_string_array_after_key(xml, "ProvisionedDevices");

    Some(MobileProvisionInfo {
        team_id,
        application_identifier,
        expiration_date,
        provisioned_devices,
    })
}

/// Extracts the Apple Development Team ID (`OU=<10-char>`) from `openssl x509 -noout -subject`.
///
/// Supports both comma-separated (`subject=UID=..., CN=..., OU=356AA8M2D4, O=...`) and
/// slash-separated (`subject=/UID=.../OU=356AA8M2D4/O=...`) OpenSSL output formats.
pub fn parse_certificate_subject_team_id(openssl_subject: &str) -> Option<String> {
    for line in openssl_subject.lines() {
        let trimmed = line.trim();
        let body = trimmed.strip_prefix("subject=").unwrap_or(trimmed);
        for part in body.split([',', '/']) {
            let kv = part.trim();
            if let Some(val) = kv.strip_prefix("OU=").or_else(|| kv.strip_prefix("ou=")) {
                let candidate = val.trim();
                if is_valid_apple_team_id(candidate) {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    None
}

/// Fallback parser for `security find-identity -v -p codesigning` output when certificate `OU=`
/// inspection is unavailable. Prefers `"Apple Development:"` identities.
pub fn parse_codesigning_identity_team_fallback(security_output: &str) -> Option<String> {
    let mut fallback: Option<String> = None;
    for line in security_output.lines() {
        let is_apple_dev =
            line.contains("Apple Development:") || line.contains("iPhone Developer:");
        if !is_apple_dev && !line.contains("Developer") {
            continue;
        }
        // Look for trailing `(TEAMID)` inside the quoted identity string.
        if let Some(open) = line.rfind('(')
            && let Some(close_rel) = line[open + 1..].find(')')
        {
            let candidate = line[open + 1..open + 1 + close_rel].trim();
            if is_valid_apple_team_id(candidate) {
                if is_apple_dev {
                    return Some(candidate.to_string());
                }
                if fallback.is_none() {
                    fallback = Some(candidate.to_string());
                }
            }
        }
    }
    fallback
}

/// Parses an explicit `DEVELOPMENT_TEAM = XXXXXXXXXX;` setting from `project.pbxproj` if present.
pub fn parse_pbxproj_development_team(pbxproj: &str) -> Option<String> {
    for line in pbxproj.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("DEVELOPMENT_TEAM") {
            let val = rest
                .trim_start()
                .strip_prefix('=')?
                .trim()
                .trim_end_matches(';')
                .trim()
                .trim_matches('"');
            if is_valid_apple_team_id(val) {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn normalize_udid_local(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Resolves `(team_id, host_bundle_id, runner_bundle_id)` deterministically from env overrides,
/// discovered `.mobileprovision` profiles, certificate `OU=`, codesigning identity fallback, and
/// `project.pbxproj`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_signing_config_from_sources(
    target_udid: &str,
    env_team: Option<&str>,
    env_host_bundle: Option<&str>,
    env_runner_bundle: Option<&str>,
    profiles: &[MobileProvisionInfo],
    cert_ou_team: Option<&str>,
    identity_fallback_team: Option<&str>,
    pbxproj_team: Option<&str>,
) -> Option<RunnerSigningConfig> {
    let target_norm = normalize_udid_local(target_udid);

    // Score profiles: prefer profiles explicitly provisioning `target_udid` and matching mgo iosrunner.
    let mut matched_team: Option<String> = None;
    let mut matched_host_bundle: Option<String> = None;
    let mut matched_runner_bundle: Option<String> = None;
    let mut best_host_score: u8 = 0;
    let mut best_runner_score: u8 = 0;

    let preferred_team = env_team
        .map(str::trim)
        .filter(|s| is_valid_apple_team_id(s))
        .map(str::to_string)
        .or_else(|| {
            cert_ou_team
                .map(str::trim)
                .filter(|s| is_valid_apple_team_id(s))
                .map(str::to_string)
        });

    for prof in profiles {
        if let Some(ref want_team) = preferred_team
            && prof.team_id != *want_team
        {
            continue;
        }
        let prefix = format!("{}.", prof.team_id);
        let Some(bundle_id) = prof.application_identifier.strip_prefix(&prefix) else {
            continue;
        };
        let has_udid = prof
            .provisioned_devices
            .iter()
            .any(|d| normalize_udid_local(d) == target_norm);
        let base_score: u8 = if has_udid { 2 } else { 1 };

        if bundle_id.ends_with(".mgo.iosrunner.host") && base_score > best_host_score {
            best_host_score = base_score;
            matched_host_bundle = Some(bundle_id.to_string());
            if matched_team.is_none() || has_udid {
                matched_team = Some(prof.team_id.clone());
            }
        } else if let Some(stripped) = bundle_id.strip_suffix(".xctrunner")
            && stripped.ends_with(".mgo.iosrunner.uitests")
            && base_score > best_runner_score
        {
            best_runner_score = base_score;
            matched_runner_bundle = Some(stripped.to_string());
            if matched_team.is_none() || has_udid {
                matched_team = Some(prof.team_id.clone());
            }
        }
    }

    let team_id = preferred_team
        .or(matched_team)
        .or_else(|| {
            profiles
                .iter()
                .find(|p| {
                    p.provisioned_devices
                        .iter()
                        .any(|d| normalize_udid_local(d) == target_norm)
                })
                .map(|p| p.team_id.clone())
        })
        .or_else(|| {
            pbxproj_team
                .map(str::trim)
                .filter(|s| is_valid_apple_team_id(s))
                .map(str::to_string)
        })
        .or_else(|| {
            identity_fallback_team
                .map(str::trim)
                .filter(|s| is_valid_apple_team_id(s))
                .map(str::to_string)
        })?;

    let team_lower = team_id.to_ascii_lowercase();
    let host_bundle_id = env_host_bundle
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(matched_host_bundle)
        .unwrap_or_else(|| format!("com.mgo.team{team_lower}.iosrunner.host"));
    let runner_bundle_id = env_runner_bundle
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(matched_runner_bundle)
        .unwrap_or_else(|| format!("com.mgo.team{team_lower}.iosrunner.uitests"));

    Some(RunnerSigningConfig {
        team_id,
        host_bundle_id,
        runner_bundle_id,
    })
}

/// Classification of an `xcodebuild` build/launch failure for bounded backoff & user diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerFailureKind {
    /// Transient transport/USB/CoreDevice error eligible for bounded exponential retry.
    Transient,
    /// Cached `.xctestrun` is corrupt, missing artifacts, or has an expired/mismatched signature.
    NeedsRebuild,
    /// iPhone screen is locked; wait briefly and retry after unlock.
    DeviceLocked,
    /// Requires user action (Xcode missing, Developer Mode off, untrusted developer cert, signing).
    ActionRequired,
}

/// Bilingual actionable hint surfaced when iOS `automationmode-writer` / `testmanagerd` is
/// waiting for on-device Automation Mode / UI Automation confirmation.
pub const AUTOMATION_MODE_ACTION_HINT: &str = "Unlock iPhone and approve Automation Mode (请在 iPhone 屏幕上确认自动化模式或在 设置 -> 开发者 -> 启用 UI 自动化 中开启)";

/// Classifies captured `xcodebuild` output into a bounded failure kind and a concise, redacted
/// single-line diagnostic suitable for `DeviceDescriptor.detail` and logs.
pub fn classify_xcodebuild_diagnostic(output: &str) -> (RunnerFailureKind, String) {
    let lower = output.to_ascii_lowercase();

    if lower.contains("developer mode is disabled")
        || lower.contains("enable developer mode")
        || lower.contains("developer mode") && lower.contains("disabled")
    {
        return (
            RunnerFailureKind::ActionRequired,
            "Enable Developer Mode on iPhone (Settings -> Privacy & Security -> Developer Mode)"
                .into(),
        );
    }

    if lower.contains("enabling automation mode")
        || lower.contains("automationmode-writer")
        || lower.contains("automation mode")
        || lower.contains("enable ui automation")
    {
        return (
            RunnerFailureKind::ActionRequired,
            AUTOMATION_MODE_ACTION_HINT.into(),
        );
    }

    if lower.contains("verify developer app")
        || lower.contains("not been explicitly trusted")
        || lower.contains("untrusted")
        || lower.contains("code signature has not been validated")
    {
        return (
            RunnerFailureKind::ActionRequired,
            "Trust developer certificate on iPhone (Settings -> General -> VPN & Device Management)"
                .into(),
        );
    }

    if lower.contains("device is locked")
        || lower.contains("passcode")
        || lower.contains("unlock the device")
        || lower.contains("locked") && lower.contains("unlock")
    {
        return (
            RunnerFailureKind::DeviceLocked,
            "Unlock iPhone screen so the XCUITest control runner can start".into(),
        );
    }

    if (lower.contains("is busy:") && lower.contains("preparing"))
        || (lower.contains("preparing") && lower.contains("for development"))
        || lower.contains("making the device ready for development")
    {
        return (
            RunnerFailureKind::Transient,
            "iPhone is preparing for development in Xcode; retrying automatically".into(),
        );
    }

    if lower.contains("provisioning profile") && lower.contains("expired")
        || lower.contains("a valid provisioning profile for this executable was not found")
        || lower.contains("doesn't include the currently selected device")
        || lower.contains("does not include the currently selected device")
        || lower.contains("is not included in the provisioning profile")
        || (lower.contains("unable to install")
            && (lower.contains("provisioning") || lower.contains("code signature")))
        || lower.contains("failed to load the test bundle")
        || lower.contains("xctestrun")
            && (lower.contains("does not exist") || lower.contains("missing"))
        || lower.contains("no such file or directory") && lower.contains("mgorunneruitests")
    {
        return (
            RunnerFailureKind::NeedsRebuild,
            "Cached iOS XCUITest runner bundle is stale, expired, or missing this iPhone's provisioning profile; rebuilding once".into(),
        );
    }

    if lower.contains("no signing certificate")
        || lower.contains("requires a development team")
        || lower.contains("no profiles for")
        || lower.contains("code signing is required")
        || lower.contains("automatic signing is unable to resolve")
    {
        return (
            RunnerFailureKind::ActionRequired,
            "Xcode code signing/provisioning failed; sign in to Xcode -> Settings -> Accounts or set MGO_IOS_DEVELOPMENT_TEAM".into(),
        );
    }

    let last_err = output
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| {
            !l.is_empty()
                && (l.contains("error:")
                    || l.contains("ERROR")
                    || l.contains("FAILED")
                    || l.contains("Testing failed"))
        })
        .or_else(|| output.lines().rev().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("xcodebuild exited unexpectedly");

    let concise: String = last_err.chars().take(200).collect();
    (
        RunnerFailureKind::Transient,
        format!("iOS XCUITest runner exited ({concise})"),
    )
}

/// Deterministic bounded backoff policy for automatic iOS XCUITest runner supervision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorBackoffPolicy {
    pub max_fast_attempts: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub device_locked_cooldown: Duration,
    pub action_required_cooldown: Duration,
    pub exhausted_cooldown: Duration,
}

impl Default for SupervisorBackoffPolicy {
    fn default() -> Self {
        Self {
            max_fast_attempts: DEFAULT_SUPERVISOR_MAX_FAST_ATTEMPTS,
            initial_backoff: DEFAULT_SUPERVISOR_INITIAL_BACKOFF,
            max_backoff: DEFAULT_SUPERVISOR_MAX_BACKOFF,
            device_locked_cooldown: DEFAULT_DEVICE_LOCKED_COOLDOWN,
            action_required_cooldown: DEFAULT_ACTION_REQUIRED_COOLDOWN,
            exhausted_cooldown: DEFAULT_EXHAUSTED_COOLDOWN,
        }
    }
}

/// Pure, deterministic per-UDID backoff state machine ensuring zero infinite spin loops.
#[derive(Debug, Clone)]
pub struct SupervisorBackoffState {
    policy: SupervisorBackoffPolicy,
    consecutive_failures: u32,
    rebuilt_once: bool,
    needs_rebuild: bool,
    next_retry_at: Option<Instant>,
    last_diag: Option<String>,
}

impl SupervisorBackoffState {
    pub fn new(policy: SupervisorBackoffPolicy) -> Self {
        Self {
            policy,
            consecutive_failures: 0,
            rebuilt_once: false,
            needs_rebuild: false,
            next_retry_at: None,
            last_diag: None,
        }
    }

    pub fn can_attempt_at(&self, now: Instant) -> bool {
        self.next_retry_at.is_none_or(|t| now >= t)
    }

    pub fn take_needs_rebuild(&mut self) -> bool {
        let v = self.needs_rebuild;
        self.needs_rebuild = false;
        v
    }

    pub fn last_diagnostic(&self) -> Option<&str> {
        self.last_diag.as_deref()
    }

    pub fn set_diagnostic(&mut self, diag: impl Into<String>) {
        self.last_diag = Some(diag.into());
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Resets failure counters once the runner has proven healthy via `/health`.
    pub fn record_healthy(&mut self) {
        self.consecutive_failures = 0;
        self.rebuilt_once = false;
        self.needs_rebuild = false;
        self.next_retry_at = None;
        self.last_diag = None;
    }

    /// Records a failure and computes the bounded next-retry delay.
    pub fn record_failure(
        &mut self,
        kind: RunnerFailureKind,
        diag: impl Into<String>,
        now: Instant,
    ) -> Duration {
        self.last_diag = Some(diag.into());
        let delay = match kind {
            RunnerFailureKind::NeedsRebuild if !self.rebuilt_once => {
                self.rebuilt_once = true;
                self.needs_rebuild = true;
                Duration::from_secs(1)
            }
            RunnerFailureKind::DeviceLocked => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.policy.device_locked_cooldown
            }
            RunnerFailureKind::ActionRequired => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.policy.action_required_cooldown
            }
            RunnerFailureKind::Transient | RunnerFailureKind::NeedsRebuild => {
                let attempt = self.consecutive_failures;
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                if attempt >= self.policy.max_fast_attempts {
                    self.policy.exhausted_cooldown
                } else {
                    let factor = 1u32 << attempt.min(16);
                    self.policy
                        .initial_backoff
                        .saturating_mul(factor)
                        .min(self.policy.max_backoff)
                }
            }
        };
        self.next_retry_at = Some(now + delay);
        delay
    }
}

#[cfg(target_os = "macos")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerPhase {
    Idle,
    Building,
    Launching,
    Running,
}

#[cfg(target_os = "macos")]
struct RunnerSlotInner {
    phase: RunnerPhase,
    backoff: SupervisorBackoffState,
    active_task: Option<tokio::task::JoinHandle<()>>,
    shutdown_tx: watch::Sender<bool>,
}

#[cfg(target_os = "macos")]
struct RunnerSlot {
    inner: std::sync::Mutex<RunnerSlotInner>,
    child: Arc<Mutex<Option<Child>>>,
}

#[cfg(target_os = "macos")]
impl RunnerSlot {
    fn new() -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            inner: std::sync::Mutex::new(RunnerSlotInner {
                phase: RunnerPhase::Idle,
                backoff: SupervisorBackoffState::new(SupervisorBackoffPolicy::default()),
                active_task: None,
                shutdown_tx,
            }),
            child: Arc::new(Mutex::new(None)),
        }
    }
}

/// Per-UDID automatic supervisor for the Apple XCUITest control runner on macOS.
///
/// Safety & lifecycle guarantees:
/// - Outer `slots` lock is a synchronous `std::sync::Mutex` never held across `.await`.
/// - Concurrent builds across multiple plugged-in iPhones serialize behind `build_lock` so
///   `xcodebuild build-for-testing` runs once into `~/Library/Caches/mgo/ios-runner-dd`.
/// - Every spawned `xcodebuild` child uses `kill_on_drop(true)` AND explicit graceful teardown
///   (`POST /shutdown` + `SIGTERM` + bounded wait + `SIGKILL`) on USB unplug, daemon shutdown,
///   and `Drop`, leaving zero orphan `xcodebuild` processes.
#[cfg(target_os = "macos")]
pub struct IosRunnerSupervisor {
    slots: Arc<std::sync::Mutex<HashMap<String, Arc<RunnerSlot>>>>,
    build_lock: Arc<Mutex<()>>,
}

#[cfg(target_os = "macos")]
impl Default for IosRunnerSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
impl IosRunnerSupervisor {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(std::sync::Mutex::new(HashMap::new())),
            build_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Returns a concise, redacted status or diagnostic string for `udid` when the runner is
    /// building, launching, or waiting on user action.
    pub fn diagnostic(&self, udid: &str) -> Option<String> {
        let slot = {
            let map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.get(udid).cloned()
        }?;
        let guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(diag) = guard.backoff.last_diagnostic() {
            return Some(diag.to_string());
        }
        match guard.phase {
            RunnerPhase::Building => Some(
                "building Apple XCUITest control runner (first-time setup into ~/Library/Caches/mgo/ios-runner-dd)".into(),
            ),
            RunnerPhase::Launching => {
                Some("launching Apple XCUITest control runner on port 8187".into())
            }
            RunnerPhase::Running | RunnerPhase::Idle => None,
        }
    }

    /// Non-blocking trigger called when a USB-attached iPhone is discovered or opened and port
    /// `runner_port` is not yet reachable. Safe to call on every `discover()` poll.
    pub fn ensure_started(
        &self,
        udid: &str,
        runner_port: u16,
        pool: RunnerConnPool<UsbmuxTransport>,
    ) {
        if !is_auto_runner_enabled() {
            return;
        }
        let slot = {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Arc::clone(
                map.entry(udid.to_string())
                    .or_insert_with(|| Arc::new(RunnerSlot::new())),
            )
        };

        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Already supervised by a live task for this UDID.
        if guard
            .active_task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            return;
        }

        let now = Instant::now();
        if !guard.backoff.can_attempt_at(now) {
            return;
        }

        let force_rebuild = guard.backoff.take_needs_rebuild();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        guard.shutdown_tx = shutdown_tx;
        guard.phase = RunnerPhase::Launching;

        let udid_owned = udid.to_string();
        let slot_c = Arc::clone(&slot);
        let build_lock_c = Arc::clone(&self.build_lock);
        let handle = tokio::spawn(async move {
            run_supervised_ios_runner(
                udid_owned,
                runner_port,
                force_rebuild,
                slot_c,
                build_lock_c,
                pool,
                shutdown_rx,
            )
            .await;
        });
        guard.active_task = Some(handle);
    }

    /// Gracefully stops any supervised runner whose normalized UDID is no longer attached via USB.
    pub async fn prune_absent_usb_udids(&self, usb_udids: &HashSet<String>) {
        let removed: Vec<(String, Arc<RunnerSlot>)> = {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let absent_keys: Vec<String> = map
                .keys()
                .filter(|k| !usb_udids.contains(&normalize_udid_local(k)))
                .cloned()
                .collect();
            absent_keys
                .into_iter()
                .filter_map(|k| map.remove(&k).map(|s| (k, s)))
                .collect()
        };

        for (udid, slot) in removed {
            info!(udid = %udid, "iPhone unplugged from USB; stopping supervised XCUITest runner");
            stop_slot_gracefully(&udid, slot).await;
        }
    }

    /// Gracefully stops ALL supervised iOS runners (called on daemon shutdown).
    pub async fn stop_all(&self) -> usize {
        let drained: Vec<(String, Arc<RunnerSlot>)> = {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.drain().collect()
        };
        let count = drained.len();
        for (udid, slot) in drained {
            stop_slot_gracefully(&udid, slot).await;
        }
        count
    }
}

#[cfg(target_os = "macos")]
impl Drop for IosRunnerSupervisor {
    fn drop(&mut self) {
        let slots: Vec<Arc<RunnerSlot>> = {
            let mut map = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.drain().map(|(_, s)| s).collect()
        };
        for slot in slots {
            if let Ok(mut guard) = slot.inner.lock() {
                guard.shutdown_tx.send_replace(true);
                if let Some(handle) = guard.active_task.take() {
                    handle.abort();
                }
            }
            if let Ok(mut child_guard) = slot.child.try_lock()
                && let Some(mut child) = child_guard.take()
            {
                let _ = child.start_kill();
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn stop_slot_gracefully(udid: &str, slot: Arc<RunnerSlot>) {
    let task_handle = {
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.shutdown_tx.send_replace(true);
        guard.phase = RunnerPhase::Idle;
        guard.active_task.take()
    };

    // Wait briefly for the supervisor task to send POST /shutdown + SIGTERM + wait().
    if let Some(handle) = task_handle {
        let mut handle = handle;
        if timeout(Duration::from_secs(3), &mut handle).await.is_err() {
            handle.abort();
        }
    }

    // Safety net: ensure any remaining child handle is killed and reaped.
    let mut child_guard = slot.child.lock().await;
    if let Some(mut child) = child_guard.take() {
        terminate_child_gracefully(udid, &mut child).await;
    }
}

#[cfg(target_os = "macos")]
async fn terminate_child_gracefully(udid: &str, child: &mut Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    if let Some(pid) = child.id() {
        // Send SIGTERM first so `xcodebuild` detaches cleanly from testmanagerd without leaking.
        let _ = Command::new("/bin/kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if timeout(Duration::from_millis(1_500), child.wait())
            .await
            .is_ok()
        {
            debug!(udid = %udid, pid, "supervised xcodebuild exited cleanly after SIGTERM");
            return;
        }
    }
    let _ = child.kill().await;
    let _ = timeout(Duration::from_millis(500), child.wait()).await;
}

#[cfg(target_os = "macos")]
fn find_xcodebuild_binary() -> Option<PathBuf> {
    let default = PathBuf::from("/usr/bin/xcodebuild");
    if default.is_file() {
        return Some(default);
    }
    std::env::var_os("PATH").and_then(|pv| {
        std::env::split_paths(&pv)
            .map(|d| d.join("xcodebuild"))
            .find(|p| p.is_file())
    })
}

#[cfg(target_os = "macos")]
fn scan_macos_mobileprovisions() -> Vec<MobileProvisionInfo> {
    let Some(home) = std::env::var("HOME").ok().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let dirs = [
        PathBuf::from(&home)
            .join("Library")
            .join("Developer")
            .join("Xcode")
            .join("UserData")
            .join("Provisioning Profiles"),
        PathBuf::from(&home)
            .join("Library")
            .join("MobileDevice")
            .join("Provisioning Profiles"),
    ];
    let mut out = Vec::new();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("mobileprovision") {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && meta.len() > 512 * 1024
            {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path)
                && let Some(info) = parse_mobileprovision_bytes(&bytes)
            {
                out.push(info);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
async fn discover_cert_ou_team_id() -> Option<String> {
    let cert_out = timeout(
        Duration::from_secs(4),
        Command::new("security")
            .args(["find-certificate", "-a", "-c", "Apple Development", "-p"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !cert_out.status.success() || cert_out.stdout.is_empty() {
        return None;
    }
    let pem_all = String::from_utf8_lossy(&cert_out.stdout);
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut slice = pem_all.as_ref();
    while let Some(start) = slice.find(BEGIN) {
        let rest = &slice[start..];
        let Some(end_rel) = rest.find(END) else {
            break;
        };
        let block = &rest[..end_rel + END.len()];
        let mut child = Command::new("openssl")
            .args(["x509", "-noout", "-subject"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(block.as_bytes()).await;
        }
        if let Ok(Ok(out)) = timeout(Duration::from_secs(3), child.wait_with_output()).await
            && out.status.success()
        {
            let subj = String::from_utf8_lossy(&out.stdout);
            if let Some(team) = parse_certificate_subject_team_id(&subj) {
                return Some(team);
            }
        }
        slice = &rest[end_rel + END.len()..];
    }
    None
}

#[cfg(target_os = "macos")]
async fn discover_codesigning_identity_fallback() -> Option<String> {
    let out = timeout(
        Duration::from_secs(4),
        Command::new("security")
            .args(["find-identity", "-v", "-p", "codesigning"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_codesigning_identity_team_fallback(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(target_os = "macos")]
async fn discover_macos_signing_config(
    udid: &str,
    project_path: &Path,
) -> Option<RunnerSigningConfig> {
    let env_team = std::env::var(ENV_IOS_DEVELOPMENT_TEAM)
        .ok()
        .or_else(|| std::env::var("DEVELOPMENT_TEAM").ok());
    let env_host = std::env::var(ENV_IOS_HOST_BUNDLE_ID).ok();
    let env_runner = std::env::var(ENV_IOS_RUNNER_BUNDLE_ID).ok();

    let profiles = scan_macos_mobileprovisions();
    let cert_ou = discover_cert_ou_team_id().await;
    let identity_fallback = if cert_ou.is_none() && env_team.is_none() {
        discover_codesigning_identity_fallback().await
    } else {
        None
    };
    let pbxproj_team = std::fs::read_to_string(project_path.join("project.pbxproj"))
        .ok()
        .and_then(|s| parse_pbxproj_development_team(&s));

    resolve_signing_config_from_sources(
        udid,
        env_team.as_deref(),
        env_host.as_deref(),
        env_runner.as_deref(),
        &profiles,
        cert_ou.as_deref(),
        identity_fallback.as_deref(),
        pbxproj_team.as_deref(),
    )
}

#[cfg(target_os = "macos")]
async fn usbmux_direct_request(
    udid: &str,
    port: u16,
    method: &str,
    path: &str,
    io_timeout: Duration,
) -> Option<(u16, Vec<u8>)> {
    timeout(io_timeout, async {
        let mut list_sock = UnixStream::connect(crate::ios::USBMUXD_SOCKET_PATH)
            .await
            .ok()?;
        let list_xml =
            usbmux_rpc_with_timeout(&mut list_sock, build_usbmux_list_devices_plist(), 1, io_timeout)
                .await
                .ok()?;
        drop(list_sock);

        let dev_id = parse_usbmux_device_id(&list_xml, udid)?;
        let mut conn_sock = UnixStream::connect(crate::ios::USBMUXD_SOCKET_PATH)
            .await
            .ok()?;
        let connect_plist = build_usbmux_connect_plist(dev_id, port);
        let conn_xml = usbmux_rpc_with_timeout(&mut conn_sock, &connect_plist, 2, io_timeout)
            .await
            .ok()?;
        if parse_usbmux_result_code(&conn_xml).unwrap_or(-1) != 0 {
            return None;
        }
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        conn_sock.write_all(req.as_bytes()).await.ok()?;
        read_bounded_http_response(&mut conn_sock, 64 * 1024)
            .await
            .ok()
    })
    .await
    .ok()
    .flatten()
}

#[cfg(target_os = "macos")]
async fn probe_usbmux_health(udid: &str, port: u16, io_timeout: Duration) -> Option<RunnerHealth> {
    let (status, body) = usbmux_direct_request(udid, port, "GET", "/health", io_timeout).await?;
    if status != 200 {
        return None;
    }
    let health: RunnerHealth = serde_json::from_slice(&body).ok()?;
    health.ok.then_some(health)
}

#[cfg(target_os = "macos")]
fn spawn_output_ring_drain<R>(
    reader: R,
    ring: Arc<std::sync::Mutex<Vec<String>>>,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        const MAX_LINES: usize = 64;
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let capped: String = trimmed.chars().take(320).collect();
            let mut guard = ring.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.len() >= MAX_LINES {
                guard.remove(0);
            }
            guard.push(capped);
        }
    })
}

#[cfg(target_os = "macos")]
fn collect_ring_text(ring: &Arc<std::sync::Mutex<Vec<String>>>) -> String {
    ring.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .join("\n")
}

#[cfg(target_os = "macos")]
async fn run_build_for_testing(
    xcodebuild: &Path,
    project_path: &Path,
    cache_dir: &Path,
    udid: &str,
    signing: &RunnerSigningConfig,
    slot: &Arc<RunnerSlot>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<PathBuf, (RunnerFailureKind, String)> {
    if let Err(e) = tokio::fs::create_dir_all(cache_dir).await {
        return Err((
            RunnerFailureKind::ActionRequired,
            format!("failed to create iOS runner cache dir: {e}"),
        ));
    }

    info!(
        udid = %udid,
        team_id = %signing.team_id,
        host_bundle_id = %signing.host_bundle_id,
        runner_bundle_id = %signing.runner_bundle_id,
        cache_dir = %cache_dir.display(),
        "building Apple XCUITest runner once into persistent cache"
    );

    let mut cmd = Command::new(xcodebuild);
    cmd.args(["build-for-testing", "-project"])
        .arg(project_path)
        .args(["-scheme", IOS_RUNNER_SCHEME, "-destination"])
        .arg(format!("id={udid}"))
        .arg(format!("DEVELOPMENT_TEAM={}", signing.team_id))
        .arg(format!("MGO_HOST_BUNDLE_ID={}", signing.host_bundle_id))
        .arg(format!("MGO_RUNNER_BUNDLE_ID={}", signing.runner_bundle_id))
        .arg("-allowProvisioningUpdates")
        .arg("-derivedDataPath")
        .arg(cache_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|e| {
        (
            RunnerFailureKind::ActionRequired,
            format!("failed to spawn xcodebuild build-for-testing: {e}"),
        )
    })?;

    let ring = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let stdout_task = child
        .stdout
        .take()
        .map(|s| spawn_output_ring_drain(s, Arc::clone(&ring)));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| spawn_output_ring_drain(s, Arc::clone(&ring)));

    *slot.child.lock().await = Some(child);

    let exit_status = tokio::select! {
        res = async {
            loop {
                let done = {
                    let mut cg = slot.child.lock().await;
                    match cg.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(Some(st)) => Some(Ok(st)),
                            Ok(None) => None,
                            Err(e) => Some(Err(e)),
                        },
                        None => Some(Err(std::io::Error::other("build child missing"))),
                    }
                };
                if let Some(r) = done {
                    break r;
                }
                sleep(Duration::from_millis(200)).await;
            }
        } => {
            *slot.child.lock().await = None;
            res
        }
        _ = async {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        } => {
            if let Some(mut c) = slot.child.lock().await.take() {
                terminate_child_gracefully(udid, &mut c).await;
            }
            if let Some(t) = stdout_task { t.abort(); }
            if let Some(t) = stderr_task { t.abort(); }
            return Err((RunnerFailureKind::Transient, "build cancelled during shutdown".into()));
        }
    };

    if let Some(t) = stdout_task {
        let _ = timeout(Duration::from_millis(300), t).await;
    }
    if let Some(t) = stderr_task {
        let _ = timeout(Duration::from_millis(300), t).await;
    }

    match exit_status {
        Ok(st) if st.success() => {
            if let Some(fp) = compute_ios_runner_source_fingerprint(project_path) {
                let _ = tokio::fs::write(cache_dir.join(SOURCE_FINGERPRINT_FILE), fp).await;
            }
            find_cached_xctestrun(cache_dir).ok_or_else(|| {
                (
                    RunnerFailureKind::ActionRequired,
                    "xcodebuild build-for-testing succeeded but no iphoneos .xctestrun was found"
                        .into(),
                )
            })
        }
        Ok(_) | Err(_) => {
            let captured = collect_ring_text(&ring);
            Err(classify_xcodebuild_diagnostic(&captured))
        }
    }
}

#[cfg(target_os = "macos")]
async fn run_supervised_ios_runner(
    udid: String,
    runner_port: u16,
    force_rebuild: bool,
    slot: Arc<RunnerSlot>,
    build_lock: Arc<Mutex<()>>,
    pool: RunnerConnPool<UsbmuxTransport>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let record_failure = |kind: RunnerFailureKind, diag: String| {
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.phase = RunnerPhase::Idle;
        let delay = guard
            .backoff
            .record_failure(kind, diag.clone(), Instant::now());
        warn!(
            udid = %udid,
            ?kind,
            retry_in_s = delay.as_secs(),
            diag = %diag,
            "iOS auto-runner supervision paused with bounded backoff"
        );
    };

    // Step 0: Already listening (e.g. started externally)? Populate cache and return without duplicating.
    if let Some(health) = probe_usbmux_health(&udid, runner_port, Duration::from_millis(450)).await
    {
        pool.health_cache().insert(&udid, health);
        pool.mark_ready(&udid);
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.phase = RunnerPhase::Idle;
        guard.backoff.record_healthy();
        return;
    }

    let Some(xcodebuild) = find_xcodebuild_binary() else {
        record_failure(
            RunnerFailureKind::ActionRequired,
            "Xcode (xcodebuild) not found; install Xcode to enable automatic iOS control".into(),
        );
        return;
    };

    let cache_dir = resolve_ios_runner_cache_dir();
    let project_path = find_ios_runner_project();

    let cached_xctestrun = if force_rebuild {
        None
    } else if is_cached_xctestrun_fresh(&cache_dir, project_path.as_deref()) {
        find_cached_xctestrun(&cache_dir)
    } else {
        info!(udid = %udid, "ios-runner sources changed; rebuilding cached .xctestrun");
        None
    };

    let xctestrun_path = match cached_xctestrun {
        Some(path) => path,
        None => {
            let Some(project) = project_path else {
                record_failure(
                    RunnerFailureKind::ActionRequired,
                    format!(
                        "No cached .xctestrun in {} and MgoIosRunner.xcodeproj not found (set {ENV_IOS_RUNNER_PROJECT})",
                        cache_dir.display()
                    ),
                );
                return;
            };
            let _build_guard = build_lock.lock().await;
            if *shutdown_rx.borrow() {
                return;
            }
            // Re-check cache in case a sibling iPhone's build just finished.
            if !force_rebuild
                && is_cached_xctestrun_fresh(&cache_dir, Some(&project))
                && let Some(existing) = find_cached_xctestrun(&cache_dir)
            {
                existing
            } else {
                {
                    let mut guard = slot
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.phase = RunnerPhase::Building;
                }
                let Some(signing) = discover_macos_signing_config(&udid, &project).await else {
                    record_failure(
                        RunnerFailureKind::ActionRequired,
                        format!(
                            "No Apple Development signing team found; sign in via Xcode -> Settings -> Accounts or set {ENV_IOS_DEVELOPMENT_TEAM}"
                        ),
                    );
                    return;
                };
                match run_build_for_testing(
                    &xcodebuild,
                    &project,
                    &cache_dir,
                    &udid,
                    &signing,
                    &slot,
                    &mut shutdown_rx,
                )
                .await
                {
                    Ok(built) => built,
                    Err((kind, diag)) => {
                        if !*shutdown_rx.borrow() {
                            record_failure(kind, diag);
                        }
                        return;
                    }
                }
            }
        }
    };

    if *shutdown_rx.borrow() {
        return;
    }

    {
        let mut guard = slot
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.phase = RunnerPhase::Launching;
    }

    let session_dd = runner_session_derived_data_dir(&cache_dir, &udid);
    let _ = tokio::fs::create_dir_all(&session_dd).await;

    info!(
        udid = %udid,
        xctestrun = %xctestrun_path.display(),
        session_derived_data = %session_dd.display(),
        port = runner_port,
        "launching supervised Apple XCUITest runner via test-without-building"
    );

    let mut cmd = Command::new(&xcodebuild);
    cmd.arg("test-without-building")
        .arg("-xctestrun")
        .arg(&xctestrun_path)
        .arg("-destination")
        .arg(format!("id={udid}"))
        .arg("-derivedDataPath")
        .arg(&session_dd)
        .arg(format!("-only-testing:{IOS_RUNNER_ONLY_TESTING}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if runner_port != DEFAULT_IOS_RUNNER_PORT {
        cmd.env("TEST_RUNNER_MGO_RUNNER_PORT", runner_port.to_string());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            record_failure(
                RunnerFailureKind::Transient,
                format!("failed to spawn xcodebuild test-without-building: {e}"),
            );
            return;
        }
    };

    let ring = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let stdout_task = child
        .stdout
        .take()
        .map(|s| spawn_output_ring_drain(s, Arc::clone(&ring)));
    let stderr_task = child
        .stderr
        .take()
        .map(|s| spawn_output_ring_drain(s, Arc::clone(&ring)));

    *slot.child.lock().await = Some(child);

    let launched_at = Instant::now();
    let mut became_healthy = false;
    let mut warned_slow_start = false;

    loop {
        if *shutdown_rx.borrow() {
            // Gracefully shut down the on-device runner loop before terminating xcodebuild.
            if became_healthy {
                let _ = usbmux_direct_request(
                    &udid,
                    runner_port,
                    "POST",
                    "/shutdown",
                    Duration::from_millis(500),
                )
                .await;
            }
            if let Some(mut c) = slot.child.lock().await.take() {
                terminate_child_gracefully(&udid, &mut c).await;
            }
            if let Some(t) = stdout_task {
                t.abort();
            }
            if let Some(t) = stderr_task {
                t.abort();
            }
            let mut guard = slot
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.phase = RunnerPhase::Idle;
            return;
        }

        // Check whether xcodebuild exited unexpectedly.
        let exited = {
            let mut cg = slot.child.lock().await;
            match cg.as_mut() {
                Some(c) => match c.try_wait() {
                    Ok(Some(st)) => {
                        let _ = cg.take();
                        Some(Ok(st))
                    }
                    Ok(None) => None,
                    Err(e) => {
                        let _ = cg.take();
                        Some(Err(e))
                    }
                },
                None => Some(Err(std::io::Error::other(
                    "supervised child handle missing",
                ))),
            }
        };

        if let Some(_exit_res) = exited {
            pool.invalidate_device(&udid);
            if let Some(t) = stdout_task {
                let _ = timeout(Duration::from_millis(300), t).await;
            }
            if let Some(t) = stderr_task {
                let _ = timeout(Duration::from_millis(300), t).await;
            }
            if *shutdown_rx.borrow() {
                return;
            }
            let captured = collect_ring_text(&ring);
            let (mut kind, diag) = classify_xcodebuild_diagnostic(&captured);
            // If cached .xctestrun exited very quickly (< 15s) without ever reaching healthy,
            // allow one rebuild attempt unless it's clearly a device lock / user action prompt.
            if !became_healthy
                && launched_at.elapsed() < Duration::from_secs(15)
                && kind == RunnerFailureKind::Transient
                && (captured.contains("xctestrun")
                    || captured.contains("CodeSign")
                    || captured.contains("Provisioning"))
            {
                kind = RunnerFailureKind::NeedsRebuild;
            }
            record_failure(kind, diag);
            return;
        }

        if !became_healthy {
            if let Some(health) =
                probe_usbmux_health(&udid, runner_port, Duration::from_millis(450)).await
            {
                became_healthy = true;
                pool.health_cache().insert(&udid, health);
                pool.mark_ready(&udid);
                {
                    let mut guard = slot
                        .inner
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.phase = RunnerPhase::Running;
                    guard.backoff.record_healthy();
                }
                info!(
                    udid = %udid,
                    port = runner_port,
                    elapsed_ms = launched_at.elapsed().as_millis() as u64,
                    "supervised Apple XCUITest control runner is healthy and ready"
                );
            } else if !warned_slow_start {
                let live_output = collect_ring_text(&ring);
                let live_lower = live_output.to_ascii_lowercase();
                let saw_automation_stall = live_lower.contains("enabling automation mode")
                    || live_lower.contains("automationmode-writer")
                    || live_lower.contains("automation mode");
                if saw_automation_stall || launched_at.elapsed() >= Duration::from_secs(18) {
                    warned_slow_start = true;
                    let msg = format!(
                        "waiting for iOS XCUITest runner on port {runner_port}: {AUTOMATION_MODE_ACTION_HINT}"
                    );
                    {
                        let mut guard = slot
                            .inner
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.backoff.set_diagnostic(msg.clone());
                    }
                    warn!(
                        udid = %udid,
                        saw_automation_stall,
                        diag = %msg,
                        "iOS XCUITest runner startup waiting on device Automation Mode confirmation"
                    );
                }
            }
        }

        let poll_interval = if became_healthy {
            Duration::from_millis(1_000)
        } else {
            Duration::from_millis(400)
        };
        if sleep_or_shutdown(poll_interval, &mut shutdown_rx).await {
            continue;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_runner_env_opt_out_and_url_override_are_respected() {
        assert!(is_auto_runner_enabled_from_env(None, None));
        assert!(is_auto_runner_enabled_from_env(Some("1"), None));
        assert!(is_auto_runner_enabled_from_env(Some("true"), None));
        assert!(!is_auto_runner_enabled_from_env(Some("0"), None));
        assert!(!is_auto_runner_enabled_from_env(Some("false"), None));
        assert!(!is_auto_runner_enabled_from_env(Some("NO"), None));
        assert!(!is_auto_runner_enabled_from_env(Some("off"), None));
        assert!(!is_auto_runner_enabled_from_env(
            None,
            Some("http://127.0.0.1:8187")
        ));
    }

    #[test]
    fn cache_dir_uses_persistent_macos_library_caches_by_default() {
        let p = default_ios_runner_cache_dir(Some("/Users/alice"), None);
        assert_eq!(
            p,
            PathBuf::from("/Users/alice/Library/Caches/mgo/ios-runner-dd")
        );
        let ov = default_ios_runner_cache_dir(Some("/Users/alice"), Some("/custom/dd"));
        assert_eq!(ov, PathBuf::from("/custom/dd"));
    }

    #[test]
    fn find_cached_xctestrun_prefers_iphoneos_and_ignores_simulator() {
        let tmp = std::env::temp_dir().join(format!(
            "mgo-xctestrun-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let products = tmp.join("Build").join("Products");
        std::fs::create_dir_all(&products).unwrap();

        let sim = products.join("MgoRunnerUITests_iphonesimulator18.0-arm64.xctestrun");
        std::fs::write(&sim, b"sim").unwrap();
        assert_eq!(find_cached_xctestrun(&tmp), None);

        let dev = products.join("MgoRunnerUITests_iphoneos26.2-arm64.xctestrun");
        std::fs::write(&dev, b"dev").unwrap();
        assert_eq!(find_cached_xctestrun(&tmp), Some(dev));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn xctestrun_cache_invalidates_on_source_or_plist_changes_and_reuses_when_unchanged() {
        let tmp = std::env::temp_dir().join(format!(
            "mgo-source-hash-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let runner_dir = tmp.join("ios-runner");
        let project_path = runner_dir.join("MgoIosRunner.xcodeproj");
        let host_dir = runner_dir.join("MgoHostApp");
        let tests_dir = runner_dir.join("MgoRunnerUITests");
        let cache_dir = tmp.join("cache-dd");
        std::fs::create_dir_all(&project_path).unwrap();
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&tests_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        std::fs::write(runner_dir.join("project.yml"), b"name: MgoIosRunner\n").unwrap();
        std::fs::write(project_path.join("project.pbxproj"), b"// pbx").unwrap();
        std::fs::write(host_dir.join("MgoHostApp.swift"), b"import UIKit\n").unwrap();
        std::fs::write(
            host_dir.join("Info.plist"),
            b"<plist><dict><key>CFBundleVersion</key><string>1</string></dict></plist>",
        )
        .unwrap();
        std::fs::write(tests_dir.join("MgoRunnerServer.swift"), b"// v1\n").unwrap();

        // 1. Standalone binary (no ios-runner sources on disk) still reuses cached .xctestrun.
        assert!(is_cached_xctestrun_fresh(&cache_dir, None));

        // 2. When sources exist on disk, missing stamp file MUST invalidate stale cache!
        assert!(!is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        // 3. Writing the matching hash stamp marks the cache fresh & reusable.
        let hash_v1 = compute_ios_runner_source_fingerprint(&project_path).expect("hash v1");
        std::fs::write(cache_dir.join(SOURCE_FINGERPRINT_FILE), &hash_v1).unwrap();
        assert!(is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        // 4. Editing MgoHostApp/Info.plist (e.g. adding UILaunchScreen) invalidates the cache.
        std::fs::write(
            host_dir.join("Info.plist"),
            b"<plist><dict><key>UILaunchScreen</key><dict/></dict></plist>",
        )
        .unwrap();
        let hash_v2 = compute_ios_runner_source_fingerprint(&project_path).expect("hash v2");
        assert_ne!(hash_v1, hash_v2);
        assert!(!is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        // Updating the stamp restores freshness; editing MgoRunnerServer.swift invalidates again.
        std::fs::write(cache_dir.join(SOURCE_FINGERPRINT_FILE), &hash_v2).unwrap();
        assert!(is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        std::fs::write(tests_dir.join("MgoRunnerServer.swift"), b"// v2\n").unwrap();
        assert!(!is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        // Editing project.yml also invalidates after updating stamp.
        let hash_v3 = compute_ios_runner_source_fingerprint(&project_path).expect("hash v3");
        std::fs::write(cache_dir.join(SOURCE_FINGERPRINT_FILE), &hash_v3).unwrap();
        assert!(is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));
        std::fs::write(
            runner_dir.join("project.yml"),
            b"name: MgoIosRunner\n# changed\n",
        )
        .unwrap();
        assert!(!is_cached_xctestrun_fresh(&cache_dir, Some(&project_path)));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn xctestrun_source_hash_skips_symlinks_and_caps_recursion_depth() {
        let tmp = std::env::temp_dir().join(format!(
            "mgo-source-hash-symlink-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let runner_dir = tmp.join("ios-runner");
        let project_path = runner_dir.join("MgoIosRunner.xcodeproj");
        let host_dir = runner_dir.join("MgoHostApp");
        let tests_dir = runner_dir.join("MgoRunnerUITests");
        let outside_file = tmp.join("outside-secret.txt");
        std::fs::create_dir_all(&project_path).unwrap();
        std::fs::create_dir_all(&host_dir).unwrap();
        std::fs::create_dir_all(&tests_dir).unwrap();
        std::fs::write(&outside_file, b"must-never-be-hashed").unwrap();
        std::fs::write(runner_dir.join("project.yml"), b"name: MgoIosRunner\n").unwrap();
        std::fs::write(project_path.join("project.pbxproj"), b"// pbx").unwrap();
        std::fs::write(host_dir.join("MgoHostApp.swift"), b"import UIKit\n").unwrap();
        std::fs::write(tests_dir.join("MgoRunnerServer.swift"), b"// server\n").unwrap();

        let baseline = compute_ios_runner_source_fingerprint(&project_path).expect("baseline hash");

        // Symlinks to outside files and cyclic directory symlinks MUST be skipped cleanly without
        // traversing outside `runner_dir` or overflowing the stack.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, host_dir.join("escape.swift")).unwrap();
            std::os::unix::fs::symlink(&host_dir, host_dir.join("loop")).unwrap();
            std::os::unix::fs::symlink(&runner_dir, tests_dir.join("parent_loop")).unwrap();
            let after_symlinks =
                compute_ios_runner_source_fingerprint(&project_path).expect("hash with symlinks");
            assert_eq!(
                baseline, after_symlinks,
                "symlinks (including cycles and external targets) must not affect source hash"
            );
        }

        // Files nested deeper than `MAX_RUNNER_SOURCE_HASH_DEPTH` are ignored safely.
        let mut deep_dir = tests_dir.clone();
        for i in 0..=(MAX_RUNNER_SOURCE_HASH_DEPTH + 2) {
            deep_dir = deep_dir.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep_dir).unwrap();
        std::fs::write(deep_dir.join("too_deep.swift"), b"// beyond cap").unwrap();
        let after_deep =
            compute_ios_runner_source_fingerprint(&project_path).expect("hash with deep dir");
        assert_eq!(
            baseline, after_deep,
            "files beyond MAX_RUNNER_SOURCE_HASH_DEPTH must be skipped safely"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_ios_runner_project_discovers_env_bundle_resources_and_repo_ancestors() {
        let tmp = std::env::temp_dir().join(format!(
            "mgo-proj-discover-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let bundle_proj = tmp
            .join("mgo.app")
            .join("Contents")
            .join("Resources")
            .join("ios-runner")
            .join("MgoIosRunner.xcodeproj");
        std::fs::create_dir_all(&bundle_proj).unwrap();
        std::fs::write(bundle_proj.join("project.pbxproj"), b"// pbx").unwrap();

        let exe_inside_bundle = tmp
            .join("mgo.app")
            .join("Contents")
            .join("MacOS")
            .join("mgo");
        assert_eq!(
            find_ios_runner_project_from_hints(None, Some(&exe_inside_bundle), None, None),
            Some(bundle_proj.clone())
        );
        assert_eq!(
            find_ios_runner_project_from_hints(Some(&bundle_proj), None, None, None),
            Some(bundle_proj)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn certificate_ou_and_mobileprovision_signing_discovery_extract_exact_team_and_bundles() {
        let subj = "subject=UID=2N2Q2HURS7, CN=Apple Development: dev@example.com (47H35GF8LZ), OU=356AA8M2D4, O=Example, C=US";
        assert_eq!(
            parse_certificate_subject_team_id(subj),
            Some("356AA8M2D4".to_string())
        );
        let slash_subj = "subject=/UID=2N2Q2HURS7/CN=Apple Development/OU=ABC1234567/O=Example";
        assert_eq!(
            parse_certificate_subject_team_id(slash_subj),
            Some("ABC1234567".to_string())
        );

        let sec_ident = r#"  1) B5F0CA6C0F9F9799440280F938BEFAD4DABFF829 "Apple Development: dev@example.com (47H35GF8LZ)"
     1 valid identities found"#;
        assert_eq!(
            parse_codesigning_identity_team_fallback(sec_ident),
            Some("47H35GF8LZ".to_string())
        );

        let host_blob = concat!(
            "\0\x01binary-cms-prefix",
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>",
            "<key>Entitlements</key><dict>",
            "<key>application-identifier</key><string>356AA8M2D4.com.example.mgo.iosrunner.host</string>",
            "</dict>",
            "<key>ExpirationDate</key><date>2026-12-17T15:49:00Z</date>",
            "<key>ProvisionedDevices</key><array><string>00008101-000D0D9622B9003A</string></array>",
            "<key>TeamIdentifier</key><array><string>356AA8M2D4</string></array>",
            "</dict></plist>trailing-sig"
        );
        let runner_blob = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>",
            "<key>Entitlements</key><dict>",
            "<key>application-identifier</key><string>356AA8M2D4.com.example.mgo.iosrunner.uitests.xctrunner</string>",
            "</dict>",
            "<key>ProvisionedDevices</key><array><string>00008101-000D0D9622B9003A</string></array>",
            "<key>TeamIdentifier</key><array><string>356AA8M2D4</string></array>",
            "</dict></plist>"
        );
        let p_host = parse_mobileprovision_bytes(host_blob.as_bytes()).unwrap();
        let p_runner = parse_mobileprovision_bytes(runner_blob.as_bytes()).unwrap();
        assert_eq!(p_host.team_id, "356AA8M2D4");
        assert_eq!(
            p_host.provisioned_devices,
            vec!["00008101-000D0D9622B9003A".to_string()]
        );

        let cfg = resolve_signing_config_from_sources(
            "00008101-000D0D9622B9003A",
            None,
            None,
            None,
            &[p_host, p_runner],
            Some("356AA8M2D4"),
            Some("47H35GF8LZ"),
            None,
        )
        .unwrap();
        assert_eq!(cfg.team_id, "356AA8M2D4");
        assert_eq!(cfg.host_bundle_id, "com.example.mgo.iosrunner.host");
        assert_eq!(cfg.runner_bundle_id, "com.example.mgo.iosrunner.uitests");

        // Fresh machine with zero profiles derives team-scoped bundle IDs from cert OU.
        let fresh = resolve_signing_config_from_sources(
            "00008101-NEW-PHONE",
            None,
            None,
            None,
            &[],
            Some("AB12CD34EF"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(fresh.team_id, "AB12CD34EF");
        assert_eq!(
            fresh.host_bundle_id,
            "com.mgo.teamab12cd34ef.iosrunner.host"
        );
        assert_eq!(
            fresh.runner_bundle_id,
            "com.mgo.teamab12cd34ef.iosrunner.uitests"
        );
    }

    #[test]
    fn xcodebuild_diagnostic_classifier_and_bounded_backoff_never_spin() {
        let (k1, d1) =
            classify_xcodebuild_diagnostic("Error: Developer Mode is disabled on device");
        assert_eq!(k1, RunnerFailureKind::ActionRequired);
        assert!(d1.contains("Developer Mode"));

        let (k2, d2) =
            classify_xcodebuild_diagnostic("Creating future for 'enabling automation mode'");
        assert_eq!(k2, RunnerFailureKind::ActionRequired);
        assert!(d2.contains("Automation Mode"));
        assert!(d2.contains(
            "请在 iPhone 屏幕上确认自动化模式或在 设置 -> 开发者 -> 启用 UI 自动化 中开启"
        ));

        let (k2b, d2b) = classify_xcodebuild_diagnostic(
            "Waiting on /System/Library/PrivateFrameworks/AutomationMode.framework/automationmode-writer",
        );
        assert_eq!(k2b, RunnerFailureKind::ActionRequired);
        assert_eq!(d2b, AUTOMATION_MODE_ACTION_HINT);

        let (k3, _) = classify_xcodebuild_diagnostic("The device is locked; please unlock");
        assert_eq!(k3, RunnerFailureKind::DeviceLocked);

        let (k4, _) =
            classify_xcodebuild_diagnostic("Provisioning profile has expired for MgoRunnerUITests");
        assert_eq!(k4, RunnerFailureKind::NeedsRebuild);

        let mut st = SupervisorBackoffState::new(SupervisorBackoffPolicy {
            max_fast_attempts: 3,
            initial_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(10),
            device_locked_cooldown: Duration::from_secs(15),
            action_required_cooldown: Duration::from_secs(60),
            exhausted_cooldown: Duration::from_secs(120),
        });
        let t0 = Instant::now();
        assert!(st.can_attempt_at(t0));

        // NeedsRebuild triggers at most once immediately (1s), then degrades to bounded backoff.
        assert_eq!(
            st.record_failure(RunnerFailureKind::NeedsRebuild, "stale", t0),
            Duration::from_secs(1)
        );
        assert!(st.take_needs_rebuild());
        assert!(!st.can_attempt_at(t0 + Duration::from_millis(500)));
        assert!(st.can_attempt_at(t0 + Duration::from_secs(1)));

        // Exponential transient backoff: 2s -> 4s -> 8s -> 120s exhausted cooldown.
        assert_eq!(
            st.record_failure(RunnerFailureKind::Transient, "err1", t0),
            Duration::from_secs(2)
        );
        assert_eq!(
            st.record_failure(RunnerFailureKind::Transient, "err2", t0),
            Duration::from_secs(4)
        );
        assert_eq!(
            st.record_failure(RunnerFailureKind::Transient, "err3", t0),
            Duration::from_secs(8)
        );
        assert_eq!(
            st.record_failure(RunnerFailureKind::Transient, "err4", t0),
            Duration::from_secs(120)
        );

        // Reaching healthy state clears failures and diagnostics cleanly.
        st.record_healthy();
        assert_eq!(st.consecutive_failures(), 0);
        assert_eq!(st.last_diagnostic(), None);
        assert!(st.can_attempt_at(t0));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn supervisor_stop_all_terminates_tracked_child_with_zero_orphans() {
        let sup = IosRunnerSupervisor::new();
        let slot = Arc::new(RunnerSlot::new());
        let child = Command::new("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn sleep");
        let pid = child.id().expect("child pid");
        *slot.child.lock().await = Some(child);
        sup.slots
            .lock()
            .unwrap()
            .insert("00008101-TEST-SHUTDOWN".to_string(), slot);

        let stopped = sup.stop_all().await;
        assert_eq!(stopped, 1);

        // Verify the tracked child process is completely gone (0 orphans).
        let alive = Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(!alive, "supervised child pid {pid} leaked after stop_all()");
    }

    #[test]
    fn per_udid_session_derived_data_isolates_concurrent_iphones_and_classifies_new_device_errors()
    {
        let base = Path::new("/tmp/mgo-ios-runner-dd");
        let dd_a = runner_session_derived_data_dir(base, "00008101-000D0D9622B9003A");
        let dd_b =
            runner_session_derived_data_dir(base, "c0242e3e55435f344b5e933ce3dc67988e07d4e0");
        assert_ne!(dd_a, dd_b);
        assert!(dd_a.starts_with(base.join("runs")));
        assert!(dd_b.starts_with(base.join("runs")));

        // Swapping to a new iPhone whose UDID is not in the cached provisioning profile triggers NeedsRebuild.
        let (kind, _) = classify_xcodebuild_diagnostic(
            "Unable to install \"MgoHostApp\": A valid provisioning profile for this executable was not found.",
        );
        assert_eq!(kind, RunnerFailureKind::NeedsRebuild);

        let (kind2, _) = classify_xcodebuild_diagnostic(
            "error: Provisioning profile \"iOS Team Provisioning Profile\" doesn't include the currently selected device \"詹平的iPhone 8 Plus\".",
        );
        assert_eq!(kind2, RunnerFailureKind::NeedsRebuild);

        // Xcode busy preparing symbols is classified as Transient with actionable diagnostic.
        let (kind3, diag3) = classify_xcodebuild_diagnostic(
            "xcodebuild: error: Device c0242e3e55435f344b5e933ce3dc67988e07d4e0 is busy: Preparing 詹平的iPhone 8 Plus for development (100% completed)",
        );
        assert_eq!(kind3, RunnerFailureKind::Transient);
        assert!(diag3.contains("preparing for development"));
    }
}
