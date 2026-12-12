use mgo_backends::android::windows_scrcpy_server_candidate_paths;
use mgo_backends::harmonyos::HarmonyOsBackend;
use mgo_backends::{
    AndroidBackend, IosBackend, discover_adb_binary, discover_ffmpeg_binary, discover_hdc_binary,
    discover_scrcpy_server_jar,
};
use mgo_core::{
    AndroidHostProbeInput, ConnectionState, ControlBackend, DesktopHostProbeInput,
    DeviceDescriptor, FleetReadinessReport, HarmonyHostProbeInput, IosHostProbeInput, Platform,
    evaluate_android_dynamic_readiness, evaluate_desktop_dynamic_readiness,
    evaluate_harmonyos_dynamic_readiness, evaluate_ios_dynamic_readiness, now_ms,
};
use mgo_daemon::macos_screen_recording_granted;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

/// Bounded per-probe timeout for CLI/version/IPC checks (strictly <= 3s).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounded per-backend discovery timeout (strictly <= 3s).
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
/// Bounded loopback socket/HTTP health check timeout.
pub const LOOPBACK_TIMEOUT: Duration = Duration::from_millis(800);
/// Maximum bytes read from a diagnostic subprocess stdout or stderr stream (64 KiB).
const MAX_PROBE_OUTPUT_BYTES: usize = 64 * 1024;
/// Maximum bytes read from a process-list probe (`ps -eo comm=`) on macOS (256 KiB).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_PROCESS_LIST_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub component: String,
    pub status: CheckStatus,
    pub summary: String,
    pub fix_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosHostDiagnostics {
    pub accessibility_trusted: bool,
    pub screencapture_path: Option<String>,
    pub display_size: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_desktop_state: Option<ConnectionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_desktop_detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinuxHostDiagnostics {
    pub session_type: String,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_session_type: Option<String>,
    pub xdg_desktop_portal_present: bool,
    pub xdg_desktop_portal_binary: Option<String>,
    pub portal_screenshot: bool,
    pub portal_screencast: bool,
    pub portal_remote_desktop: bool,
    pub grim_path: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsHostDiagnostics {
    pub desktop_session_ready: bool,
    pub secure_desktop_active: bool,
    pub display_size: Option<[u32; 2]>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostDiagnostics {
    pub os: String,
    pub arch: String,
    pub platform: Platform,
    pub desktop_ready: bool,
    pub desktop_summary: String,
    pub display_size: Option<[u32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub macos: Option<MacosHostDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linux: Option<LinuxHostDiagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<WindowsHostDiagnostics>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidDiagnostics {
    pub adb_path: Option<String>,
    pub adb_version: Option<String>,
    pub scrcpy_server_path: Option<String>,
    pub scrcpy_server_version: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub devices_total: usize,
    pub devices_ready: usize,
    pub devices_unauthorized: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IosDiagnostics {
    pub usbmuxd_transport: String,
    pub usbmuxd_endpoint: String,
    pub usbmuxd_reachable: bool,
    pub devices_total: usize,
    pub devices_ready: usize,
    pub devices_control_ready: usize,
    pub xcodebuild_path: Option<String>,
    pub xcodebuild_version: Option<String>,
    pub devicectl_available: bool,
    pub devicectl_path: Option<String>,
    #[serde(default)]
    pub iphone_mirroring_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarmonyOsDiagnostics {
    pub hdc_path: Option<String>,
    pub hdc_version: Option<String>,
    pub devices_total: usize,
    pub devices_ready: usize,
    pub phone_devices: usize,
    pub desktop_2in1_devices: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDiagnostics {
    pub daemon_url: String,
    pub daemon_reachable: bool,
    pub daemon_health_status: Option<u16>,
    pub mgo_desktop_path: Option<String>,
    pub mgo_desktop_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    // Structured Phase 2 diagnostic sections
    pub host: HostDiagnostics,
    pub android: AndroidDiagnostics,
    pub ios: IosDiagnostics,
    pub harmonyos: HarmonyOsDiagnostics,
    pub runtime: RuntimeDiagnostics,
    pub checks: Vec<DoctorCheck>,

    // Backwards-compatible top-level summary fields consumed by existing scripts
    pub host_platform: Platform,
    pub adb_path: Option<String>,
    pub scrcpy_server_path: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub hdc_path: Option<String>,
    pub android_devices_total: usize,
    pub android_devices_ready: usize,
    pub android_devices_unauthorized: usize,
    pub ios_devices_total: usize,
    pub ios_devices_ready: usize,
    pub ios_devices_control_ready: usize,
    pub ios_devices: Vec<DeviceDescriptor>,
    pub macos_accessibility_trusted: bool,
    pub macos_display_size: Option<[u32; 2]>,
    pub daemon_url: String,
    pub daemon_reachable: bool,
    /// Aligned v2 dynamic per-device readiness report (steps, next_step, who_acts, account slots).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<FleetReadinessReport>,
}

impl DoctorReport {
    pub fn missing_check_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == CheckStatus::Missing)
            .count()
    }

    pub fn has_missing_checks(&self) -> bool {
        self.missing_check_count() > 0
    }

    /// Evaluates `--strict` exit code policy:
    /// - Default (`strict == false`): always succeeds once the report is generated cleanly.
    /// - Strict (`strict == true`): fails when one or more checks have status `missing`.
    pub fn evaluate_strict_exit(&self, strict: bool) -> Result<(), String> {
        if !strict || !self.has_missing_checks() {
            return Ok(());
        }
        let missing = self.missing_check_count();
        let names: Vec<&str> = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Missing)
            .map(|c| c.component.as_str())
            .collect();
        Err(format!(
            "mgo doctor --strict failed: {missing} missing check(s): {}",
            names.join(", ")
        ))
    }

    pub fn format_human(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "mgo doctor — {}/{} ({:?})\n",
            self.host.os, self.host.arch, self.host.platform
        ));
        for check in &self.checks {
            let tag = match check.status {
                CheckStatus::Ok => "[OK]     ",
                CheckStatus::Warn => "[WARN]   ",
                CheckStatus::Missing => "[MISSING]",
            };
            out.push_str(&format!(
                "{tag} {:<22} {}\n",
                check.component, check.summary
            ));
            if let Some(hint) = &check.fix_hint {
                out.push_str(&format!("          fix: {hint}\n"));
            }
        }
        let ok_cnt = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Ok)
            .count();
        let warn_cnt = self
            .checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        let missing_cnt = self.missing_check_count();
        out.push_str(&format!(
            "summary: {ok_cnt} ok, {warn_cnt} warn, {missing_cnt} missing"
        ));
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    SpawnFailed(String),
    Timeout { timeout_ms: u128 },
    Io(String),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(msg) => write!(f, "probe spawn failed: {msg}"),
            Self::Timeout { timeout_ms } => write!(f, "probe timed out after {timeout_ms}ms"),
            Self::Io(msg) => write!(f, "probe I/O error: {msg}"),
        }
    }
}

/// Executes an argv-only subprocess (zero shell invocation) with bounded runtime and
/// bounded stdout/stderr buffers, terminating the child cleanly on drop/timeout.
pub async fn run_argv_bounded(
    program: &Path,
    args: &[&str],
    cmd_timeout: Duration,
) -> Result<BoundedOutput, ProbeError> {
    run_argv_bounded_with_limit(program, args, cmd_timeout, MAX_PROBE_OUTPUT_BYTES).await
}

async fn run_argv_bounded_with_limit(
    program: &Path,
    args: &[&str],
    cmd_timeout: Duration,
    max_output_bytes: usize,
) -> Result<BoundedOutput, ProbeError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| ProbeError::SpawnFailed(e.to_string()))?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ProbeError::Io("failed to capture subprocess stdout".into()))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ProbeError::Io("failed to capture subprocess stderr".into()))?;

    let io_fut = async {
        let limit = max_output_bytes as u64;
        let read_out = async {
            let mut buf = Vec::new();
            stdout_pipe
                .take(limit)
                .read_to_end(&mut buf)
                .await
                .map_err(|e| ProbeError::Io(e.to_string()))?;
            Ok::<Vec<u8>, ProbeError>(buf)
        };
        let read_err = async {
            let mut buf = Vec::new();
            stderr_pipe
                .take(limit)
                .read_to_end(&mut buf)
                .await
                .map_err(|e| ProbeError::Io(e.to_string()))?;
            Ok::<Vec<u8>, ProbeError>(buf)
        };

        let (out_buf, err_buf) = tokio::try_join!(read_out, read_err)?;
        let status = child
            .wait()
            .await
            .map_err(|e| ProbeError::Io(e.to_string()))?;

        Ok(BoundedOutput {
            success: status.success(),
            stdout: String::from_utf8_lossy(&out_buf).into_owned(),
            stderr: String::from_utf8_lossy(&err_buf).into_owned(),
        })
    };

    match tokio::time::timeout(cmd_timeout, io_fut).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(ProbeError::Timeout {
                timeout_ms: cmd_timeout.as_millis(),
            })
        }
    }
}

fn find_in_path_dirs(name: &str, path_dirs: &[PathBuf], windows_style: bool) -> Option<PathBuf> {
    let candidates: Vec<String> = if windows_style && !name.to_ascii_lowercase().ends_with(".exe") {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    for dir in path_dirs {
        for cand in &candidates {
            let full = dir.join(cand);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

fn current_path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|pv| std::env::split_paths(&pv).collect())
        .unwrap_or_default()
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    find_in_path_dirs(name, &current_path_dirs(), cfg!(windows))
}

/// Discovers `scrcpy-server` checking explicit env overrides (`MGO_SCRCPY_SERVER`,
/// `SCRCPY_SERVER_PATH`), standard platform install paths, `PATH`, and siblings of `scrcpy`/`adb`.
pub fn discover_scrcpy_server_path_with(
    mgo_env: Option<&str>,
    scrcpy_env: Option<&str>,
    path_dirs: &[PathBuf],
    extra_candidates: &[PathBuf],
    windows_style: bool,
) -> Option<PathBuf> {
    for env_val in [mgo_env, scrcpy_env].into_iter().flatten() {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    for candidate in extra_candidates {
        if candidate.is_file() {
            return Some(candidate.clone());
        }
    }

    // Check PATH directly for `scrcpy-server` or `scrcpy-server.jar`
    for name in ["scrcpy-server", "scrcpy-server.jar"] {
        for dir in path_dirs {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    // Check relative to `scrcpy` binary in PATH
    if let Some(scrcpy_bin) = find_in_path_dirs("scrcpy", path_dirs, windows_style)
        && let Some(bin_dir) = scrcpy_bin.parent()
    {
        for rel in [
            bin_dir.join("scrcpy-server"),
            bin_dir.join("scrcpy-server.jar"),
            bin_dir.join("../share/scrcpy/scrcpy-server"),
            bin_dir.join("../share/scrcpy/scrcpy-server.jar"),
        ] {
            if rel.is_file() {
                return Some(rel);
            }
        }
    }

    None
}

fn discover_scrcpy_server_path() -> Option<PathBuf> {
    let mgo_env = std::env::var("MGO_SCRCPY_SERVER").ok();
    let scrcpy_env = std::env::var("SCRCPY_SERVER_PATH").ok();
    let path_dirs = current_path_dirs();

    let mut extra = Vec::new();
    if let Some(jar) = discover_scrcpy_server_jar() {
        extra.push(jar);
    }
    if cfg!(windows) {
        let scrcpy_bin = find_in_path("scrcpy");
        let adb_bin = discover_adb_binary();
        extra.extend(windows_scrcpy_server_candidate_paths(
            scrcpy_bin.as_deref().and_then(Path::parent),
            adb_bin.as_deref().and_then(Path::parent),
            std::env::var("USERPROFILE").ok().as_deref(),
            std::env::var("ProgramFiles").ok().as_deref(),
            std::env::var("ProgramData").ok().as_deref(),
        ));
    } else {
        extra.push(PathBuf::from("/opt/homebrew/share/scrcpy/scrcpy-server"));
        extra.push(PathBuf::from("/usr/local/share/scrcpy/scrcpy-server"));
        extra.push(PathBuf::from("/usr/share/scrcpy/scrcpy-server"));
    }

    discover_scrcpy_server_path_with(
        mgo_env.as_deref(),
        scrcpy_env.as_deref(),
        &path_dirs,
        &extra,
        cfg!(windows),
    )
}

/// Discovers `mgo-desktop` binary next to the current `mgo` executable first, then in `PATH`.
pub fn discover_mgo_desktop_path_with(
    current_exe: Option<&Path>,
    path_dirs: &[PathBuf],
    windows_style: bool,
) -> Option<PathBuf> {
    let bin_name = if windows_style {
        "mgo-desktop.exe"
    } else {
        "mgo-desktop"
    };
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(bin_name))
        .filter(|p| p.is_file())
    {
        return Some(sibling);
    }
    find_in_path_dirs("mgo-desktop", path_dirs, windows_style)
}

pub fn parse_adb_version(stdout: &str) -> Option<String> {
    let mut bridge_ver: Option<String> = None;
    let mut pkg_ver: Option<String> = None;
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if bridge_ver.is_none()
            && let Some(rest) = line.strip_prefix("Android Debug Bridge version ")
        {
            let v = rest.trim();
            if !v.is_empty() {
                bridge_ver = Some(v.to_string());
            }
        } else if pkg_ver.is_none()
            && let Some(rest) = line.strip_prefix("Version ")
        {
            let v = rest.trim();
            if !v.is_empty() {
                pkg_ver = Some(v.to_string());
            }
        }
    }
    match (bridge_ver, pkg_ver) {
        (Some(b), Some(p)) => Some(format!("{b} ({p})")),
        (Some(b), None) => Some(b),
        (None, Some(p)) => Some(p),
        (None, None) => stdout
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(ToString::to_string),
    }
}

pub fn parse_scrcpy_version(stdout: &str) -> Option<String> {
    let first = stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
    let rest = first.strip_prefix("scrcpy ").unwrap_or(first);
    let token = rest.split_whitespace().next()?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

pub fn parse_scrcpy_filename_version(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let stripped = name
        .strip_prefix("scrcpy-server-v")
        .or_else(|| name.strip_prefix("scrcpy-server-"))?;
    let clean = stripped.strip_suffix(".jar").unwrap_or(stripped).trim();
    if !clean.is_empty() && clean.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        Some(clean.to_string())
    } else {
        None
    }
}

pub fn parse_hdc_version(stdout: &str) -> Option<String> {
    let first = stdout.lines().map(str::trim).find(|l| !l.is_empty())?;
    let clean = first
        .strip_prefix("Ver:")
        .or_else(|| first.strip_prefix("ver:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(first);
    Some(clean.to_string())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_xcodebuild_version(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(ToString::to_string)
}

async fn probe_adb_version(adb_path: &Path) -> Option<String> {
    let out = run_argv_bounded(adb_path, &["--version"], PROBE_TIMEOUT)
        .await
        .ok()?;
    if !out.success {
        return None;
    }
    parse_adb_version(&out.stdout)
}

async fn probe_scrcpy_version(scrcpy_server_path: &Path) -> Option<String> {
    if let Some(v) = parse_scrcpy_filename_version(scrcpy_server_path) {
        return Some(v);
    }
    let scrcpy_bin = scrcpy_server_path
        .parent()
        .map(|d| {
            d.join(if cfg!(windows) {
                "scrcpy.exe"
            } else {
                "scrcpy"
            })
        })
        .filter(|p| p.is_file())
        .or_else(|| find_in_path("scrcpy"))
        .or_else(|| {
            let candidate = PathBuf::from("/opt/homebrew/bin/scrcpy");
            candidate.is_file().then_some(candidate)
        })?;
    let out = run_argv_bounded(&scrcpy_bin, &["--version"], PROBE_TIMEOUT)
        .await
        .ok()?;
    if !out.success {
        return None;
    }
    parse_scrcpy_version(&out.stdout)
}

async fn probe_hdc_version(hdc_path: &Path) -> Option<String> {
    let out = run_argv_bounded(hdc_path, &["-v"], PROBE_TIMEOUT)
        .await
        .ok()?;
    if !out.success {
        return None;
    }
    let combined = if out.stdout.trim().is_empty() {
        &out.stderr
    } else {
        &out.stdout
    };
    parse_hdc_version(combined)
}

async fn probe_host_diagnostics() -> HostDiagnostics {
    let os = std::env::consts::OS.to_string();
    let arch = std::env::consts::ARCH.to_string();
    let platform = Platform::current_host();

    #[cfg(target_os = "macos")]
    {
        use mgo_backends::{macos_accessibility_trusted, macos_display_size};
        let accessibility_trusted = macos_accessibility_trusted();
        let (mw, mh) = macos_display_size();
        let display_size = (mw > 0 && mh > 0).then_some([mw, mh]);
        let screencapture_path = [PathBuf::from("/usr/sbin/screencapture")]
            .into_iter()
            .find(|p| p.is_file())
            .or_else(|| find_in_path("screencapture"))
            .map(|p| p.display().to_string());
        let desktop_ready =
            accessibility_trusted && screencapture_path.is_some() && display_size.is_some();
        let desktop_summary = if desktop_ready {
            let [w, h] = display_size.unwrap_or([0, 0]);
            format!("macOS desktop ready ({w}x{h}, TCC Accessibility trusted, screencapture found)")
        } else if screencapture_path.is_none() {
            "macOS screencapture binary not found".to_string()
        } else if !accessibility_trusted {
            "macOS TCC Accessibility not granted (observation works; desktop input fails closed)"
                .to_string()
        } else {
            "macOS display size unavailable (headless session)".to_string()
        };
        HostDiagnostics {
            os,
            arch,
            platform,
            desktop_ready,
            desktop_summary,
            display_size,
            macos: Some(MacosHostDiagnostics {
                accessibility_trusted,
                screencapture_path,
                display_size,
                daemon_desktop_state: None,
                daemon_desktop_detail: None,
            }),
            linux: None,
            windows: None,
        }
    }

    #[cfg(target_os = "linux")]
    {
        probe_linux_host(os, arch, platform).await
    }

    #[cfg(target_os = "windows")]
    {
        probe_windows_host(os, arch, platform).await
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        HostDiagnostics {
            os,
            arch,
            platform,
            desktop_ready: false,
            desktop_summary: "unsupported host OS for local desktop probe".to_string(),
            display_size: None,
            macos: None,
            linux: None,
            windows: None,
        }
    }
}

#[cfg(target_os = "linux")]
async fn probe_linux_host(os: String, arch: String, platform: Platform) -> HostDiagnostics {
    use mgo_backends::linux::{
        LinuxDesktopBackend, LinuxDisplaySession, detect_linux_display_session,
        parse_portal_introspection,
    };

    let display = std::env::var("DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let wayland_display = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let xdg_session_type = std::env::var("XDG_SESSION_TYPE")
        .ok()
        .filter(|v| !v.trim().is_empty());

    let session = detect_linux_display_session(
        display.as_deref(),
        wayland_display.as_deref(),
        xdg_session_type.as_deref(),
    );
    let session_type = match &session {
        LinuxDisplaySession::X11 { .. } => "x11",
        LinuxDisplaySession::Wayland { .. } => "wayland",
        LinuxDisplaySession::Headless { .. } => "headless",
    }
    .to_string();

    let xdg_desktop_portal_binary = [
        PathBuf::from("/usr/libexec/xdg-desktop-portal"),
        PathBuf::from("/usr/lib/xdg-desktop-portal/xdg-desktop-portal"),
        PathBuf::from("/usr/lib/x86_64-linux-gnu/xdg-desktop-portal"),
        PathBuf::from("/usr/lib/aarch64-linux-gnu/xdg-desktop-portal"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .or_else(|| find_in_path("xdg-desktop-portal"))
    .map(|p| p.display().to_string());

    let grim_path = find_in_path("grim").map(|p| p.display().to_string());

    let (desktop_devs, portal_caps) = tokio::join!(
        async {
            let backend = LinuxDesktopBackend::new("doctor");
            tokio::time::timeout(DISCOVERY_TIMEOUT, backend.discover())
                .await
                .unwrap_or_default()
        },
        async {
            if let Some(gdbus) = find_in_path("gdbus")
                && let Ok(out) = run_argv_bounded(
                    &gdbus,
                    &[
                        "introspect",
                        "--session",
                        "--dest",
                        "org.freedesktop.portal.Desktop",
                        "--object-path",
                        "/org/freedesktop/portal/desktop",
                    ],
                    PROBE_TIMEOUT,
                )
                .await
                && out.success
            {
                return Some(parse_portal_introspection(&out.stdout));
            }
            if let Some(busctl) = find_in_path("busctl")
                && let Ok(out) = run_argv_bounded(
                    &busctl,
                    &[
                        "--user",
                        "introspect",
                        "org.freedesktop.portal.Desktop",
                        "/org/freedesktop/portal/desktop",
                    ],
                    PROBE_TIMEOUT,
                )
                .await
                && out.success
            {
                return Some(parse_portal_introspection(&out.stdout));
            }
            None
        }
    );

    let desktop_dev = desktop_devs.into_iter().next();
    let display_size = desktop_dev
        .as_ref()
        .filter(|d| d.width > 0 && d.height > 0)
        .map(|d| [d.width, d.height]);
    let desktop_ready = desktop_dev
        .as_ref()
        .is_some_and(|d| d.state == ConnectionState::Ready);
    let detail = desktop_dev.and_then(|d| d.detail);

    let portal_dbus = portal_caps
        .as_ref()
        .is_some_and(|c| c.desktop_portal_available);
    let portal_screenshot = portal_caps.as_ref().is_some_and(|c| c.screenshot_portal);
    let portal_screencast = portal_caps.as_ref().is_some_and(|c| c.screencast_portal);
    let portal_remote_desktop = portal_caps
        .as_ref()
        .is_some_and(|c| c.remote_desktop_portal);
    let xdg_desktop_portal_present = portal_dbus || xdg_desktop_portal_binary.is_some();

    let desktop_summary = match session_type.as_str() {
        "x11" if desktop_ready => {
            if let Some([w, h]) = display_size {
                format!(
                    "Linux X11 desktop ready ({w}x{h} on DISPLAY={})",
                    display.as_deref().unwrap_or("")
                )
            } else {
                format!(
                    "Linux X11 desktop ready (DISPLAY={})",
                    display.as_deref().unwrap_or("")
                )
            }
        }
        "x11" => format!(
            "Linux X11 DISPLAY={} detected but desktop probe unavailable",
            display.as_deref().unwrap_or("")
        ),
        "wayland" if xdg_desktop_portal_present => format!(
            "Linux Wayland ({}) with xdg-desktop-portal (screenshot={portal_screenshot}, screencast={portal_screencast}, remote_desktop={portal_remote_desktop}); input fails closed until portal authorized",
            wayland_display.as_deref().unwrap_or("wayland")
        ),
        "wayland" => format!(
            "Linux Wayland ({}) without xdg-desktop-portal (fails closed)",
            wayland_display.as_deref().unwrap_or("wayland")
        ),
        _ => "Linux headless session (neither DISPLAY nor WAYLAND_DISPLAY set)".to_string(),
    };

    HostDiagnostics {
        os,
        arch,
        platform,
        desktop_ready,
        desktop_summary,
        display_size,
        macos: None,
        linux: Some(LinuxHostDiagnostics {
            session_type,
            display,
            wayland_display,
            xdg_session_type,
            xdg_desktop_portal_present,
            xdg_desktop_portal_binary,
            portal_screenshot,
            portal_screencast,
            portal_remote_desktop,
            grim_path,
            detail,
        }),
        windows: None,
    }
}

#[cfg(target_os = "windows")]
async fn probe_windows_host(os: String, arch: String, platform: Platform) -> HostDiagnostics {
    use mgo_backends::windows::WindowsDesktopBackend;

    let backend = WindowsDesktopBackend::new("doctor");
    let devs = tokio::time::timeout(DISCOVERY_TIMEOUT, backend.discover())
        .await
        .unwrap_or_default();
    let dev = devs.into_iter().next();
    let desktop_session_ready = dev
        .as_ref()
        .is_some_and(|d| d.state == ConnectionState::Ready);
    let secure_desktop_active = dev
        .as_ref()
        .is_some_and(|d| d.state == ConnectionState::Unauthorized);
    let display_size = dev
        .as_ref()
        .filter(|d| d.width > 0 && d.height > 0)
        .map(|d| [d.width, d.height]);
    let detail = dev.and_then(|d| d.detail);

    let desktop_summary = if desktop_session_ready {
        if let Some([w, h]) = display_size {
            format!("Windows desktop session ready ({w}x{h}, Win32 GDI + SendInput)")
        } else {
            "Windows desktop session ready (Win32 GDI + SendInput)".to_string()
        }
    } else if secure_desktop_active {
        "Windows secure desktop / UAC active (fail-closed)".to_string()
    } else {
        "Windows desktop session unavailable (headless or no virtual screen)".to_string()
    };

    HostDiagnostics {
        os,
        arch,
        platform,
        desktop_ready: desktop_session_ready,
        desktop_summary,
        display_size,
        macos: None,
        linux: None,
        windows: Some(WindowsHostDiagnostics {
            desktop_session_ready,
            secure_desktop_active,
            display_size,
            detail,
        }),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_adb_server_port(env_val: Option<&str>) -> u16 {
    env_val
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&port| port > 0)
        .unwrap_or(5037)
}

#[cfg(windows)]
async fn probe_adb_server_listening() -> bool {
    let port = parse_adb_server_port(std::env::var("ANDROID_ADB_SERVER_PORT").ok().as_deref());
    tokio::time::timeout(
        LOOPBACK_TIMEOUT,
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

async fn probe_usbmuxd_reachability() -> (String, String, bool) {
    #[cfg(unix)]
    {
        use mgo_backends::ios::USBMUXD_SOCKET_PATH;
        let reachable = tokio::time::timeout(
            LOOPBACK_TIMEOUT,
            tokio::net::UnixStream::connect(USBMUXD_SOCKET_PATH),
        )
        .await
        .is_ok_and(|res| res.is_ok());
        (
            "unix_socket".to_string(),
            USBMUXD_SOCKET_PATH.to_string(),
            reachable,
        )
    }

    #[cfg(windows)]
    {
        use mgo_backends::ios::{USBMUXD_WINDOWS_TCP_ADDR, resolve_windows_usbmuxd_addr};
        let override_env = std::env::var("MGO_USBMUXD_ADDR").ok();
        let addr_res = resolve_windows_usbmuxd_addr(override_env.as_deref());
        let (endpoint, reachable) = match addr_res {
            Ok(sock_addr) => {
                let ok = tokio::time::timeout(
                    LOOPBACK_TIMEOUT,
                    tokio::net::TcpStream::connect(sock_addr),
                )
                .await
                .is_ok_and(|res| res.is_ok());
                (sock_addr.to_string(), ok)
            }
            Err(_) => (
                override_env.unwrap_or_else(|| USBMUXD_WINDOWS_TCP_ADDR.to_string()),
                false,
            ),
        };
        ("tcp_amds".to_string(), endpoint, reachable)
    }

    #[cfg(not(any(unix, windows)))]
    {
        ("unsupported".to_string(), String::new(), false)
    }
}

async fn probe_macos_ios_toolchain() -> (Option<String>, Option<String>, Option<String>) {
    #[cfg(target_os = "macos")]
    {
        let xcodebuild = find_in_path("xcodebuild").or_else(|| {
            let p = PathBuf::from("/usr/bin/xcodebuild");
            p.is_file().then_some(p)
        });
        let xcrun = find_in_path("xcrun").or_else(|| {
            let p = PathBuf::from("/usr/bin/xcrun");
            p.is_file().then_some(p)
        });

        let (xcodebuild_version, devicectl_path) = tokio::join!(
            async {
                let xb = xcodebuild.as_deref()?;
                let out = run_argv_bounded(xb, &["-version"], PROBE_TIMEOUT)
                    .await
                    .ok()?;
                out.success
                    .then(|| parse_xcodebuild_version(&out.stdout))
                    .flatten()
            },
            async {
                let xr = xcrun.as_deref()?;
                let out = run_argv_bounded(xr, &["--find", "devicectl"], PROBE_TIMEOUT)
                    .await
                    .ok()?;
                if !out.success {
                    return None;
                }
                let trimmed = out.stdout.trim();
                (!trimmed.is_empty() && Path::new(trimmed).is_file()).then(|| trimmed.to_string())
            }
        );

        (
            xcodebuild.map(|p| p.display().to_string()),
            xcodebuild_version,
            devicectl_path,
        )
    }

    #[cfg(not(target_os = "macos"))]
    {
        (None, None, None)
    }
}

/// Detects whether macOS `iPhone Mirroring.app` is present in `ps -eo comm=` output.
/// When running, Apple iPhone Mirroring can hold exclusive CoreMediaIO/Continuity camera access
/// and cause USB iPhone capture to output black frames.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn detect_iphone_mirroring_in_process_list(ps_stdout: &str) -> bool {
    ps_stdout.lines().map(str::trim).any(|line| {
        line == "iPhone Mirroring"
            || line.ends_with("/iPhone Mirroring")
            || line.contains("/iPhone Mirroring.app/")
    })
}

async fn probe_iphone_mirroring_running() -> bool {
    #[cfg(target_os = "macos")]
    {
        let ps_bin = [PathBuf::from("/bin/ps")]
            .into_iter()
            .find(|p| p.is_file())
            .or_else(|| find_in_path("ps"));
        let Some(ps) = ps_bin else {
            return false;
        };
        match run_argv_bounded_with_limit(
            &ps,
            &["-eo", "comm="],
            PROBE_TIMEOUT,
            MAX_PROCESS_LIST_OUTPUT_BYTES,
        )
        .await
        {
            Ok(out) if out.success => detect_iphone_mirroring_in_process_list(&out.stdout),
            _ => false,
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Queries a reachable daemon's `GET /api/v2/devices` for the live `desktop:macos-local`
/// connection state so `mgo doctor` never reports `[OK]` when the running daemon process
/// itself lacks macOS TCC permissions (`unauthorized`).
pub async fn probe_daemon_macos_desktop_state(
    daemon_url: &str,
) -> Option<(ConnectionState, Option<String>)> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LOOPBACK_TIMEOUT)
        .build()
        .ok()?;
    let url = format!("{}/api/v2/devices", daemon_url.trim_end_matches('/'));
    let resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    let devices = body.get("devices")?.as_array()?;
    for dev in devices {
        if dev.get("id").and_then(|v| v.as_str()) == Some("desktop:macos-local")
            && let Some(state_val) = dev.get("state")
            && let Ok(state) = serde_json::from_value::<ConnectionState>(state_val.clone())
        {
            let detail = dev
                .get("detail")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            return Some((state, detail));
        }
    }
    None
}

/// Reconciles local macOS host TCC probe results with the live `desktop:macos-local`
/// device state reported by the running daemon.
pub fn apply_daemon_macos_desktop_state(
    host: &mut HostDiagnostics,
    daemon_state: Option<(ConnectionState, Option<String>)>,
) {
    if host.platform != Platform::Macos {
        return;
    }
    let (Some(mac), Some((state, detail))) = (host.macos.as_mut(), daemon_state) else {
        return;
    };
    mac.daemon_desktop_state = Some(state);
    mac.daemon_desktop_detail = detail.clone();
    match state {
        ConnectionState::Unauthorized => {
            host.desktop_ready = false;
            let suffix = detail
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            if mac.accessibility_trusted {
                host.desktop_summary = format!(
                    "running mgo daemon reports desktop:macos-local unauthorized{suffix}; daemon process lacks macOS TCC permission even though this CLI shell is trusted"
                );
            } else {
                host.desktop_summary = format!(
                    "macOS TCC Accessibility not granted; running mgo daemon reports desktop:macos-local unauthorized{suffix}"
                );
            }
        }
        ConnectionState::Unavailable | ConnectionState::Offline => {
            host.desktop_ready = false;
            host.desktop_summary = format!(
                "running mgo daemon reports desktop:macos-local {state:?} (desktop control unavailable)"
            );
        }
        ConnectionState::Ready => {}
    }
}

async fn probe_daemon_readiness(daemon_url: &str) -> Option<FleetReadinessReport> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(LOOPBACK_TIMEOUT)
        .build()
        .ok()?;
    let url = format!("{}/api/v2/readiness", daemon_url.trim_end_matches('/'));
    let resp = client.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<FleetReadinessReport>().await.ok()
}

pub fn build_local_readiness_report(
    host: &HostDiagnostics,
    android: &AndroidDiagnostics,
    android_devs: &[DeviceDescriptor],
    ios_devs: &[DeviceDescriptor],
    harmony_devs: &[DeviceDescriptor],
    harmonyos: &HarmonyOsDiagnostics,
) -> FleetReadinessReport {
    let mut devices =
        Vec::with_capacity(1 + android_devs.len() + ios_devs.len() + harmony_devs.len());

    // 1. Local desktop host readiness
    let (ax_trusted, sr_granted, desktop_state, desktop_detail) = match host.platform {
        Platform::Macos => {
            let mac = host.macos.as_ref();
            let ax = mac.map(|m| m.accessibility_trusted);
            let sr = Some(macos_screen_recording_granted());
            let state = mac
                .and_then(|m| m.daemon_desktop_state)
                .unwrap_or(if host.desktop_ready {
                    ConnectionState::Ready
                } else if mac.is_some_and(|m| !m.accessibility_trusted) {
                    ConnectionState::Unauthorized
                } else {
                    ConnectionState::Unavailable
                });
            let detail = mac
                .and_then(|m| m.daemon_desktop_detail.clone())
                .or_else(|| Some(host.desktop_summary.clone()));
            (ax, sr, state, detail)
        }
        _ => (
            None,
            None,
            if host.desktop_ready {
                ConnectionState::Ready
            } else {
                ConnectionState::Unavailable
            },
            Some(host.desktop_summary.clone()),
        ),
    };
    let desktop_id = match host.platform {
        Platform::Macos => "desktop:macos-local",
        Platform::Windows => "desktop:windows-local",
        _ => "desktop:linux-local",
    };
    devices.push(evaluate_desktop_dynamic_readiness(&DesktopHostProbeInput {
        device_id: desktop_id.to_string(),
        device_name: format!("Local {:?} Desktop", host.platform),
        platform: host.platform,
        connection_state: desktop_state,
        accessibility_trusted: ax_trusted,
        screen_recording_granted: sr_granted,
        detail: desktop_detail,
        is_mock: false,
    }));

    // 2. Android attached devices
    for dev in android_devs {
        let serial = dev.id.strip_prefix("android:").unwrap_or(&dev.id);
        let probe = mgo_backends::android::cached_android_probe(serial);
        let detail_denied = dev.detail.as_deref().is_some_and(|d| {
            let l = d.to_ascii_lowercase();
            l.contains("inject_events") || l.contains("securityexception")
        });
        devices.push(evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: dev.id.clone(),
                device_name: dev.name.clone(),
                serial: serial.to_string(),
                connection_state: dev.state,
                raw_adb_state: probe.as_ref().map(|p| p.raw_state.clone()),
                manufacturer: probe.as_ref().and_then(|p| p.manufacturer.clone()),
                brand: probe.as_ref().and_then(|p| p.brand.clone()),
                model: probe
                    .as_ref()
                    .map(|p| p.model.clone())
                    .or_else(|| Some(dev.name.clone())),
                os_version: probe.as_ref().and_then(|p| p.os_version.clone()),
                has_scrcpy_server: android.scrcpy_server_path.is_some(),
                inject_events_denied: detail_denied
                    || probe.as_ref().is_some_and(|p| p.inject_events_denied),
                awake: (dev.state == ConnectionState::Ready)
                    .then(|| probe.as_ref().and_then(|p| p.awake))
                    .flatten(),
                control_verified: dev.state == ConnectionState::Ready
                    && probe
                        .as_ref()
                        .is_some_and(|p| p.stream_active && !p.inject_events_denied),
                is_mock: dev.is_mock,
            },
            None,
        ));
    }

    // 3. iOS attached devices
    for dev in ios_devs {
        let udid = dev.id.strip_prefix("ios:").unwrap_or(&dev.id);
        let probe = mgo_backends::ios::cached_ios_probe(udid);
        let is_offline = dev.state == ConnectionState::Offline;
        let is_unauth = dev.state == ConnectionState::Unauthorized;
        let runner_connected = if is_offline || is_unauth || !dev.capabilities.touch {
            false
        } else {
            probe
                .as_ref()
                .map(|p| p.runner_connected)
                .unwrap_or(dev.state == ConnectionState::Ready)
        };
        devices.push(evaluate_ios_dynamic_readiness(
            &IosHostProbeInput {
                device_id: dev.id.clone(),
                device_name: dev.name.clone(),
                udid: udid.to_string(),
                model_code: probe.as_ref().and_then(|p| p.model_code.clone()),
                os_version: probe.as_ref().and_then(|p| p.os_version.clone()),
                usb_attached: if is_offline {
                    false
                } else {
                    probe.as_ref().map(|p| p.usb_attached).unwrap_or(true)
                },
                available: if is_offline {
                    false
                } else {
                    probe.as_ref().map(|p| p.available).unwrap_or(true)
                },
                has_capture_toolchain: probe
                    .as_ref()
                    .map(|p| p.has_capture_toolchain)
                    .unwrap_or(dev.capabilities.video_stream),
                runner_connected,
                supervisor_diagnostic: if is_offline {
                    dev.detail.clone()
                } else {
                    probe
                        .as_ref()
                        .and_then(|p| p.supervisor_diagnostic.clone())
                        .or_else(|| (!runner_connected).then(|| dev.detail.clone()).flatten())
                },
                xcdevice_busy_note: probe.as_ref().and_then(|p| p.xcdevice_busy_note.clone()),
                conflict_apps: probe
                    .as_ref()
                    .map(|p| p.conflict_apps.clone())
                    .unwrap_or_default(),
                is_mock: dev.is_mock,
            },
            None,
            None,
        ));
    }

    // 4. HarmonyOS attached devices
    for dev in harmony_devs {
        let target = dev.id.strip_prefix("harmony:").unwrap_or(&dev.id);
        let probe = mgo_backends::harmonyos::cached_harmony_probe(target);
        devices.push(evaluate_harmonyos_dynamic_readiness(
            &HarmonyHostProbeInput {
                device_id: dev.id.clone(),
                device_name: dev.name.clone(),
                target: target.to_string(),
                is_desktop_2in1: probe
                    .as_ref()
                    .map(|p| p.is_desktop_2in1)
                    .unwrap_or(dev.platform == Platform::HarmonyOsDesktop),
                connection_state: dev.state,
                raw_hdc_state: probe.as_ref().map(|p| p.raw_state.clone()),
                hdc_available: harmonyos.hdc_path.is_some(),
                os_version: None,
                is_mock: dev.is_mock,
            },
            None,
        ));
    }

    FleetReadinessReport::from_devices(
        "doctor-local",
        "mgo-doctor",
        host.platform,
        now_ms(),
        false,
        devices,
        Vec::new(),
    )
}

async fn probe_daemon_health(daemon_url: &str) -> (bool, Option<u16>) {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(LOOPBACK_TIMEOUT)
        .build()
    else {
        return (false, None);
    };
    let url = format!("{}/api/v2/health", daemon_url.trim_end_matches('/'));
    match client.get(url).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            (resp.status().is_success(), Some(code))
        }
        Err(_) => (false, None),
    }
}

pub fn build_checks(
    host: &HostDiagnostics,
    android: &AndroidDiagnostics,
    ios: &IosDiagnostics,
    harmonyos: &HarmonyOsDiagnostics,
    runtime: &RuntimeDiagnostics,
) -> Vec<DoctorCheck> {
    let mut checks = Vec::with_capacity(8);

    // 1. Host desktop readiness
    let host_check = match host.platform {
        Platform::Macos => {
            if let Some(mac) = &host.macos {
                if mac.screencapture_path.is_none() {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Missing,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Ensure macOS /usr/sbin/screencapture is available on PATH".to_string(),
                        ),
                    }
                } else if mac.daemon_desktop_state == Some(ConnectionState::Unauthorized) {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Grant Accessibility & Screen Recording permissions to the running mgo / mgo.app daemon process in System Settings -> Privacy & Security, then restart the daemon".to_string(),
                        ),
                    }
                } else if matches!(
                    mac.daemon_desktop_state,
                    Some(ConnectionState::Unavailable | ConnectionState::Offline)
                ) {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Run the mgo daemon inside an active macOS Aqua GUI session and restart it".to_string(),
                        ),
                    }
                } else if !mac.accessibility_trusted {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Enable Accessibility in System Settings -> Privacy & Security -> Accessibility for your terminal or mgo".to_string(),
                        ),
                    }
                } else if mac.display_size.is_none() {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Run mgo inside an active macOS Aqua GUI session".to_string(),
                        ),
                    }
                } else {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Ok,
                        summary: host.desktop_summary.clone(),
                        fix_hint: None,
                    }
                }
            } else {
                DoctorCheck {
                    component: "host.desktop".to_string(),
                    status: CheckStatus::Warn,
                    summary: host.desktop_summary.clone(),
                    fix_hint: None,
                }
            }
        }
        Platform::Linux => {
            if let Some(lin) = &host.linux {
                match lin.session_type.as_str() {
                    "x11" if host.desktop_ready => DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Ok,
                        summary: host.desktop_summary.clone(),
                        fix_hint: None,
                    },
                    "x11" => DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Verify X11 server connectivity and XTEST extension on $DISPLAY"
                                .to_string(),
                        ),
                    },
                    "wayland" if lin.xdg_desktop_portal_present => DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Authorize xdg-desktop-portal RemoteDesktop (or switch to X11) for full Linux desktop input".to_string(),
                        ),
                    },
                    "wayland" => DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Missing,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Install xdg-desktop-portal (and grim on wlroots) or switch to an X11 session".to_string(),
                        ),
                    },
                    _ => DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Missing,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Start an X11/Wayland session or run under `xvfb-run -a` for headless Linux".to_string(),
                        ),
                    },
                }
            } else {
                DoctorCheck {
                    component: "host.desktop".to_string(),
                    status: CheckStatus::Missing,
                    summary: host.desktop_summary.clone(),
                    fix_hint: Some(
                        "Start an X11/Wayland session or run under `xvfb-run -a`".to_string(),
                    ),
                }
            }
        }
        Platform::Windows => {
            if let Some(win) = &host.windows {
                if win.desktop_session_ready {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Ok,
                        summary: host.desktop_summary.clone(),
                        fix_hint: None,
                    }
                } else if win.secure_desktop_active {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Warn,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Unlock Windows or dismiss UAC secure desktop prompt before desktop control".to_string(),
                        ),
                    }
                } else {
                    DoctorCheck {
                        component: "host.desktop".to_string(),
                        status: CheckStatus::Missing,
                        summary: host.desktop_summary.clone(),
                        fix_hint: Some(
                            "Run mgo inside an interactive Windows desktop session".to_string(),
                        ),
                    }
                }
            } else {
                DoctorCheck {
                    component: "host.desktop".to_string(),
                    status: CheckStatus::Missing,
                    summary: host.desktop_summary.clone(),
                    fix_hint: Some(
                        "Run mgo inside an interactive Windows desktop session".to_string(),
                    ),
                }
            }
        }
        _ => DoctorCheck {
            component: "host.desktop".to_string(),
            status: if host.desktop_ready {
                CheckStatus::Ok
            } else {
                CheckStatus::Warn
            },
            summary: host.desktop_summary.clone(),
            fix_hint: None,
        },
    };
    checks.push(host_check);

    // 2. Android adb
    let adb_fix = match host.platform {
        Platform::Macos => "brew install --cask android-platform-tools",
        Platform::Windows => "winget install Google.PlatformTools",
        _ => "sudo apt install android-tools-adb",
    };
    if android.adb_path.is_none() {
        checks.push(DoctorCheck {
            component: "android.adb".to_string(),
            status: CheckStatus::Missing,
            summary: "adb binary not found".to_string(),
            fix_hint: Some(format!("Install Android platform-tools: {adb_fix}")),
        });
    } else if android.devices_unauthorized > 0 {
        checks.push(DoctorCheck {
            component: "android.adb".to_string(),
            status: CheckStatus::Warn,
            summary: format!(
                "adb {} — {}/{} devices ready ({} unauthorized)",
                android.adb_version.as_deref().unwrap_or("found"),
                android.devices_ready,
                android.devices_total,
                android.devices_unauthorized
            ),
            fix_hint: Some(
                "Unlock the Android device and tap Allow on the USB debugging RSA dialog"
                    .to_string(),
            ),
        });
    } else {
        checks.push(DoctorCheck {
            component: "android.adb".to_string(),
            status: CheckStatus::Ok,
            summary: format!(
                "adb {} — {}/{} devices ready",
                android.adb_version.as_deref().unwrap_or("found"),
                android.devices_ready,
                android.devices_total
            ),
            fix_hint: None,
        });
    }

    // 3. Android scrcpy-server
    let scrcpy_fix = match host.platform {
        Platform::Macos => "brew install scrcpy (or set SCRCPY_SERVER_PATH)",
        Platform::Windows => "winget install Genymobile.scrcpy (or set SCRCPY_SERVER_PATH)",
        _ => "sudo apt install scrcpy (or set SCRCPY_SERVER_PATH)",
    };
    if let Some(path) = &android.scrcpy_server_path {
        let ver = android
            .scrcpy_server_version
            .as_deref()
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        checks.push(DoctorCheck {
            component: "android.scrcpy_server".to_string(),
            status: CheckStatus::Ok,
            summary: format!("scrcpy-server{ver} ({path})"),
            fix_hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            component: "android.scrcpy_server".to_string(),
            status: CheckStatus::Missing,
            summary: "scrcpy-server not found".to_string(),
            fix_hint: Some(format!("Install scrcpy-server: {scrcpy_fix}")),
        });
    }

    // 4. iOS usbmuxd / AMDS
    if ios.usbmuxd_reachable {
        let runner_offline = ios.devices_total > 0 && ios.devices_control_ready == 0;
        if runner_offline || ios.iphone_mirroring_running {
            let mut reasons = Vec::new();
            if runner_offline {
                reasons.push("0 control-ready (port 8187 runner offline)");
            }
            if ios.iphone_mirroring_running {
                reasons.push("iPhone Mirroring.app is running (may cause black USB capture)");
            }
            checks.push(DoctorCheck {
                component: "ios.usbmuxd".to_string(),
                status: CheckStatus::Warn,
                summary: format!(
                    "{} reachable — {}/{} ready ({} control-ready); {}",
                    ios.usbmuxd_endpoint,
                    ios.devices_ready,
                    ios.devices_total,
                    ios.devices_control_ready,
                    reasons.join("; ")
                ),
                fix_hint: Some(
                    "Quit iPhone Mirroring.app if screen is black; start MgoRunnerUITests on port 8187 for touch/nav control".to_string(),
                ),
            });
        } else {
            checks.push(DoctorCheck {
                component: "ios.usbmuxd".to_string(),
                status: CheckStatus::Ok,
                summary: format!(
                    "{} reachable — {}/{} ready ({} control-ready)",
                    ios.usbmuxd_endpoint,
                    ios.devices_ready,
                    ios.devices_total,
                    ios.devices_control_ready
                ),
                fix_hint: None,
            });
        }
    } else {
        let ios_fix = match host.platform {
            Platform::Windows => {
                "Install Apple Devices (or iTunes) so AMDS listens on 127.0.0.1:27015"
            }
            Platform::Linux => "sudo apt install usbmuxd && sudo systemctl start usbmuxd",
            _ => "Ensure macOS usbmuxd daemon is running and /var/run/usbmuxd is accessible",
        };
        checks.push(DoctorCheck {
            component: "ios.usbmuxd".to_string(),
            status: CheckStatus::Missing,
            summary: format!("{} not reachable", ios.usbmuxd_endpoint),
            fix_hint: Some(ios_fix.to_string()),
        });
    }

    // 5. macOS iOS Xcode / devicectl toolchain
    if host.platform == Platform::Macos {
        if ios.xcodebuild_path.is_some()
            && ios.xcodebuild_version.is_some()
            && ios.devicectl_available
        {
            checks.push(DoctorCheck {
                component: "ios.toolchain".to_string(),
                status: CheckStatus::Ok,
                summary: format!(
                    "{} + devicectl ready",
                    ios.xcodebuild_version.as_deref().unwrap_or("xcodebuild")
                ),
                fix_hint: None,
            });
        } else if ios.xcodebuild_path.is_some() {
            checks.push(DoctorCheck {
                component: "ios.toolchain".to_string(),
                status: CheckStatus::Warn,
                summary: "xcodebuild binary present but full Xcode / devicectl not active"
                    .to_string(),
                fix_hint: Some(
                    "Select full Xcode toolchain: sudo xcode-select -s /Applications/Xcode.app/Contents/Developer".to_string(),
                ),
            });
        } else {
            checks.push(DoctorCheck {
                component: "ios.toolchain".to_string(),
                status: CheckStatus::Missing,
                summary: "xcodebuild / devicectl not found".to_string(),
                fix_hint: Some(
                    "Install Xcode from the App Store and run: xcode-select --install".to_string(),
                ),
            });
        }
    }

    // 6. HarmonyOS hdc
    if harmonyos.hdc_path.is_some() {
        let ver = harmonyos
            .hdc_version
            .as_deref()
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        checks.push(DoctorCheck {
            component: "harmonyos.hdc".to_string(),
            status: CheckStatus::Ok,
            summary: format!(
                "hdc{ver} — {}/{} ready (phone={}, 2in1={})",
                harmonyos.devices_ready,
                harmonyos.devices_total,
                harmonyos.phone_devices,
                harmonyos.desktop_2in1_devices
            ),
            fix_hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            component: "harmonyos.hdc".to_string(),
            status: CheckStatus::Missing,
            summary: "hdc binary not found".to_string(),
            fix_hint: Some(
                "Install HarmonyOS SDK / DevEco Studio CLI tools and add `hdc` to PATH (or set HDC_BIN)".to_string(),
            ),
        });
    }

    // 7. Runtime mgo daemon
    if runtime.daemon_reachable {
        checks.push(DoctorCheck {
            component: "runtime.daemon".to_string(),
            status: CheckStatus::Ok,
            summary: format!("mgo daemon reachable at {}", runtime.daemon_url),
            fix_hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            component: "runtime.daemon".to_string(),
            status: CheckStatus::Warn,
            summary: format!("mgo daemon not reachable at {}", runtime.daemon_url),
            fix_hint: Some("Start the local daemon with: mgo daemon".to_string()),
        });
    }

    // 8. Runtime mgo-desktop binary
    if let Some(path) = &runtime.mgo_desktop_path {
        checks.push(DoctorCheck {
            component: "runtime.mgo_desktop".to_string(),
            status: CheckStatus::Ok,
            summary: format!("mgo-desktop ready ({path})"),
            fix_hint: None,
        });
    } else {
        checks.push(DoctorCheck {
            component: "runtime.mgo_desktop".to_string(),
            status: CheckStatus::Missing,
            summary: "mgo-desktop binary not found alongside mgo or in PATH".to_string(),
            fix_hint: Some(
                "Build or install mgo-desktop: cargo build --release -p mgo-desktop".to_string(),
            ),
        });
    }

    checks
}

pub async fn run_doctor(daemon_url: &str) -> DoctorReport {
    let adb_path_buf = discover_adb_binary();
    let scrcpy_path_buf = discover_scrcpy_server_path();
    let ffmpeg_path_buf = discover_ffmpeg_binary();
    let hdc_path_buf = discover_hdc_binary();
    let current_exe = std::env::current_exe().ok();
    let path_dirs = current_path_dirs();
    let mgo_desktop_path_buf =
        discover_mgo_desktop_path_with(current_exe.as_deref(), &path_dirs, cfg!(windows));

    let (
        mut host,
        adb_version,
        scrcpy_server_version,
        android_devs,
        usbmuxd_probe,
        ios_devs,
        ios_toolchain,
        iphone_mirroring_running,
        hdc_version,
        harmony_devs,
        daemon_health,
    ) = tokio::join!(
        probe_host_diagnostics(),
        async {
            match adb_path_buf.as_deref() {
                Some(p) => probe_adb_version(p).await,
                None => None,
            }
        },
        async {
            match scrcpy_path_buf.as_deref() {
                Some(p) => probe_scrcpy_version(p).await,
                None => None,
            }
        },
        async {
            if adb_path_buf.is_none() {
                return Vec::new();
            }
            // On Windows, `adb.exe devices -l` auto-spawns a detached `adb.exe fork-server`
            // daemon when no ADB server is listening, which inherits piped stdio handles and
            // can wedge Tokio's blocking-pool pipe reader past `DISCOVERY_TIMEOUT`. Keep
            // `mgo doctor` strictly read-only on Windows by only querying live devices when an
            // ADB server is already listening on loopback.
            #[cfg(windows)]
            if !probe_adb_server_listening().await {
                return Vec::new();
            }
            let android = AndroidBackend::new("doctor");
            tokio::time::timeout(DISCOVERY_TIMEOUT, android.discover())
                .await
                .unwrap_or_default()
        },
        probe_usbmuxd_reachability(),
        async {
            let ios = IosBackend::new("doctor");
            tokio::time::timeout(DISCOVERY_TIMEOUT, ios.discover())
                .await
                .unwrap_or_default()
        },
        probe_macos_ios_toolchain(),
        probe_iphone_mirroring_running(),
        async {
            match hdc_path_buf.as_deref() {
                Some(p) => probe_hdc_version(p).await,
                None => None,
            }
        },
        async {
            let Some(hdc) = hdc_path_buf.clone() else {
                return Vec::new();
            };
            let harmony = HarmonyOsBackend::with_hdc_bin("doctor", Some(hdc));
            tokio::time::timeout(DISCOVERY_TIMEOUT, harmony.discover())
                .await
                .unwrap_or_default()
        },
        probe_daemon_health(daemon_url),
    );

    let android_ready = android_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready)
        .count();
    let android_unauth = android_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Unauthorized)
        .count();

    let ios_ready = ios_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready)
        .count();
    let ios_control_ready = ios_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready && d.capabilities.touch)
        .count();

    let harmony_ready = harmony_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready)
        .count();
    let harmony_phones = harmony_devs
        .iter()
        .filter(|d| d.platform == Platform::HarmonyOs)
        .count();
    let harmony_desktop_2in1 = harmony_devs
        .iter()
        .filter(|d| d.platform == Platform::HarmonyOsDesktop)
        .count();

    let adb_path = adb_path_buf.map(|p| p.display().to_string());
    let scrcpy_server_path = scrcpy_path_buf.map(|p| p.display().to_string());
    let ffmpeg_path = ffmpeg_path_buf.map(|p| p.display().to_string());
    let hdc_path = hdc_path_buf.map(|p| p.display().to_string());
    let mgo_desktop_path = mgo_desktop_path_buf.map(|p| p.display().to_string());

    let android = AndroidDiagnostics {
        adb_path: adb_path.clone(),
        adb_version,
        scrcpy_server_path: scrcpy_server_path.clone(),
        scrcpy_server_version,
        ffmpeg_path: ffmpeg_path.clone(),
        devices_total: android_devs.len(),
        devices_ready: android_ready,
        devices_unauthorized: android_unauth,
    };

    let (usbmuxd_transport, usbmuxd_endpoint, usbmuxd_reachable) = usbmuxd_probe;
    let (xcodebuild_path, xcodebuild_version, devicectl_path) = ios_toolchain;
    let ios = IosDiagnostics {
        usbmuxd_transport,
        usbmuxd_endpoint,
        usbmuxd_reachable,
        devices_total: ios_devs.len(),
        devices_ready: ios_ready,
        devices_control_ready: ios_control_ready,
        xcodebuild_path,
        xcodebuild_version,
        devicectl_available: devicectl_path.is_some(),
        devicectl_path,
        iphone_mirroring_running,
    };

    let harmonyos = HarmonyOsDiagnostics {
        hdc_path: hdc_path.clone(),
        hdc_version,
        devices_total: harmony_devs.len(),
        devices_ready: harmony_ready,
        phone_devices: harmony_phones,
        desktop_2in1_devices: harmony_desktop_2in1,
    };

    let (daemon_reachable, daemon_health_status) = daemon_health;
    if daemon_reachable && host.platform == Platform::Macos {
        let daemon_macos = probe_daemon_macos_desktop_state(daemon_url).await;
        apply_daemon_macos_desktop_state(&mut host, daemon_macos);
    }
    let daemon_readiness = if daemon_reachable {
        probe_daemon_readiness(daemon_url).await
    } else {
        None
    };
    let readiness = Some(daemon_readiness.unwrap_or_else(|| {
        build_local_readiness_report(
            &host,
            &android,
            &android_devs,
            &ios_devs,
            &harmony_devs,
            &harmonyos,
        )
    }));
    let runtime = RuntimeDiagnostics {
        daemon_url: daemon_url.to_string(),
        daemon_reachable,
        daemon_health_status,
        mgo_desktop_available: mgo_desktop_path.is_some(),
        mgo_desktop_path,
    };

    let checks = build_checks(&host, &android, &ios, &harmonyos, &runtime);
    let macos_accessibility_trusted = host.macos.as_ref().is_some_and(|m| m.accessibility_trusted);
    let macos_display_size = host.macos.as_ref().and_then(|m| m.display_size);

    DoctorReport {
        host_platform: host.platform,
        adb_path,
        scrcpy_server_path,
        ffmpeg_path,
        hdc_path,
        android_devices_total: android.devices_total,
        android_devices_ready: android.devices_ready,
        android_devices_unauthorized: android.devices_unauthorized,
        ios_devices_total: ios.devices_total,
        ios_devices_ready: ios.devices_ready,
        ios_devices_control_ready: ios.devices_control_ready,
        ios_devices: ios_devs,
        macos_accessibility_trusted,
        macos_display_size,
        daemon_url: daemon_url.to_string(),
        daemon_reachable,
        readiness,
        host,
        android,
        ios,
        harmonyos,
        runtime,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;
    use uuid::Uuid;

    fn sample_report(
        host: HostDiagnostics,
        android: AndroidDiagnostics,
        ios: IosDiagnostics,
        harmonyos: HarmonyOsDiagnostics,
        runtime: RuntimeDiagnostics,
    ) -> DoctorReport {
        let checks = build_checks(&host, &android, &ios, &harmonyos, &runtime);
        let macos_accessibility_trusted =
            host.macos.as_ref().is_some_and(|m| m.accessibility_trusted);
        let macos_display_size = host.macos.as_ref().and_then(|m| m.display_size);
        DoctorReport {
            host_platform: host.platform,
            adb_path: android.adb_path.clone(),
            scrcpy_server_path: android.scrcpy_server_path.clone(),
            ffmpeg_path: android.ffmpeg_path.clone(),
            hdc_path: harmonyos.hdc_path.clone(),
            android_devices_total: android.devices_total,
            android_devices_ready: android.devices_ready,
            android_devices_unauthorized: android.devices_unauthorized,
            ios_devices_total: ios.devices_total,
            ios_devices_ready: ios.devices_ready,
            ios_devices_control_ready: ios.devices_control_ready,
            ios_devices: Vec::new(),
            macos_accessibility_trusted,
            macos_display_size,
            daemon_url: runtime.daemon_url.clone(),
            daemon_reachable: runtime.daemon_reachable,
            readiness: None,
            host,
            android,
            ios,
            harmonyos,
            runtime,
            checks,
        }
    }

    fn all_ready_macos_report() -> DoctorReport {
        sample_report(
            HostDiagnostics {
                os: "macos".into(),
                arch: "aarch64".into(),
                platform: Platform::Macos,
                desktop_ready: true,
                desktop_summary:
                    "macOS desktop ready (1440x900, TCC Accessibility trusted, screencapture found)"
                        .into(),
                display_size: Some([1440, 900]),
                macos: Some(MacosHostDiagnostics {
                    accessibility_trusted: true,
                    screencapture_path: Some("/usr/sbin/screencapture".into()),
                    display_size: Some([1440, 900]),
                    daemon_desktop_state: None,
                    daemon_desktop_detail: None,
                }),
                linux: None,
                windows: None,
            },
            AndroidDiagnostics {
                adb_path: Some("/usr/local/bin/adb".into()),
                adb_version: Some("1.0.41 (37.0.1)".into()),
                scrcpy_server_path: Some("/opt/homebrew/share/scrcpy/scrcpy-server".into()),
                scrcpy_server_version: Some("5.0.1".into()),
                ffmpeg_path: Some("/opt/homebrew/bin/ffmpeg".into()),
                devices_total: 2,
                devices_ready: 2,
                devices_unauthorized: 0,
            },
            IosDiagnostics {
                usbmuxd_transport: "unix_socket".into(),
                usbmuxd_endpoint: "/var/run/usbmuxd".into(),
                usbmuxd_reachable: true,
                devices_total: 1,
                devices_ready: 1,
                devices_control_ready: 1,
                xcodebuild_path: Some("/usr/bin/xcodebuild".into()),
                xcodebuild_version: Some("Xcode 26.3".into()),
                devicectl_available: true,
                devicectl_path: Some(
                    "/Applications/Xcode.app/Contents/Developer/usr/bin/devicectl".into(),
                ),
                iphone_mirroring_running: false,
            },
            HarmonyOsDiagnostics {
                hdc_path: Some("/opt/harmony/toolchains/hdc".into()),
                hdc_version: Some("3.1.0e".into()),
                devices_total: 2,
                devices_ready: 2,
                phone_devices: 1,
                desktop_2in1_devices: 1,
            },
            RuntimeDiagnostics {
                daemon_url: "http://127.0.0.1:17320".into(),
                daemon_reachable: true,
                daemon_health_status: Some(200),
                mgo_desktop_path: Some("/usr/local/bin/mgo-desktop".into()),
                mgo_desktop_available: true,
            },
        )
    }

    #[test]
    fn doctor_report_json_serialization_and_backwards_compat() {
        let report = all_ready_macos_report();
        let json_str = serde_json::to_string_pretty(&report).expect("serialize doctor report");
        let val: serde_json::Value = serde_json::from_str(&json_str).expect("parse JSON");

        // Structured Phase 2 fields
        assert_eq!(val["host"]["os"], "macos");
        assert_eq!(val["host"]["arch"], "aarch64");
        assert_eq!(val["host"]["desktop_ready"], true);
        assert_eq!(val["android"]["adb_version"], "1.0.41 (37.0.1)");
        assert_eq!(val["android"]["scrcpy_server_version"], "5.0.1");
        assert_eq!(val["ios"]["usbmuxd_reachable"], true);
        assert_eq!(val["ios"]["devicectl_available"], true);
        assert_eq!(val["harmonyos"]["phone_devices"], 1);
        assert_eq!(val["harmonyos"]["desktop_2in1_devices"], 1);
        assert_eq!(val["runtime"]["daemon_reachable"], true);
        assert_eq!(val["runtime"]["mgo_desktop_available"], true);

        // Structured checks array contains exact schema keys
        let checks = val["checks"].as_array().expect("checks array");
        assert_eq!(checks.len(), 8);
        for c in checks {
            assert!(c.get("component").is_some());
            assert_eq!(c["status"], "ok");
            assert!(c.get("summary").is_some());
            assert!(c.get("fix_hint").is_some());
        }

        // Backwards-compatible top-level fields
        assert_eq!(val["host_platform"], "macos");
        assert_eq!(val["macos_accessibility_trusted"], true);
        assert_eq!(val["daemon_reachable"], true);
        assert_eq!(val["android_devices_ready"], 2);
        assert_eq!(val["ios_devices_control_ready"], 1);

        // Full roundtrip deserialization
        let decoded: DoctorReport = serde_json::from_str(&json_str).expect("deserialize report");
        assert_eq!(decoded.missing_check_count(), 0);
        assert!(!decoded.has_missing_checks());
        assert!(decoded.evaluate_strict_exit(true).is_ok());
    }

    #[test]
    fn check_classification_warn_missing_and_strict_exit_behavior() {
        let host = HostDiagnostics {
            os: "linux".into(),
            arch: "x86_64".into(),
            platform: Platform::Linux,
            desktop_ready: false,
            desktop_summary: "Linux Wayland (wayland-0) with xdg-desktop-portal".into(),
            display_size: None,
            macos: None,
            linux: Some(LinuxHostDiagnostics {
                session_type: "wayland".into(),
                display: None,
                wayland_display: Some("wayland-0".into()),
                xdg_session_type: Some("wayland".into()),
                xdg_desktop_portal_present: true,
                xdg_desktop_portal_binary: Some("/usr/libexec/xdg-desktop-portal".into()),
                portal_screenshot: true,
                portal_screencast: true,
                portal_remote_desktop: true,
                grim_path: None,
                detail: None,
            }),
            windows: None,
        };
        let android = AndroidDiagnostics {
            adb_path: Some("/usr/bin/adb".into()),
            adb_version: Some("1.0.41".into()),
            scrcpy_server_path: None,
            scrcpy_server_version: None,
            ffmpeg_path: None,
            devices_total: 1,
            devices_ready: 0,
            devices_unauthorized: 1,
        };
        let ios = IosDiagnostics {
            usbmuxd_transport: "unix_socket".into(),
            usbmuxd_endpoint: "/var/run/usbmuxd".into(),
            usbmuxd_reachable: false,
            devices_total: 0,
            devices_ready: 0,
            devices_control_ready: 0,
            xcodebuild_path: None,
            xcodebuild_version: None,
            devicectl_available: false,
            devicectl_path: None,
            iphone_mirroring_running: false,
        };
        let harmonyos = HarmonyOsDiagnostics {
            hdc_path: None,
            hdc_version: None,
            devices_total: 0,
            devices_ready: 0,
            phone_devices: 0,
            desktop_2in1_devices: 0,
        };
        let runtime = RuntimeDiagnostics {
            daemon_url: "http://127.0.0.1:17320".into(),
            daemon_reachable: false,
            daemon_health_status: None,
            mgo_desktop_path: None,
            mgo_desktop_available: false,
        };

        let report = sample_report(host, android, ios, harmonyos, runtime);
        let by_name = |name: &str| {
            report
                .checks
                .iter()
                .find(|c| c.component == name)
                .expect(name)
        };

        assert_eq!(by_name("host.desktop").status, CheckStatus::Warn);
        assert!(by_name("host.desktop").fix_hint.is_some());
        assert_eq!(by_name("android.adb").status, CheckStatus::Warn);
        assert_eq!(
            by_name("android.scrcpy_server").status,
            CheckStatus::Missing
        );
        assert_eq!(by_name("ios.usbmuxd").status, CheckStatus::Missing);
        assert_eq!(by_name("harmonyos.hdc").status, CheckStatus::Missing);
        assert_eq!(by_name("runtime.daemon").status, CheckStatus::Warn);
        assert_eq!(by_name("runtime.mgo_desktop").status, CheckStatus::Missing);

        // Non-strict mode stays exit-0 even with missing checks (headless CI safe)
        assert!(report.evaluate_strict_exit(false).is_ok());
        // Strict mode fails when any check is `missing`
        let err = report.evaluate_strict_exit(true).unwrap_err();
        assert!(err.contains("4 missing check(s)"));
        assert!(err.contains("android.scrcpy_server"));
        assert!(err.contains("runtime.mgo_desktop"));

        // Human output includes tags, fix hints, and lowercase `mgo`
        let human = report.format_human();
        assert!(human.starts_with("mgo doctor — linux/x86_64"));
        assert!(human.contains("[WARN]"));
        assert!(human.contains("[MISSING]"));
        assert!(human.contains("fix:"));
        assert!(human.contains("summary: 0 ok, 3 warn, 4 missing"));
    }

    #[test]
    fn strict_exit_succeeds_when_only_ok_and_warn_checks_exist() {
        let mut report = all_ready_macos_report();
        report.runtime.daemon_reachable = false;
        report.runtime.daemon_health_status = None;
        report.checks = build_checks(
            &report.host,
            &report.android,
            &report.ios,
            &report.harmonyos,
            &report.runtime,
        );
        assert_eq!(report.missing_check_count(), 0);
        assert!(report.checks.iter().any(|c| c.status == CheckStatus::Warn));
        assert!(report.evaluate_strict_exit(true).is_ok());
    }

    #[test]
    fn windows_host_and_amds_check_classification() {
        let host = HostDiagnostics {
            os: "windows".into(),
            arch: "x86_64".into(),
            platform: Platform::Windows,
            desktop_ready: false,
            desktop_summary: "Windows secure desktop / UAC active (fail-closed)".into(),
            display_size: Some([1920, 1080]),
            macos: None,
            linux: None,
            windows: Some(WindowsHostDiagnostics {
                desktop_session_ready: false,
                secure_desktop_active: true,
                display_size: Some([1920, 1080]),
                detail: Some("Windows secure desktop active".into()),
            }),
        };
        let android = AndroidDiagnostics {
            adb_path: None,
            adb_version: None,
            scrcpy_server_path: None,
            scrcpy_server_version: None,
            ffmpeg_path: None,
            devices_total: 0,
            devices_ready: 0,
            devices_unauthorized: 0,
        };
        let ios = IosDiagnostics {
            usbmuxd_transport: "tcp_amds".into(),
            usbmuxd_endpoint: "127.0.0.1:27015".into(),
            usbmuxd_reachable: false,
            devices_total: 0,
            devices_ready: 0,
            devices_control_ready: 0,
            xcodebuild_path: None,
            xcodebuild_version: None,
            devicectl_available: false,
            devicectl_path: None,
            iphone_mirroring_running: false,
        };
        let harmonyos = HarmonyOsDiagnostics {
            hdc_path: None,
            hdc_version: None,
            devices_total: 0,
            devices_ready: 0,
            phone_devices: 0,
            desktop_2in1_devices: 0,
        };
        let runtime = RuntimeDiagnostics {
            daemon_url: "http://127.0.0.1:17320".into(),
            daemon_reachable: true,
            daemon_health_status: Some(200),
            mgo_desktop_path: Some(r"C:\mgo\mgo-desktop.exe".into()),
            mgo_desktop_available: true,
        };

        let checks = build_checks(&host, &android, &ios, &harmonyos, &runtime);
        let find = |name: &str| checks.iter().find(|c| c.component == name).unwrap();
        assert_eq!(find("host.desktop").status, CheckStatus::Warn);
        assert_eq!(find("android.adb").status, CheckStatus::Missing);
        assert!(
            find("android.adb")
                .fix_hint
                .as_deref()
                .unwrap()
                .contains("winget")
        );
        assert!(
            find("ios.usbmuxd")
                .fix_hint
                .as_deref()
                .unwrap()
                .contains("127.0.0.1:27015")
        );
        assert!(checks.iter().all(|c| c.component != "ios.toolchain"));
    }

    #[test]
    fn linux_headless_and_x11_check_classification() {
        let base_android = AndroidDiagnostics {
            adb_path: Some("/usr/bin/adb".into()),
            adb_version: Some("1.0.41".into()),
            scrcpy_server_path: Some("/usr/share/scrcpy/scrcpy-server".into()),
            scrcpy_server_version: Some("3.1".into()),
            ffmpeg_path: None,
            devices_total: 0,
            devices_ready: 0,
            devices_unauthorized: 0,
        };
        let base_ios = IosDiagnostics {
            usbmuxd_transport: "unix_socket".into(),
            usbmuxd_endpoint: "/var/run/usbmuxd".into(),
            usbmuxd_reachable: true,
            devices_total: 0,
            devices_ready: 0,
            devices_control_ready: 0,
            xcodebuild_path: None,
            xcodebuild_version: None,
            devicectl_available: false,
            devicectl_path: None,
            iphone_mirroring_running: false,
        };
        let base_harmony = HarmonyOsDiagnostics {
            hdc_path: Some("/opt/hdc".into()),
            hdc_version: Some("3.1.0e".into()),
            devices_total: 1,
            devices_ready: 1,
            phone_devices: 0,
            desktop_2in1_devices: 1,
        };
        let base_runtime = RuntimeDiagnostics {
            daemon_url: "http://127.0.0.1:17320".into(),
            daemon_reachable: true,
            daemon_health_status: Some(200),
            mgo_desktop_path: Some("/usr/local/bin/mgo-desktop".into()),
            mgo_desktop_available: true,
        };

        let headless_host = HostDiagnostics {
            os: "linux".into(),
            arch: "x86_64".into(),
            platform: Platform::Linux,
            desktop_ready: false,
            desktop_summary: "Linux headless session".into(),
            display_size: None,
            macos: None,
            linux: Some(LinuxHostDiagnostics {
                session_type: "headless".into(),
                display: None,
                wayland_display: None,
                xdg_session_type: None,
                xdg_desktop_portal_present: false,
                xdg_desktop_portal_binary: None,
                portal_screenshot: false,
                portal_screencast: false,
                portal_remote_desktop: false,
                grim_path: None,
                detail: None,
            }),
            windows: None,
        };
        let checks = build_checks(
            &headless_host,
            &base_android,
            &base_ios,
            &base_harmony,
            &base_runtime,
        );
        assert_eq!(checks[0].status, CheckStatus::Missing);

        let x11_host = HostDiagnostics {
            os: "linux".into(),
            arch: "x86_64".into(),
            platform: Platform::Linux,
            desktop_ready: true,
            desktop_summary: "Linux X11 desktop ready (1280x720 on DISPLAY=:99)".into(),
            display_size: Some([1280, 720]),
            macos: None,
            linux: Some(LinuxHostDiagnostics {
                session_type: "x11".into(),
                display: Some(":99".into()),
                wayland_display: None,
                xdg_session_type: Some("x11".into()),
                xdg_desktop_portal_present: false,
                xdg_desktop_portal_binary: None,
                portal_screenshot: false,
                portal_screencast: false,
                portal_remote_desktop: false,
                grim_path: None,
                detail: None,
            }),
            windows: None,
        };
        let x11_checks = build_checks(
            &x11_host,
            &base_android,
            &base_ios,
            &base_harmony,
            &base_runtime,
        );
        assert_eq!(x11_checks[0].status, CheckStatus::Ok);
        assert!(x11_checks.iter().all(|c| c.status == CheckStatus::Ok));
    }

    #[test]
    fn version_parsers_extract_clean_strings() {
        let adb_out = "Android Debug Bridge version 1.0.41\nVersion 37.0.1-15733141\nInstalled as /usr/bin/adb\n";
        assert_eq!(
            parse_adb_version(adb_out).as_deref(),
            Some("1.0.41 (37.0.1-15733141)")
        );
        assert_eq!(
            parse_scrcpy_version("scrcpy 5.0.1 <https://github.com/Genymobile/scrcpy>\n")
                .as_deref(),
            Some("5.0.1")
        );
        assert_eq!(
            parse_scrcpy_filename_version(Path::new("/tmp/scrcpy-server-v3.1.jar")).as_deref(),
            Some("3.1")
        );
        assert_eq!(
            parse_scrcpy_filename_version(Path::new("/opt/homebrew/share/scrcpy/scrcpy-server")),
            None
        );
        assert_eq!(
            parse_hdc_version("Ver: 3.1.0e\n").as_deref(),
            Some("3.1.0e")
        );
        assert_eq!(
            parse_xcodebuild_version("Xcode 26.3\nBuild version 17C529\n").as_deref(),
            Some("Xcode 26.3")
        );
    }

    #[test]
    fn scrcpy_and_mgo_desktop_discovery_helpers() {
        let tmp = std::env::temp_dir().join(format!("mgo-doctor-test-{}", Uuid::new_v4()));
        let bin_dir = tmp.join("bin");
        let share_dir = tmp.join("share").join("scrcpy");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&share_dir).unwrap();

        let env_server = tmp.join("custom-scrcpy-server-v3.2");
        fs::write(&env_server, b"stub").unwrap();
        let share_server = share_dir.join("scrcpy-server");
        fs::write(&share_server, b"stub").unwrap();

        // SCRCPY_SERVER_PATH wins when MGO_SCRCPY_SERVER is unset
        let found = discover_scrcpy_server_path_with(
            None,
            Some(env_server.to_str().unwrap()),
            &[],
            std::slice::from_ref(&share_server),
            false,
        );
        assert_eq!(found.as_deref(), Some(env_server.as_path()));

        // Extra standard path fallback works
        let found_std = discover_scrcpy_server_path_with(
            None,
            None,
            &[],
            std::slice::from_ref(&share_server),
            false,
        );
        assert_eq!(found_std.as_deref(), Some(share_server.as_path()));

        // Sibling mgo-desktop beats PATH
        let desktop_name = if cfg!(windows) {
            "mgo-desktop.exe"
        } else {
            "mgo-desktop"
        };
        let fake_mgo = bin_dir.join(if cfg!(windows) { "mgo.exe" } else { "mgo" });
        let sibling_desktop = bin_dir.join(desktop_name);
        fs::write(&fake_mgo, b"stub").unwrap();
        fs::write(&sibling_desktop, b"stub").unwrap();

        let resolved = discover_mgo_desktop_path_with(Some(&fake_mgo), &[], cfg!(windows));
        assert_eq!(resolved.as_deref(), Some(sibling_desktop.as_path()));

        // PATH fallback works when current_exe has no sibling
        let other_exe = tmp.join("other").join("mgo");
        let resolved_path = discover_mgo_desktop_path_with(
            Some(&other_exe),
            std::slice::from_ref(&bin_dir),
            cfg!(windows),
        );
        assert_eq!(resolved_path.as_deref(), Some(sibling_desktop.as_path()));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn bounded_probe_enforces_timeout_and_rejects_missing_binary() {
        // Missing binary returns SpawnFailed immediately without invoking a shell
        let missing = run_argv_bounded(
            Path::new("mgo-nonexistent-binary-for-doctor-test"),
            &["--version"],
            Duration::from_millis(250),
        )
        .await;
        assert!(matches!(missing, Err(ProbeError::SpawnFailed(_))));

        // Slow command times out strictly within bounded duration on both Unix and Windows
        let start = Instant::now();
        #[cfg(unix)]
        let slow = run_argv_bounded(Path::new("sleep"), &["10"], Duration::from_millis(150)).await;
        #[cfg(windows)]
        let slow = run_argv_bounded(
            Path::new("ping"),
            &["-n", "10", "127.0.0.1"],
            Duration::from_millis(150),
        )
        .await;

        assert!(
            matches!(slow, Err(ProbeError::Timeout { .. })),
            "expected Timeout, got {slow:?}"
        );
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "bounded probe took too long: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn constants_enforce_three_second_probe_budget() {
        assert!(PROBE_TIMEOUT <= Duration::from_secs(3));
        assert!(DISCOVERY_TIMEOUT <= Duration::from_secs(3));
        assert!(LOOPBACK_TIMEOUT <= Duration::from_secs(3));
    }

    #[test]
    fn parse_adb_server_port_defaults_and_validates() {
        assert_eq!(parse_adb_server_port(None), 5037);
        assert_eq!(parse_adb_server_port(Some("")), 5037);
        assert_eq!(parse_adb_server_port(Some("0")), 5037);
        assert_eq!(parse_adb_server_port(Some("not-a-port")), 5037);
        assert_eq!(parse_adb_server_port(Some(" 5038 ")), 5038);
    }

    #[test]
    fn detect_iphone_mirroring_process_parser_cases() {
        assert!(detect_iphone_mirroring_in_process_list(
            "launchd\n/System/Applications/iPhone Mirroring.app/Contents/MacOS/iPhone Mirroring\nFinder\n"
        ));
        assert!(detect_iphone_mirroring_in_process_list(
            "WindowServer\niPhone Mirroring\n"
        ));
        assert!(!detect_iphone_mirroring_in_process_list(
            "launchd\nmgo-desktop\nQuickTime Player\n"
        ));
    }

    #[test]
    fn ios_connected_without_runner_or_with_iphone_mirroring_warns_with_fix_hint() {
        // Case 1: iPhone connected via usbmuxd, but 0 control-ready (port 8187 runner offline) -> WARN
        let mut report = all_ready_macos_report();
        report.ios.devices_total = 1;
        report.ios.devices_ready = 1;
        report.ios.devices_control_ready = 0;
        report.ios.iphone_mirroring_running = false;
        let checks = build_checks(
            &report.host,
            &report.android,
            &report.ios,
            &report.harmonyos,
            &report.runtime,
        );
        let ios_check = checks
            .iter()
            .find(|c| c.component == "ios.usbmuxd")
            .unwrap();
        assert_eq!(ios_check.status, CheckStatus::Warn);
        let hint = ios_check.fix_hint.as_deref().unwrap_or("");
        assert!(hint.contains("Quit iPhone Mirroring.app"));
        assert!(hint.contains("MgoRunnerUITests on port 8187"));

        // Case 2: iPhone Mirroring.app running on macOS -> WARN even if runner is ready
        report.ios.devices_control_ready = 1;
        report.ios.iphone_mirroring_running = true;
        let checks2 = build_checks(
            &report.host,
            &report.android,
            &report.ios,
            &report.harmonyos,
            &report.runtime,
        );
        let ios_check2 = checks2
            .iter()
            .find(|c| c.component == "ios.usbmuxd")
            .unwrap();
        assert_eq!(ios_check2.status, CheckStatus::Warn);
        assert!(ios_check2.summary.contains("iPhone Mirroring.app"));
        assert!(
            ios_check2
                .fix_hint
                .as_deref()
                .unwrap_or("")
                .contains("port 8187")
        );
    }

    #[tokio::test]
    async fn macos_doctor_cross_checks_running_daemon_unauthorized_desktop_state() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        // Spin up a loopback mock HTTP server reporting `desktop:macos-local` as `unauthorized`.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                let body = serde_json::json!({
                    "devices": [{
                        "id": "desktop:macos-local",
                        "state": "unauthorized",
                        "detail": "macOS Accessibility permission missing for mgo.app"
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let daemon_url = format!("http://{addr}");
        let probed = probe_daemon_macos_desktop_state(&daemon_url).await;
        let _ = srv.await;

        assert_eq!(
            probed,
            Some((
                ConnectionState::Unauthorized,
                Some("macOS Accessibility permission missing for mgo.app".to_string())
            ))
        );

        // Even when the local CLI shell has accessibility_trusted = true, daemon reporting
        // `unauthorized` MUST flip `host.desktop` from [OK] to [WARN] and `desktop_ready = false`!
        let mut report = all_ready_macos_report();
        assert!(report.host.desktop_ready);
        apply_daemon_macos_desktop_state(&mut report.host, probed);
        assert!(!report.host.desktop_ready);
        assert_eq!(
            report
                .host
                .macos
                .as_ref()
                .and_then(|m| m.daemon_desktop_state),
            Some(ConnectionState::Unauthorized)
        );

        let checks = build_checks(
            &report.host,
            &report.android,
            &report.ios,
            &report.harmonyos,
            &report.runtime,
        );
        let host_check = checks
            .iter()
            .find(|c| c.component == "host.desktop")
            .unwrap();
        assert_eq!(host_check.status, CheckStatus::Warn);
        assert!(host_check.summary.contains("unauthorized"));
        assert!(
            host_check
                .fix_hint
                .as_deref()
                .unwrap_or("")
                .contains("Privacy & Security")
        );
    }

    #[test]
    fn build_local_readiness_report_aligns_doctor_json_with_dynamic_steps_and_next_step() {
        let report = all_ready_macos_report();
        let ios_dev = DeviceDescriptor {
            id: "ios:00008101-DOCTOR-TEST".into(),
            name: "iPhone 12 Pro".into(),
            platform: Platform::Ios,
            target_kind: mgo_core::TargetKind::AttachedPhone,
            state: ConnectionState::Ready,
            is_mock: false,
            width: 1170,
            height: 2532,
            node_id: "doctor".into(),
            remote_peer_id: None,
            capabilities: mgo_core::DeviceCapabilities {
                video_stream: true,
                touch: false,
                ..Default::default()
            },
            detail: Some("Apple XCUITest runner: error: No Accounts".into()),
            display_corner_radii_px: None,
        };
        let fleet = build_local_readiness_report(
            &report.host,
            &report.android,
            &[],
            &[ios_dev],
            &[],
            &report.harmonyos,
        );
        assert_eq!(fleet.total_device_count, 2);
        assert!(!fleet.all_ready);
        assert!(fleet.next_step.is_some());
        assert_eq!(fleet.who_acts, Some(mgo_core::StepActor::Human));
        let ios = fleet
            .devices
            .iter()
            .find(|d| d.device_id == "ios:00008101-DOCTOR-TEST")
            .expect("ios device in doctor readiness");
        assert!(ios.account_slot.required);
        assert!(!ios.all_ready);
    }
}
