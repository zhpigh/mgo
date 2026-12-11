use async_trait::async_trait;
use bytes::Bytes;
#[cfg(any(target_os = "linux", test))]
use mgo_core::encode_rgba_to_png;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker, Platform,
    RgbaFrame, StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, now_ms,
    validate_app_id,
};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex, RwLock, broadcast, oneshot};
use tokio::time::{Duration, sleep, timeout};

pub const LINUX_LOCAL_DEVICE_ID: &str = "desktop:linux-local";

/// Maximum PNG screenshot payload accepted from `xdg-desktop-portal` Screenshot or `grim` (16 MiB).
pub const MAX_WAYLAND_SCREENSHOT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum D-Bus introspection output read from `gdbus` / `busctl` (256 KiB).
const MAX_PORTAL_INTROSPECT_BYTES: usize = 256 * 1024;
/// Maximum stderr bytes captured for redacted error diagnostics (16 KiB).
const MAX_SUBPROCESS_STDERR_BYTES: usize = 16 * 1024;
/// Bounded timeout for `xdg-desktop-portal` D-Bus capability probing.
pub const WAYLAND_PORTAL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounded timeout for non-invasive Wayland screenshot capture (`grim` or portal `Screenshot`).
pub const WAYLAND_SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(5);

/// Optional session environment override used for deterministic unit/integration testing
/// without mutating global process environment variables.
#[derive(Debug, Clone, Default)]
pub struct LinuxSessionEnvOverride {
    pub display: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_session_type: Option<String>,
}

/// Resolved Linux display session classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxDisplaySession {
    X11 {
        display: String,
    },
    Wayland {
        wayland_display: String,
        x11_display: Option<String>,
    },
    Headless {
        reason: String,
    },
}

/// Classifies the active Linux desktop session from `DISPLAY`, `WAYLAND_DISPLAY`, and
/// `XDG_SESSION_TYPE`.
pub fn detect_linux_display_session(
    display: Option<&str>,
    wayland_display: Option<&str>,
    xdg_session_type: Option<&str>,
) -> LinuxDisplaySession {
    let wd = wayland_display.map(str::trim).filter(|v| !v.is_empty());
    let disp = display
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let is_wayland_type =
        xdg_session_type.is_some_and(|v| v.trim().eq_ignore_ascii_case("wayland"));

    if wd.is_some() || is_wayland_type {
        return LinuxDisplaySession::Wayland {
            wayland_display: wd.unwrap_or("wayland-0").to_string(),
            x11_display: disp,
        };
    }

    match disp {
        Some(d) => LinuxDisplaySession::X11 { display: d },
        None => LinuxDisplaySession::Headless {
            reason: "DISPLAY not set; headless Linux desktop fails closed".into(),
        },
    }
}

/// Evaluates X11 vs Wayland/headless environment variables and returns the validated `DISPLAY`
/// string or an explicit fail-closed reason (`WaylandSessionUnsupported` on Wayland).
pub fn evaluate_linux_session_env(
    display: Option<&str>,
    wayland_display: Option<&str>,
    xdg_session_type: Option<&str>,
) -> Result<String, String> {
    match detect_linux_display_session(display, wayland_display, xdg_session_type) {
        LinuxDisplaySession::X11 { display } => Ok(display),
        LinuxDisplaySession::Wayland { .. } => Err(
            "WaylandSessionUnsupported: Wayland session detected; Linux X11 backend fails closed without XWayland/portal".into(),
        ),
        LinuxDisplaySession::Headless { reason } => Err(reason),
    }
}

/// Probed `xdg-desktop-portal` and wlroots screenshot capabilities for a Linux Wayland session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaylandPortalCapabilities {
    /// `org.freedesktop.portal.Desktop` is reachable on the session D-Bus.
    pub desktop_portal_available: bool,
    /// `org.freedesktop.portal.ScreenCast` interface is advertised by the desktop portal.
    pub screencast_portal: bool,
    /// `org.freedesktop.portal.RemoteDesktop` interface is advertised by the desktop portal.
    pub remote_desktop_portal: bool,
    /// `org.freedesktop.portal.Screenshot` interface is advertised by the desktop portal.
    pub screenshot_portal: bool,
    /// Non-invasive `grim` wlroots screenshot binary is available for the active Wayland socket.
    pub grim_available: bool,
    /// Explicit user authorization state for `org.freedesktop.portal.RemoteDesktop` input control.
    /// Always `false` unless a user-approved portal input session is active.
    pub remote_desktop_session_authorized: bool,
    /// Optional probe summary (redacted; never contains frame or free-text content).
    pub probe_detail: Option<String>,
}

impl WaylandPortalCapabilities {
    pub fn can_screenshot(&self) -> bool {
        self.screenshot_portal || self.grim_available
    }

    pub fn can_video_stream(&self) -> bool {
        // Only advertise live streaming when silent frame capture (`grim`) is available.
        // `org.freedesktop.portal.ScreenCast` requires interactive PipeWire consent first.
        self.grim_available
    }

    pub fn can_input_control(&self) -> bool {
        self.desktop_portal_available
            && self.remote_desktop_portal
            && self.remote_desktop_session_authorized
    }

    pub fn has_any_wayland_surface(&self) -> bool {
        self.desktop_portal_available || self.grim_available
    }
}

fn has_portal_interface(introspection: &str, interface_name: &str) -> bool {
    let gdbus_pat = format!("interface {interface_name}");
    let xml_double = format!("name=\"{interface_name}\"");
    let xml_single = format!("name='{interface_name}'");
    introspection.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed.contains(&gdbus_pat)
            || trimmed.contains(&xml_double)
            || trimmed.contains(&xml_single)
        {
            return true;
        }
        // `busctl --user introspect` table format: `<interface_name>  interface  -  -  -`
        let mut parts = trimmed.split_whitespace();
        matches!(
            (parts.next(), parts.next()),
            (Some(name), Some("interface")) if name == interface_name
        )
    })
}

/// Parses `gdbus introspect`, `busctl --user introspect`, or raw D-Bus XML introspection output
/// for `org.freedesktop.portal.Desktop` into honest `WaylandPortalCapabilities`.
pub fn parse_portal_introspection(output: &str) -> WaylandPortalCapabilities {
    let screencast_portal = has_portal_interface(output, "org.freedesktop.portal.ScreenCast");
    let remote_desktop_portal =
        has_portal_interface(output, "org.freedesktop.portal.RemoteDesktop");
    let screenshot_portal = has_portal_interface(output, "org.freedesktop.portal.Screenshot");
    let desktop_portal_available = screencast_portal
        || remote_desktop_portal
        || screenshot_portal
        || output.contains("org.freedesktop.portal.");

    WaylandPortalCapabilities {
        desktop_portal_available,
        screencast_portal,
        remote_desktop_portal,
        screenshot_portal,
        grim_available: false,
        remote_desktop_session_authorized: false,
        probe_detail: None,
    }
}

fn percent_decode_file_uri(uri: &str) -> Result<PathBuf, BackendError> {
    let raw_path = uri.strip_prefix("file://").ok_or_else(|| {
        BackendError::InvalidInput("portal screenshot URI must use file:// scheme".into())
    })?;
    if !raw_path.starts_with('/') {
        return Err(BackendError::InvalidInput(
            "portal screenshot URI must be a local absolute file:/// path".into(),
        ));
    }
    let bytes = raw_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(BackendError::InvalidInput(
                    "malformed percent-encoding in portal screenshot URI".into(),
                ));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                BackendError::InvalidInput("invalid UTF-8 in portal screenshot URI".into())
            })?;
            let val = u8::from_str_radix(hex, 16).map_err(|_| {
                BackendError::InvalidInput("invalid hex escape in portal screenshot URI".into())
            })?;
            if val == 0 {
                return Err(BackendError::InvalidInput(
                    "NUL byte rejected in portal screenshot URI".into(),
                ));
            }
            decoded.push(val);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err(BackendError::InvalidInput(
                    "NUL byte rejected in portal screenshot URI".into(),
                ));
            }
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path_str = String::from_utf8(decoded)
        .map_err(|_| BackendError::InvalidInput("non-UTF8 portal screenshot path".into()))?;
    if !path_str.starts_with('/') || path_str.split('/').any(|seg| seg == "..") {
        return Err(BackendError::InvalidInput(
            "portal screenshot path rejected (must be normalized absolute POSIX path)".into(),
        ));
    }
    let path = PathBuf::from(path_str);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(BackendError::InvalidInput(
            "portal screenshot path rejected (must be normalized absolute POSIX path)".into(),
        ));
    }
    Ok(path)
}

/// Parses `org.freedesktop.portal.Screenshot` D-Bus response output and extracts the local
/// `file:///` path when authorized, or returns an actionable fail-closed error.
pub fn parse_portal_screenshot_response(output: &str) -> Result<PathBuf, BackendError> {
    let trimmed = output.trim();
    if trimmed.contains("uint32 1")
        || trimmed.contains("AccessDenied")
        || trimmed.contains("Cancelled")
    {
        return Err(BackendError::Unauthorized(
            "xdg-desktop-portal Screenshot authorization was denied or cancelled by the user"
                .into(),
        ));
    }
    if trimmed.contains("uint32 2") {
        return Err(BackendError::Unavailable(
            "xdg-desktop-portal Screenshot returned failure code 2".into(),
        ));
    }
    if let Some(start) = trimmed.find("file:///") {
        let rest = &trimmed[start..];
        let end = rest
            .find(['\'', '"', '>', ')', '}', ',', '\n', '\r'])
            .unwrap_or(rest.len());
        return percent_decode_file_uri(&rest[..end]);
    }
    if trimmed.contains("objectpath '/org/freedesktop/portal/desktop/request/")
        || trimmed.contains("/org/freedesktop/portal/desktop/request/")
    {
        return Err(BackendError::Unauthorized(
            "xdg-desktop-portal Screenshot requires interactive portal consent / D-Bus Request.Response authorization; grant screenshot permission in your desktop portal or install grim on wlroots compositors".into(),
        ));
    }
    Err(BackendError::Unavailable(
        "xdg-desktop-portal Screenshot did not return an authorized file:/// URI".into(),
    ))
}

/// Validates size cap and genuine capture timestamp, then decodes a Wayland PNG screenshot
/// into an `RgbaFrame`.
pub fn decode_wayland_screenshot_png(
    png_bytes: &[u8],
    captured_at_ms: u64,
    max_bytes: usize,
) -> Result<RgbaFrame, BackendError> {
    if captured_at_ms == 0 {
        return Err(BackendError::Internal(
            "Wayland screenshot rejected: missing genuine capture timestamp".into(),
        ));
    }
    if png_bytes.is_empty() {
        return Err(BackendError::Unavailable(
            "Wayland screenshot returned empty payload".into(),
        ));
    }
    if png_bytes.len() > max_bytes {
        return Err(BackendError::Internal(format!(
            "Wayland screenshot payload ({} bytes) exceeded {max_bytes}-byte limit",
            png_bytes.len()
        )));
    }
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png_bytes.len() < PNG_SIG.len() || png_bytes[..8] != PNG_SIG {
        return Err(BackendError::Internal(
            "Wayland screenshot payload is not a valid PNG".into(),
        ));
    }
    decode_png_to_rgba(png_bytes, captured_at_ms).map_err(BackendError::Internal)
}

/// Builds an honest `DeviceDescriptor` for a Linux Wayland session from probed portal capabilities.
pub fn build_wayland_device_descriptor(
    node_id: &str,
    wayland_display: &str,
    caps: &WaylandPortalCapabilities,
    last_dims: (u32, u32),
) -> DeviceDescriptor {
    if !caps.has_any_wayland_surface() {
        return DeviceDescriptor {
            id: LINUX_LOCAL_DEVICE_ID.to_string(),
            name: "Linux Local Desktop".to_string(),
            platform: Platform::Linux,
            target_kind: TargetKind::LocalDesktop,
            state: ConnectionState::Unavailable,
            is_mock: false,
            width: 0,
            height: 0,
            node_id: node_id.to_string(),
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
            detail: Some(format!(
                "WaylandSessionUnsupported: Wayland session ({wayland_display}) detected, but xdg-desktop-portal (org.freedesktop.portal.Desktop) and grim are unavailable; failing closed"
            )),
            display_corner_radii_px: None,
        };
    }

    let can_screenshot = caps.can_screenshot();
    let can_stream = caps.can_video_stream();
    let can_input = caps.can_input_control();
    let state = if can_screenshot || can_input {
        ConnectionState::Ready
    } else {
        ConnectionState::Unavailable
    };

    let mut ifaces = Vec::new();
    if caps.screenshot_portal {
        ifaces.push("Screenshot");
    }
    if caps.screencast_portal {
        ifaces.push("ScreenCast");
    }
    if caps.remote_desktop_portal {
        ifaces.push("RemoteDesktop");
    }
    if caps.grim_available {
        ifaces.push("grim");
    }
    let iface_summary = if ifaces.is_empty() {
        "DesktopPortal(no observation/control interfaces)".to_string()
    } else {
        ifaces.join(", ")
    };

    let input_note = if can_input {
        "RemoteDesktop session authorized"
    } else if caps.remote_desktop_portal {
        "RemoteDesktop portal detected but session not authorized (input fails closed)"
    } else {
        "RemoteDesktop portal unavailable (input fails closed)"
    };
    let stream_note = if can_stream {
        "grim PNG stream ready"
    } else if caps.screencast_portal {
        "ScreenCast portal detected (PipeWire stream requires portal consent)"
    } else {
        "video stream unavailable"
    };

    DeviceDescriptor {
        id: LINUX_LOCAL_DEVICE_ID.to_string(),
        name: "Linux Local Desktop".to_string(),
        platform: Platform::Linux,
        target_kind: TargetKind::LocalDesktop,
        state,
        is_mock: false,
        width: last_dims.0,
        height: last_dims.1,
        node_id: node_id.to_string(),
        remote_peer_id: None,
        capabilities: DeviceCapabilities {
            video_stream: can_stream,
            screenshot_rgba: can_screenshot,
            ui_tree: false,
            touch: false,
            pointer: can_input,
            keyboard: can_input,
            text_input: can_input,
            launch_app: true,
            clipboard_readback: false,
            human_preemption: true,
        },
        detail: Some(format!(
            "Wayland ({wayland_display}) xdg-desktop-portal [{iface_summary}]; {stream_note}; {input_note}"
        )),
        display_corner_radii_px: None,
    }
}

/// Returns the fail-closed error for Wayland input injection/actions when `RemoteDesktop`
/// portal authorization has not been granted.
pub fn wayland_input_fail_closed_error(
    wayland_display: &str,
    caps: &WaylandPortalCapabilities,
) -> BackendError {
    if !caps.has_any_wayland_surface() {
        return BackendError::Unavailable(format!(
            "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no reachable xdg-desktop-portal; input control fails closed"
        ));
    }
    if caps.remote_desktop_portal && !caps.remote_desktop_session_authorized {
        return BackendError::Unauthorized(format!(
            "Wayland input control on {wayland_display} requires user authorization via org.freedesktop.portal.RemoteDesktop: approve the desktop portal RemoteDesktop session consent prompt (or switch to an X11 session) before sending pointer/keyboard actions"
        ));
    }
    BackendError::Unavailable(format!(
        "WaylandSessionUnsupported: org.freedesktop.portal.RemoteDesktop is unavailable on {wayland_display}; input control fails closed (switch to a portal-enabled compositor or X11 session)"
    ))
}

/// Injectable Wayland portal probe & screenshot adapter enabling deterministic unit tests
/// (mock adapters or fake `gdbus`/`grim` stubs) without requiring a real Wayland compositor.
#[async_trait]
pub trait WaylandPortalAdapter: Send + Sync {
    async fn probe(&self, wayland_display: &str) -> WaylandPortalCapabilities;

    async fn capture_screenshot_png(
        &self,
        wayland_display: &str,
        caps: &WaylandPortalCapabilities,
    ) -> Result<(Vec<u8>, u64), BackendError>;
}

fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|pv| {
        std::env::split_paths(&pv)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

async fn run_argv_bounded(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    cmd_timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<(bool, Vec<u8>, String), BackendError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|e| {
        BackendError::Unavailable(format!("spawn {} failed: {e}", program.display()))
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BackendError::Internal("failed to capture subprocess stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| BackendError::Internal("failed to capture subprocess stderr".into()))?;

    let io_fut = async move {
        let out_limit = (max_stdout_bytes as u64).saturating_add(1);
        let err_limit = MAX_SUBPROCESS_STDERR_BYTES as u64;

        let read_out = async {
            let mut buf = Vec::new();
            stdout
                .take(out_limit)
                .read_to_end(&mut buf)
                .await
                .map_err(|e| BackendError::Unavailable(format!("subprocess stdout read: {e}")))?;
            Ok::<Vec<u8>, BackendError>(buf)
        };
        let read_err = async {
            let mut buf = Vec::new();
            let _ = stderr.take(err_limit).read_to_end(&mut buf).await;
            Ok::<Vec<u8>, BackendError>(buf)
        };

        let (out_buf, err_buf) = tokio::try_join!(read_out, read_err)?;
        if out_buf.len() > max_stdout_bytes {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(BackendError::Internal(format!(
                "subprocess {} stdout exceeded {max_stdout_bytes}-byte limit",
                program.display()
            )));
        }
        let status = child
            .wait()
            .await
            .map_err(|e| BackendError::Unavailable(format!("subprocess wait failed: {e}")))?;
        let err_str = String::from_utf8_lossy(&err_buf).trim().to_string();
        Ok((status.success(), out_buf, err_str))
    };

    timeout(cmd_timeout, io_fut).await.map_err(|_| {
        BackendError::Unavailable(format!(
            "subprocess {} timed out after {}ms",
            program.display(),
            cmd_timeout.as_millis()
        ))
    })?
}

/// Returns the default set of local directories where `xdg-desktop-portal` `Screenshot` is
/// permitted to write screenshot files. Filesystem root (`/`) is never allowed.
pub fn default_portal_screenshot_allowed_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for env_key in ["XDG_PICTURES_DIR", "XDG_RUNTIME_DIR"] {
        if let Some(val) = std::env::var_os(env_key)
            && !val.is_empty()
        {
            roots.push(PathBuf::from(val));
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        let home_path = PathBuf::from(home);
        roots.push(home_path.join("Pictures"));
        roots.push(home_path);
    }
    roots.push(std::env::temp_dir());
    #[cfg(unix)]
    {
        roots.push(PathBuf::from("/tmp"));
        roots.push(PathBuf::from("/var/tmp"));
    }
    roots
}

/// Reads a portal screenshot file with strict security enforcement:
/// - Rejects symlinks (`symlink_metadata`) and non-regular files fail-closed.
/// - Canonicalizes allowed root directories, target parent, and target path, requiring strict
///   containment inside an allowed root (rejecting `/etc/passwd`, parent-dir symlink escapes,
///   and any path outside allowed screenshot roots).
/// - Verifies opened file metadata (including `dev`/`ino` match on Unix) and caps read bytes
///   strictly at `max_bytes`.
pub async fn read_bounded_portal_screenshot_file(
    path: &Path,
    allowed_roots: &[PathBuf],
    max_bytes: usize,
) -> Result<Vec<u8>, BackendError> {
    let sym_meta = tokio::fs::symlink_metadata(path).await.map_err(|e| {
        BackendError::Unavailable(format!(
            "portal screenshot file unreadable ({}): {e}",
            path.display()
        ))
    })?;
    if sym_meta.file_type().is_symlink() {
        return Err(BackendError::InvalidInput(
            "portal screenshot symlink target rejected fail-closed".into(),
        ));
    }
    if !sym_meta.file_type().is_file() {
        return Err(BackendError::InvalidInput(
            "portal screenshot target is not a regular file".into(),
        ));
    }

    let canonical_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .filter(|r| r.is_dir() && r.parent().is_some())
        .collect();
    if canonical_roots.is_empty() {
        return Err(BackendError::Unavailable(
            "no valid canonical portal screenshot root directories available".into(),
        ));
    }

    let parent = path.parent().ok_or_else(|| {
        BackendError::InvalidInput("portal screenshot path missing parent directory".into())
    })?;
    let canonical_parent = tokio::fs::canonicalize(parent).await.map_err(|e| {
        BackendError::Unavailable(format!(
            "portal screenshot parent directory canonicalize failed: {e}"
        ))
    })?;
    let canonical_target = tokio::fs::canonicalize(path).await.map_err(|e| {
        BackendError::Unavailable(format!("portal screenshot path canonicalize failed: {e}"))
    })?;
    if canonical_target.parent() != Some(canonical_parent.as_path()) {
        return Err(BackendError::InvalidInput(
            "portal screenshot target escaped its parent directory (symlink rejected)".into(),
        ));
    }

    let contained = canonical_roots
        .iter()
        .any(|root| canonical_parent.starts_with(root) && canonical_target.starts_with(root));
    if !contained {
        return Err(BackendError::InvalidInput(format!(
            "portal screenshot path rejected: outside allowed screenshot directories ({})",
            canonical_target.display()
        )));
    }

    if sym_meta.len() > max_bytes as u64 {
        return Err(BackendError::Internal(format!(
            "portal screenshot file ({} bytes) exceeded {max_bytes}-byte limit",
            sym_meta.len()
        )));
    }

    let file = tokio::fs::File::open(&canonical_target)
        .await
        .map_err(|e| {
            BackendError::Unavailable(format!("open portal screenshot file failed: {e}"))
        })?;
    let opened_meta = file.metadata().await.map_err(|e| {
        BackendError::Unavailable(format!("stat opened portal screenshot file failed: {e}"))
    })?;
    if !opened_meta.is_file() {
        return Err(BackendError::InvalidInput(
            "opened portal screenshot target is not a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened_meta.dev() != sym_meta.dev() || opened_meta.ino() != sym_meta.ino() {
            return Err(BackendError::InvalidInput(
                "portal screenshot file identity changed during open (TOCTOU symlink rejected)"
                    .into(),
            ));
        }
    }
    if opened_meta.len() > max_bytes as u64 {
        return Err(BackendError::Internal(format!(
            "portal screenshot file ({} bytes) exceeded {max_bytes}-byte limit",
            opened_meta.len()
        )));
    }

    let mut buf = Vec::with_capacity(opened_meta.len().min(max_bytes as u64) as usize);
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .await
        .map_err(|e| {
            BackendError::Unavailable(format!("read portal screenshot file failed: {e}"))
        })?;
    if buf.len() > max_bytes {
        return Err(BackendError::Internal(format!(
            "portal screenshot file exceeded {max_bytes}-byte limit"
        )));
    }
    Ok(buf)
}

/// Real argv-only `xdg-desktop-portal` + `grim` adapter using bounded timeouts and zero shell
/// interpolation. Supports custom binary paths for deterministic stub testing.
#[derive(Debug, Clone)]
pub struct CommandWaylandPortalAdapter {
    pub gdbus_bin: Option<PathBuf>,
    pub busctl_bin: Option<PathBuf>,
    pub grim_bin: Option<PathBuf>,
    pub probe_timeout: Duration,
    pub screenshot_timeout: Duration,
    pub max_screenshot_bytes: usize,
    pub require_dbus_session: bool,
    pub require_wayland_socket: bool,
    pub allowed_screenshot_roots: Option<Vec<PathBuf>>,
}

impl CommandWaylandPortalAdapter {
    pub fn system() -> Self {
        Self {
            gdbus_bin: find_binary_in_path("gdbus"),
            busctl_bin: find_binary_in_path("busctl"),
            grim_bin: find_binary_in_path("grim"),
            probe_timeout: WAYLAND_PORTAL_PROBE_TIMEOUT,
            screenshot_timeout: WAYLAND_SCREENSHOT_TIMEOUT,
            max_screenshot_bytes: MAX_WAYLAND_SCREENSHOT_BYTES,
            require_dbus_session: true,
            require_wayland_socket: true,
            allowed_screenshot_roots: None,
        }
    }

    fn has_dbus_session(&self) -> bool {
        if !self.require_dbus_session {
            return true;
        }
        if std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return true;
        }
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .is_some_and(|dir| dir.join("bus").exists())
    }

    fn has_wayland_socket(&self, wayland_display: &str) -> bool {
        if !self.require_wayland_socket {
            return true;
        }
        let wd = Path::new(wayland_display);
        if wd.is_absolute() {
            return wd.exists();
        }
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .is_some_and(|dir| dir.join(wd).exists())
    }
}

#[async_trait]
impl WaylandPortalAdapter for CommandWaylandPortalAdapter {
    async fn probe(&self, wayland_display: &str) -> WaylandPortalCapabilities {
        let mut caps = WaylandPortalCapabilities::default();

        if self.has_dbus_session() {
            if let Some(ref gdbus) = self.gdbus_bin
                && let Ok((true, out, _)) = run_argv_bounded(
                    gdbus,
                    &[
                        "introspect",
                        "--session",
                        "--dest",
                        "org.freedesktop.portal.Desktop",
                        "--object-path",
                        "/org/freedesktop/portal/desktop",
                    ],
                    &[],
                    self.probe_timeout,
                    MAX_PORTAL_INTROSPECT_BYTES,
                )
                .await
            {
                let text = String::from_utf8_lossy(&out);
                caps = parse_portal_introspection(&text);
                if caps.desktop_portal_available {
                    caps.probe_detail = Some("probed via gdbus".into());
                }
            }

            if !caps.desktop_portal_available
                && let Some(ref busctl) = self.busctl_bin
                && let Ok((true, out, _)) = run_argv_bounded(
                    busctl,
                    &[
                        "--user",
                        "introspect",
                        "org.freedesktop.portal.Desktop",
                        "/org/freedesktop/portal/desktop",
                    ],
                    &[],
                    self.probe_timeout,
                    MAX_PORTAL_INTROSPECT_BYTES,
                )
                .await
            {
                let text = String::from_utf8_lossy(&out);
                caps = parse_portal_introspection(&text);
                if caps.desktop_portal_available {
                    caps.probe_detail = Some("probed via busctl".into());
                }
            }
        }

        if self.grim_bin.is_some() && self.has_wayland_socket(wayland_display) {
            caps.grim_available = true;
        }

        caps
    }

    async fn capture_screenshot_png(
        &self,
        wayland_display: &str,
        caps: &WaylandPortalCapabilities,
    ) -> Result<(Vec<u8>, u64), BackendError> {
        // Priority 1: Non-invasive `grim -t png -` streaming PNG directly to stdout (zero disk writes).
        if caps.grim_available
            && let Some(ref grim) = self.grim_bin
        {
            let (ok, stdout, stderr) = run_argv_bounded(
                grim,
                &["-t", "png", "-"],
                &[("WAYLAND_DISPLAY", wayland_display)],
                self.screenshot_timeout,
                self.max_screenshot_bytes,
            )
            .await?;
            let captured_at_ms = now_ms();
            if ok && !stdout.is_empty() {
                return Ok((stdout, captured_at_ms));
            }
            if !caps.screenshot_portal {
                return Err(BackendError::Unavailable(format!(
                    "grim screenshot failed on {wayland_display}: {}",
                    if stderr.is_empty() {
                        "non-zero exit"
                    } else {
                        &stderr
                    }
                )));
            }
        }

        // Priority 2: Non-interactive `org.freedesktop.portal.Screenshot` via argv-only `gdbus`.
        if caps.screenshot_portal
            && let Some(ref gdbus) = self.gdbus_bin
        {
            let (ok, stdout, stderr) = run_argv_bounded(
                gdbus,
                &[
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.portal.Desktop",
                    "--object-path",
                    "/org/freedesktop/portal/desktop",
                    "--method",
                    "org.freedesktop.portal.Screenshot.Screenshot",
                    "",
                    "{'interactive': <false>}",
                ],
                &[("WAYLAND_DISPLAY", wayland_display)],
                self.screenshot_timeout,
                MAX_PORTAL_INTROSPECT_BYTES,
            )
            .await?;
            let text = String::from_utf8_lossy(&stdout);
            if !ok {
                if stderr.contains("AccessDenied") || stderr.contains("NotAllowed") {
                    return Err(BackendError::Unauthorized(format!(
                        "xdg-desktop-portal Screenshot permission denied on {wayland_display}: {stderr}"
                    )));
                }
                return Err(BackendError::Unavailable(format!(
                    "xdg-desktop-portal Screenshot call failed on {wayland_display}: {}",
                    if stderr.is_empty() {
                        "non-zero exit"
                    } else {
                        &stderr
                    }
                )));
            }
            let uri_path = parse_portal_screenshot_response(&text)?;
            let captured_at_ms = now_ms();
            let allowed_roots = self
                .allowed_screenshot_roots
                .clone()
                .unwrap_or_else(default_portal_screenshot_allowed_roots);
            let bytes = read_bounded_portal_screenshot_file(
                &uri_path,
                &allowed_roots,
                self.max_screenshot_bytes,
            )
            .await?;
            return Ok((bytes, captured_at_ms));
        }

        if !caps.has_any_wayland_surface() {
            return Err(BackendError::Unavailable(format!(
                "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no reachable xdg-desktop-portal or grim for screenshot capture"
            )));
        }

        Err(BackendError::Unauthorized(format!(
            "Wayland screenshot capture on {wayland_display} is unavailable or unauthorized; enable org.freedesktop.portal.Screenshot or install grim on wlroots compositors"
        )))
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

async fn capture_wayland_frame(
    adapter: Arc<dyn WaylandPortalAdapter>,
    wayland_display: String,
    caps: WaylandPortalCapabilities,
    last_dims: Arc<RwLock<(u32, u32)>>,
) -> Result<(RgbaFrame, Vec<u8>, u64), BackendError> {
    let t0 = now_ms();
    let (png_bytes, captured_at_ms) = adapter
        .capture_screenshot_png(&wayland_display, &caps)
        .await?;
    let frame =
        decode_wayland_screenshot_png(&png_bytes, captured_at_ms, MAX_WAYLAND_SCREENSHOT_BYTES)?;
    *last_dims.write().await = (frame.width, frame.height);
    let elapsed_ms = now_ms().saturating_sub(t0);
    Ok((frame, png_bytes, elapsed_ms))
}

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

impl Drop for LinuxStreamState {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

/// Native Linux desktop backend (Direction A3 / D):
/// - X11: pure-Rust MIT/Apache-2.0 `x11rb` root window capture (`GetImage` -> RGBA + PNG mirror
///   stream) + `xtest` extension input injection (pointer, drag, keysyms, text) — zero shell tools.
/// - Wayland: `xdg-desktop-portal` capability detection (`ScreenCast`, `RemoteDesktop`,
///   `Screenshot` via bounded argv-only `gdbus`/`busctl`), non-invasive screenshot fallback via
///   `grim` / portal `Screenshot` with strict size caps & genuine timestamps, and fail-closed
///   input control (`BackendError::Unauthorized` / `Unavailable`) until `RemoteDesktop` portal
///   session authorization is granted.
/// - Validated `gtk-launch` / direct `exec` generic app launch (no shell metacharacters).
/// - Explicit headless fail-closed behavior when neither X11 nor Wayland is available.
pub struct LinuxDesktopBackend {
    node_id: String,
    env_override: Option<LinuxSessionEnvOverride>,
    wayland_adapter: Option<Arc<dyn WaylandPortalAdapter>>,
    wayland_last_dims: Arc<RwLock<(u32, u32)>>,
    #[cfg(target_os = "linux")]
    x11: native::SharedX11,
    stream: Arc<Mutex<Option<LinuxStreamState>>>,
    latency: Arc<Mutex<LatencyTracker>>,
}

impl LinuxDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        #[cfg(target_os = "linux")]
        let wayland_adapter: Option<Arc<dyn WaylandPortalAdapter>> =
            Some(Arc::new(CommandWaylandPortalAdapter::system()));
        #[cfg(not(target_os = "linux"))]
        let wayland_adapter: Option<Arc<dyn WaylandPortalAdapter>> = None;

        Self {
            node_id: node_id.into(),
            env_override: None,
            wayland_adapter,
            wayland_last_dims: Arc::new(RwLock::new((0, 0))),
            #[cfg(target_os = "linux")]
            x11: Arc::new(std::sync::Mutex::new(None)),
            stream: Arc::new(Mutex::new(None)),
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    /// Constructs a backend with an explicit session environment override (for deterministic
    /// thread-safe testing of Wayland / headless / custom X11 display handling).
    pub fn with_session_env_override(
        node_id: impl Into<String>,
        env_override: LinuxSessionEnvOverride,
    ) -> Self {
        #[cfg(target_os = "linux")]
        let wayland_adapter: Option<Arc<dyn WaylandPortalAdapter>> =
            Some(Arc::new(CommandWaylandPortalAdapter::system()));
        #[cfg(not(target_os = "linux"))]
        let wayland_adapter: Option<Arc<dyn WaylandPortalAdapter>> = None;

        Self {
            node_id: node_id.into(),
            env_override: Some(env_override),
            wayland_adapter,
            wayland_last_dims: Arc::new(RwLock::new((0, 0))),
            #[cfg(target_os = "linux")]
            x11: Arc::new(std::sync::Mutex::new(None)),
            stream: Arc::new(Mutex::new(None)),
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    /// Constructs a backend with both a session environment override and an injected
    /// `WaylandPortalAdapter` (used for deterministic cross-platform unit testing without
    /// requiring a live Wayland compositor or host D-Bus session).
    pub fn with_session_and_portal(
        node_id: impl Into<String>,
        env_override: LinuxSessionEnvOverride,
        adapter: Arc<dyn WaylandPortalAdapter>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            env_override: Some(env_override),
            wayland_adapter: Some(adapter),
            wayland_last_dims: Arc::new(RwLock::new((0, 0))),
            #[cfg(target_os = "linux")]
            x11: Arc::new(std::sync::Mutex::new(None)),
            stream: Arc::new(Mutex::new(None)),
            latency: Arc::new(Mutex::new(LatencyTracker::new(128))),
        }
    }

    pub fn evaluate_session_env(
        display: Option<&str>,
        wayland_display: Option<&str>,
    ) -> Result<(), String> {
        evaluate_linux_session_env(display, wayland_display, None).map(|_| ())
    }

    fn resolve_session(&self) -> LinuxDisplaySession {
        if let Some(ov) = &self.env_override {
            return detect_linux_display_session(
                ov.display.as_deref(),
                ov.wayland_display.as_deref(),
                ov.xdg_session_type.as_deref(),
            );
        }
        let disp = std::env::var("DISPLAY").ok();
        let wayland = std::env::var("WAYLAND_DISPLAY").ok();
        let session_type = std::env::var("XDG_SESSION_TYPE").ok();
        detect_linux_display_session(disp.as_deref(), wayland.as_deref(), session_type.as_deref())
    }

    fn check_device_id(device_id: &str) -> Result<(), BackendError> {
        if device_id != LINUX_LOCAL_DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        Ok(())
    }

    async fn wayland_session_and_adapter(
        &self,
    ) -> Option<(
        String,
        Arc<dyn WaylandPortalAdapter>,
        WaylandPortalCapabilities,
    )> {
        let adapter = self.wayland_adapter.as_ref().cloned()?;
        match self.resolve_session() {
            LinuxDisplaySession::Wayland {
                wayland_display, ..
            } => {
                let caps = adapter.probe(&wayland_display).await;
                Some((wayland_display, adapter, caps))
            }
            _ => None,
        }
    }

    async fn launch_app_argv(
        app_id: &str,
        display_env: (&str, &str),
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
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
        if let Some(gtk_launch) = find_binary_in_path("gtk-launch") {
            let status = tokio::process::Command::new(gtk_launch)
                .arg(app_id)
                .env(display_env.0, display_env.1)
                .status()
                .await
                .map_err(|e| BackendError::Unavailable(format!("gtk-launch failed: {e}")))?;
            if status.success() {
                return Ok(ActionExecResult::ok(format!("launched {app_id}")));
            }
        }
        // Direct exec fallback (no shell interpolation, strictly validated app_id)
        tokio::process::Command::new(app_id)
            .env(display_env.0, display_env.1)
            .spawn()
            .map_err(|e| BackendError::Unavailable(format!("launch {app_id} failed: {e}")))?;
        Ok(ActionExecResult::ok(format!("launched {app_id}")))
    }
}

#[async_trait]
impl ControlBackend for LinuxDesktopBackend {
    fn name(&self) -> &'static str {
        "linux-desktop"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        if let Some((wayland_display, _adapter, caps)) = self.wayland_session_and_adapter().await {
            let dims = *self.wayland_last_dims.read().await;
            return vec![build_wayland_device_descriptor(
                &self.node_id,
                &wayland_display,
                &caps,
                dims,
            )];
        }

        #[cfg(target_os = "linux")]
        {
            match self.resolve_session() {
                LinuxDisplaySession::Headless { reason } => vec![DeviceDescriptor {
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
                    detail: Some(reason),
                    display_corner_radii_px: None,
                }],
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => vec![build_wayland_device_descriptor(
                    &self.node_id,
                    &wayland_display,
                    &WaylandPortalCapabilities::default(),
                    (0, 0),
                )],
                LinuxDisplaySession::X11 { display: disp } => {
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
                                display_corner_radii_px: None,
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
                            display_corner_radii_px: None,
                        }],
                    }
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        if let Some((wayland_display, adapter, caps)) = self.wayland_session_and_adapter().await {
            Self::check_device_id(device_id)?;
            if !caps.can_video_stream() {
                if !caps.has_any_wayland_surface() {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no reachable xdg-desktop-portal or grim; stream fails closed"
                    )));
                }
                return Err(BackendError::Unauthorized(format!(
                    "Wayland live video stream on {wayland_display} requires an authorized org.freedesktop.portal.ScreenCast PipeWire session (or grim on wlroots compositors); failing closed"
                )));
            }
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

            let (frame, png_bytes, elapsed_ms) = capture_wayland_frame(
                Arc::clone(&adapter),
                wayland_display.clone(),
                caps.clone(),
                Arc::clone(&self.wayland_last_dims),
            )
            .await?;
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
            let dims_c = Arc::clone(&self.wayland_last_dims);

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
                    if let Ok((f, png, elapsed)) = capture_wayland_frame(
                        Arc::clone(&adapter),
                        wayland_display.clone(),
                        caps.clone(),
                        Arc::clone(&dims_c),
                    )
                    .await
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

            return Ok(StreamHandle {
                rx,
                width,
                height,
                codec: VideoCodecKind::Png,
                initial_config: Some(initial_pkt),
                initial_keyframe: None,
            });
        }

        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = match self.resolve_session() {
                LinuxDisplaySession::X11 { display } => display,
                LinuxDisplaySession::Headless { reason } => {
                    return Err(BackendError::Unavailable(reason));
                }
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no portal adapter"
                    )));
                }
            };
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
        let mut guard = self.stream.lock().await;
        let _ = guard.take();
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let mut guard = self.stream.lock().await;
        usize::from(guard.take().is_some())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        if let Some((wayland_display, adapter, caps)) = self.wayland_session_and_adapter().await {
            Self::check_device_id(device_id)?;
            if !caps.can_screenshot() {
                if !caps.has_any_wayland_surface() {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no reachable xdg-desktop-portal or grim; screenshot fails closed"
                    )));
                }
                return Err(BackendError::Unauthorized(format!(
                    "Wayland screenshot on {wayland_display} is unavailable or unauthorized; enable org.freedesktop.portal.Screenshot or install grim on wlroots compositors"
                )));
            }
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
            let (frame, _png, elapsed_ms) = capture_wayland_frame(
                adapter,
                wayland_display,
                caps,
                Arc::clone(&self.wayland_last_dims),
            )
            .await?;
            self.latency.lock().await.record(elapsed_ms);
            return Ok(frame);
        }

        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = match self.resolve_session() {
                LinuxDisplaySession::X11 { display } => display,
                LinuxDisplaySession::Headless { reason } => {
                    return Err(BackendError::Unavailable(reason));
                }
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no portal adapter"
                    )));
                }
            };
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
        if let Some((wayland_display, adapter, caps)) = self.wayland_session_and_adapter().await {
            Self::check_device_id(device_id)?;
            if !caps.can_screenshot() {
                if !caps.has_any_wayland_surface() {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no reachable xdg-desktop-portal or grim; screenshot fails closed"
                    )));
                }
                return Err(BackendError::Unauthorized(format!(
                    "Wayland screenshot on {wayland_display} is unavailable or unauthorized; enable org.freedesktop.portal.Screenshot or install grim on wlroots compositors"
                )));
            }
            let target_ms = min_timestamp_ms.saturating_add(80);
            let now = now_ms();
            if now < target_ms {
                sleep(Duration::from_millis((target_ms - now).min(500))).await;
            }
            let (frame, png_bytes, elapsed_ms) = capture_wayland_frame(
                adapter,
                wayland_display,
                caps,
                Arc::clone(&self.wayland_last_dims),
            )
            .await?;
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
            return Ok(frame);
        }

        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = match self.resolve_session() {
                LinuxDisplaySession::X11 { display } => display,
                LinuxDisplaySession::Headless { reason } => {
                    return Err(BackendError::Unavailable(reason));
                }
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => {
                    return Err(BackendError::Unavailable(format!(
                        "WaylandSessionUnsupported: Wayland session ({wayland_display}) has no portal adapter"
                    )));
                }
            };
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
        if let Some((wayland_display, _adapter, caps)) = self.wayland_session_and_adapter().await {
            Self::check_device_id(device_id)?;
            let _ = event;
            return Err(wayland_input_fail_closed_error(&wayland_display, &caps));
        }

        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = match self.resolve_session() {
                LinuxDisplaySession::X11 { display } => display,
                LinuxDisplaySession::Headless { reason } => {
                    return Err(BackendError::Unavailable(reason));
                }
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => {
                    return Err(wayland_input_fail_closed_error(
                        &wayland_display,
                        &WaylandPortalCapabilities::default(),
                    ));
                }
            };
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
        if let Some((wayland_display, _adapter, caps)) = self.wayland_session_and_adapter().await {
            Self::check_device_id(device_id)?;
            if let Action::LaunchApp { app_id } = action {
                if !caps.has_any_wayland_surface() {
                    return Err(wayland_input_fail_closed_error(&wayland_display, &caps));
                }
                return Self::launch_app_argv(
                    app_id,
                    ("WAYLAND_DISPLAY", &wayland_display),
                    simulate_unknown,
                )
                .await;
            }
            return Err(wayland_input_fail_closed_error(&wayland_display, &caps));
        }

        #[cfg(target_os = "linux")]
        {
            Self::check_device_id(device_id)?;
            let disp = match self.resolve_session() {
                LinuxDisplaySession::X11 { display } => display,
                LinuxDisplaySession::Headless { reason } => {
                    return Err(BackendError::Unavailable(reason));
                }
                LinuxDisplaySession::Wayland {
                    wayland_display, ..
                } => {
                    return Err(wayland_input_fail_closed_error(
                        &wayland_display,
                        &WaylandPortalCapabilities::default(),
                    ));
                }
            };

            if let Action::LaunchApp { app_id } = action {
                return Self::launch_app_argv(app_id, ("DISPLAY", &disp), simulate_unknown).await;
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
        self.latency.lock().await.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakePortalAdapter {
        caps: WaylandPortalCapabilities,
        png_bytes: Option<Vec<u8>>,
        forced_timestamp_ms: Option<u64>,
    }

    #[async_trait]
    impl WaylandPortalAdapter for FakePortalAdapter {
        async fn probe(&self, _wayland_display: &str) -> WaylandPortalCapabilities {
            self.caps.clone()
        }

        async fn capture_screenshot_png(
            &self,
            _wayland_display: &str,
            _caps: &WaylandPortalCapabilities,
        ) -> Result<(Vec<u8>, u64), BackendError> {
            match &self.png_bytes {
                Some(bytes) => Ok((
                    bytes.clone(),
                    self.forced_timestamp_ms.unwrap_or_else(now_ms),
                )),
                None => Err(BackendError::Unauthorized(
                    "xdg-desktop-portal Screenshot permission not granted".into(),
                )),
            }
        }
    }

    fn make_synthetic_png(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        let frame = RgbaFrame {
            width,
            height,
            captured_at_ms: now_ms().max(1),
            rgba,
        };
        encode_rgba_to_png(&frame).expect("encode synthetic PNG")
    }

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

        // Session classifier preserves X11 path cleanly
        assert_eq!(
            detect_linux_display_session(Some(":99"), None, Some("x11")),
            LinuxDisplaySession::X11 {
                display: ":99".into()
            }
        );
        assert_eq!(
            detect_linux_display_session(Some(":99"), Some("wayland-1"), Some("wayland")),
            LinuxDisplaySession::Wayland {
                wayland_display: "wayland-1".into(),
                x11_display: Some(":99".into())
            }
        );
    }

    #[test]
    fn parses_gdbus_busctl_and_xml_portal_introspection_outputs() {
        let gdbus_out = r#"
node /org/freedesktop/portal/desktop {
  interface org.freedesktop.portal.Screenshot {
    methods:
      Screenshot(in s parent_window, in a{sv} options, out o handle);
  };
  interface org.freedesktop.portal.ScreenCast {
    methods:
      CreateSession(in a{sv} options, out o request_handle);
  };
  interface org.freedesktop.portal.RemoteDesktop {
    methods:
      CreateSession(in a{sv} options, out o request_handle);
  };
};
"#;
        let caps = parse_portal_introspection(gdbus_out);
        assert!(caps.desktop_portal_available);
        assert!(caps.screenshot_portal);
        assert!(caps.screencast_portal);
        assert!(caps.remote_desktop_portal);
        assert!(!caps.remote_desktop_session_authorized);
        assert!(caps.can_screenshot());
        assert!(!caps.can_input_control());

        let busctl_out = r#"
NAME                                  TYPE      SIGNATURE RESULT/VALUE FLAGS
org.freedesktop.portal.Screenshot     interface -         -            -
.Screenshot                           method    sa{sv}    o            -
org.freedesktop.portal.ScreenCast     interface -         -            -
"#;
        let caps_busctl = parse_portal_introspection(busctl_out);
        assert!(caps_busctl.desktop_portal_available);
        assert!(caps_busctl.screenshot_portal);
        assert!(caps_busctl.screencast_portal);
        assert!(!caps_busctl.remote_desktop_portal);

        let xml_out = r#"<node><interface name="org.freedesktop.portal.RemoteDesktop"/></node>"#;
        let caps_xml = parse_portal_introspection(xml_out);
        assert!(caps_xml.desktop_portal_available);
        assert!(caps_xml.remote_desktop_portal);
        assert!(!caps_xml.screenshot_portal);

        let empty_caps = parse_portal_introspection("Error: service not found");
        assert!(!empty_caps.desktop_portal_available);
        assert!(!empty_caps.has_any_wayland_surface());
    }

    #[test]
    fn portal_screenshot_response_parser_and_png_decoder_enforce_security_and_size_caps() {
        // Authorized file:/// URI with percent-encoded space
        let ok =
            parse_portal_screenshot_response("(uint32 0, {'uri': <'file:///tmp/mgo%20shot.png'>})")
                .unwrap();
        assert_eq!(ok, PathBuf::from("/tmp/mgo shot.png"));

        // Cancelled / denied by user -> Unauthorized
        assert!(matches!(
            parse_portal_screenshot_response("(uint32 1, @a{sv} {})"),
            Err(BackendError::Unauthorized(_))
        ));

        // Async handle without authorized URI -> Unauthorized (fail closed)
        assert!(matches!(
            parse_portal_screenshot_response(
                "(objectpath '/org/freedesktop/portal/desktop/request/1_42/t',)"
            ),
            Err(BackendError::Unauthorized(_))
        ));

        // Path traversal rejected fail-closed
        assert!(matches!(
            parse_portal_screenshot_response("{'uri': <'file:///tmp/../etc/passwd'>}"),
            Err(BackendError::InvalidInput(_))
        ));

        // Valid PNG decoded with genuine timestamp and exact pixel values
        let png = make_synthetic_png(4, 2, 0x12, 0x34, 0x56);
        let ts = now_ms().max(1);
        let frame = decode_wayland_screenshot_png(&png, ts, MAX_WAYLAND_SCREENSHOT_BYTES).unwrap();
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.captured_at_ms, ts);
        assert_eq!(&frame.rgba[..4], &[0x12, 0x34, 0x56, 0xff]);

        // Zero timestamp rejected
        assert!(matches!(
            decode_wayland_screenshot_png(&png, 0, MAX_WAYLAND_SCREENSHOT_BYTES),
            Err(BackendError::Internal(_))
        ));

        // Oversized payload rejected by size cap
        let err = decode_wayland_screenshot_png(&png, ts, png.len().saturating_sub(1)).unwrap_err();
        assert!(
            matches!(err, BackendError::Internal(_)) && err.to_string().contains("exceeded"),
            "expected size cap error, got: {err}"
        );

        // Non-PNG payload rejected
        assert!(matches!(
            decode_wayland_screenshot_png(b"not-a-png-header", ts, 1024),
            Err(BackendError::Internal(_))
        ));
    }

    #[tokio::test]
    async fn wayland_portal_available_vs_unavailable_capabilities_and_fail_closed_input() {
        let env = LinuxSessionEnvOverride {
            display: Some(":99".into()),
            wayland_display: Some("wayland-0".into()),
            xdg_session_type: Some("wayland".into()),
        };

        // 1. Portal unavailable -> Unavailable state, all capabilities false, WaylandSessionUnsupported
        let unavailable_backend = LinuxDesktopBackend::with_session_and_portal(
            "node-wl-unavail",
            env.clone(),
            Arc::new(FakePortalAdapter {
                caps: WaylandPortalCapabilities::default(),
                png_bytes: None,
                forced_timestamp_ms: None,
            }),
        );
        let devs = unavailable_backend.discover().await;
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].state, ConnectionState::Unavailable);
        assert!(!devs[0].capabilities.screenshot_rgba);
        assert!(!devs[0].capabilities.video_stream);
        assert!(!devs[0].capabilities.pointer);
        assert!(!devs[0].capabilities.keyboard);
        assert!(!devs[0].capabilities.launch_app);
        assert!(
            devs[0]
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("WaylandSessionUnsupported")
        );
        assert!(matches!(
            unavailable_backend
                .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Tap { x: 10, y: 10 }, false)
                .await,
            Err(BackendError::Unavailable(_))
        ));

        // 2. Portal available (Screenshot + ScreenCast + RemoteDesktop), RemoteDesktop NOT authorized:
        //    - screenshot_rgba = true, launch_app = true
        //    - pointer / keyboard / text_input / video_stream = false (never lie!)
        //    - Tap / Key / PointerMove fail closed with BackendError::Unauthorized explaining portal consent!
        let png = make_synthetic_png(8, 6, 0xaa, 0xbb, 0xcc);
        let before_ms = now_ms();
        let portal_backend = LinuxDesktopBackend::with_session_and_portal(
            "node-wl-portal",
            env.clone(),
            Arc::new(FakePortalAdapter {
                caps: WaylandPortalCapabilities {
                    desktop_portal_available: true,
                    screencast_portal: true,
                    remote_desktop_portal: true,
                    screenshot_portal: true,
                    grim_available: false,
                    remote_desktop_session_authorized: false,
                    probe_detail: Some("fake-portal".into()),
                },
                png_bytes: Some(png),
                forced_timestamp_ms: None,
            }),
        );
        let devs2 = portal_backend.discover().await;
        assert_eq!(devs2.len(), 1);
        let d2 = &devs2[0];
        assert_eq!(d2.state, ConnectionState::Ready);
        assert!(d2.capabilities.screenshot_rgba);
        assert!(!d2.capabilities.video_stream);
        assert!(!d2.capabilities.pointer);
        assert!(!d2.capabilities.keyboard);
        assert!(!d2.capabilities.text_input);
        assert!(d2.capabilities.launch_app);

        // Screenshot works with genuine timestamp and updates cached dimensions
        let shot = portal_backend
            .latest_rgba(LINUX_LOCAL_DEVICE_ID)
            .await
            .unwrap();
        assert_eq!(shot.width, 8);
        assert_eq!(shot.height, 6);
        assert!(shot.captured_at_ms >= before_ms);
        assert_eq!(&shot.rgba[..4], &[0xaa, 0xbb, 0xcc, 0xff]);

        // Input fails closed with actionable Unauthorized error
        let tap_err = portal_backend
            .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Tap { x: 4, y: 3 }, false)
            .await
            .unwrap_err();
        assert!(
            matches!(tap_err, BackendError::Unauthorized(_))
                && tap_err
                    .to_string()
                    .contains("org.freedesktop.portal.RemoteDesktop"),
            "expected Unauthorized RemoteDesktop error, got: {tap_err}"
        );

        let human_err = portal_backend
            .inject_human_input(
                LINUX_LOCAL_DEVICE_ID,
                &HumanInputEvent::PointerDown { x: 4, y: 3 },
            )
            .await
            .unwrap_err();
        assert!(matches!(human_err, BackendError::Unauthorized(_)));

        // ScreenCast stream without PipeWire authorization fails closed with Unauthorized
        let stream_err = portal_backend
            .start_stream(LINUX_LOCAL_DEVICE_ID)
            .await
            .err()
            .expect("expected ScreenCast unauthorized error");
        assert!(matches!(stream_err, BackendError::Unauthorized(_)));

        // Invalid app_id still fails closed with InvalidInput
        assert!(matches!(
            portal_backend
                .execute_action(
                    LINUX_LOCAL_DEVICE_ID,
                    &Action::LaunchApp {
                        app_id: "bad; rm -rf /".into()
                    },
                    false
                )
                .await,
            Err(BackendError::InvalidInput(_))
        ));

        // 3. wlroots grim available -> screenshot_rgba = true, video_stream = true, input still fail-closed
        let grim_png = make_synthetic_png(10, 4, 0x10, 0x20, 0x30);
        let grim_backend = LinuxDesktopBackend::with_session_and_portal(
            "node-wl-grim",
            env,
            Arc::new(FakePortalAdapter {
                caps: WaylandPortalCapabilities {
                    desktop_portal_available: true,
                    screencast_portal: false,
                    remote_desktop_portal: true,
                    screenshot_portal: false,
                    grim_available: true,
                    remote_desktop_session_authorized: false,
                    probe_detail: None,
                },
                png_bytes: Some(grim_png),
                forced_timestamp_ms: None,
            }),
        );
        let d3 = &grim_backend.discover().await[0];
        assert_eq!(d3.state, ConnectionState::Ready);
        assert!(d3.capabilities.screenshot_rgba);
        assert!(d3.capabilities.video_stream);
        assert!(!d3.capabilities.pointer);
        assert!(!d3.capabilities.keyboard);

        let stream = grim_backend
            .start_stream(LINUX_LOCAL_DEVICE_ID)
            .await
            .unwrap();
        assert_eq!(stream.width, 10);
        assert_eq!(stream.height, 4);
        assert_eq!(stream.codec, VideoCodecKind::Png);
        assert!(
            stream
                .initial_config
                .expect("initial PNG packet")
                .payload
                .starts_with(b"\x89PNG\r\n\x1a\n")
        );
        grim_backend
            .stop_stream(LINUX_LOCAL_DEVICE_ID)
            .await
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_wayland_portal_adapter_probes_fake_gdbus_and_captures_fake_grim() {
        use std::os::unix::fs::PermissionsExt;

        let uniq = format!(
            "mgo-wl-stub-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let dir = std::env::temp_dir().join(uniq);
        std::fs::create_dir_all(&dir).unwrap();

        let png = make_synthetic_png(6, 4, 0x44, 0x88, 0xcc);
        let png_file = dir.join("frame.png");
        std::fs::write(&png_file, &png).unwrap();

        let gdbus_stub = dir.join("fake-gdbus");
        std::fs::write(
            &gdbus_stub,
            "#!/bin/sh\necho 'node /org/freedesktop/portal/desktop {'\necho '  interface org.freedesktop.portal.Screenshot {};'\necho '  interface org.freedesktop.portal.RemoteDesktop {};'\necho '};'\n",
        )
        .unwrap();
        std::fs::set_permissions(&gdbus_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let grim_stub = dir.join("fake-grim");
        std::fs::write(
            &grim_stub,
            format!("#!/bin/sh\ncat '{}'\n", png_file.display()),
        )
        .unwrap();
        std::fs::set_permissions(&grim_stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let adapter = CommandWaylandPortalAdapter {
            gdbus_bin: Some(gdbus_stub),
            busctl_bin: None,
            grim_bin: Some(grim_stub),
            probe_timeout: Duration::from_secs(2),
            screenshot_timeout: Duration::from_secs(2),
            max_screenshot_bytes: MAX_WAYLAND_SCREENSHOT_BYTES,
            require_dbus_session: false,
            require_wayland_socket: false,
            allowed_screenshot_roots: Some(vec![dir.clone()]),
        };

        let caps = adapter.probe("wayland-stub-0").await;
        assert!(caps.desktop_portal_available);
        assert!(caps.screenshot_portal);
        assert!(caps.remote_desktop_portal);
        assert!(caps.grim_available);
        assert!(!caps.remote_desktop_session_authorized);

        let before = now_ms();
        let (bytes, ts) = adapter
            .capture_screenshot_png("wayland-stub-0", &caps)
            .await
            .unwrap();
        assert!(ts >= before);
        let frame =
            decode_wayland_screenshot_png(&bytes, ts, MAX_WAYLAND_SCREENSHOT_BYTES).unwrap();
        assert_eq!(frame.width, 6);
        assert_eq!(frame.height, 4);
        assert_eq!(&frame.rgba[..4], &[0x44, 0x88, 0xcc, 0xff]);

        // Enforce strict max_screenshot_bytes cap on subprocess stdout
        let capped_adapter = CommandWaylandPortalAdapter {
            max_screenshot_bytes: 16,
            ..adapter
        };
        let cap_err = capped_adapter
            .capture_screenshot_png("wayland-stub-0", &caps)
            .await
            .unwrap_err();
        assert!(
            matches!(cap_err, BackendError::Internal(_))
                && cap_err.to_string().contains("exceeded 16-byte limit"),
            "expected stdout size cap error, got: {cap_err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn portal_screenshot_file_reader_enforces_symlink_rejection_and_root_containment() {
        let uniq = format!(
            "mgo-portal-sec-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        );
        let base = std::env::temp_dir().join(uniq);
        let allowed_dir = base.join("allowed_pictures");
        let outside_dir = base.join("outside_secrets");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let png = make_synthetic_png(4, 4, 0x22, 0x66, 0xaa);
        let valid_png = allowed_dir.join("shot.png");
        std::fs::write(&valid_png, &png).unwrap();

        let outside_file = outside_dir.join("secret.png");
        std::fs::write(&outside_file, &png).unwrap();

        let roots = vec![allowed_dir.clone()];

        // 1. Genuine regular PNG inside allowed root succeeds and decodes cleanly
        let read_ok = read_bounded_portal_screenshot_file(&valid_png, &roots, 1024 * 1024)
            .await
            .expect("genuine regular PNG inside allowed dir must succeed");
        let frame = decode_wayland_screenshot_png(&read_ok, now_ms().max(1), 1024 * 1024).unwrap();
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 4);
        assert_eq!(&frame.rgba[..4], &[0x22, 0x66, 0xaa, 0xff]);

        // 2. File outside allowed roots is rejected fail-closed
        let outside_err = read_bounded_portal_screenshot_file(&outside_file, &roots, 1024 * 1024)
            .await
            .unwrap_err();
        assert!(
            matches!(outside_err, BackendError::InvalidInput(_))
                && outside_err
                    .to_string()
                    .contains("outside allowed screenshot directories"),
            "expected outside-root InvalidInput rejection, got: {outside_err}"
        );

        // 3. Directory (non-regular file) is rejected fail-closed
        let dir_err = read_bounded_portal_screenshot_file(&allowed_dir, &roots, 1024 * 1024)
            .await
            .unwrap_err();
        assert!(matches!(dir_err, BackendError::InvalidInput(_)));

        // 4. Unix-specific: /etc/passwd and symlinks (both in-root and escaping) rejected fail-closed
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            // System file `/etc/passwd` rejected fail-closed
            let etc_passwd = Path::new("/etc/passwd");
            if etc_passwd.exists() {
                let etc_err = read_bounded_portal_screenshot_file(etc_passwd, &roots, 1024 * 1024)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(etc_err, BackendError::InvalidInput(_)),
                    "expected /etc/passwd rejected with InvalidInput, got: {etc_err}"
                );
            }

            // Symlink inside allowed dir pointing to a valid file inside allowed dir -> rejected
            let sym_inside = allowed_dir.join("link_to_valid.png");
            symlink(&valid_png, &sym_inside).unwrap();
            let sym_err = read_bounded_portal_screenshot_file(&sym_inside, &roots, 1024 * 1024)
                .await
                .unwrap_err();
            assert!(
                matches!(sym_err, BackendError::InvalidInput(_))
                    && sym_err.to_string().contains("symlink"),
                "expected symlink rejection, got: {sym_err}"
            );

            // Symlink inside allowed dir pointing outside -> rejected
            let sym_escape = allowed_dir.join("link_escape.png");
            symlink(&outside_file, &sym_escape).unwrap();
            let esc_err = read_bounded_portal_screenshot_file(&sym_escape, &roots, 1024 * 1024)
                .await
                .unwrap_err();
            assert!(
                matches!(esc_err, BackendError::InvalidInput(_))
                    && esc_err.to_string().contains("symlink"),
                "expected escaping symlink rejection, got: {esc_err}"
            );

            // Symlinked subdirectory inside allowed dir escaping to outside_dir -> rejected
            let sym_dir = allowed_dir.join("escape_subdir");
            symlink(&outside_dir, &sym_dir).unwrap();
            let dir_esc_err = read_bounded_portal_screenshot_file(
                &sym_dir.join("secret.png"),
                &roots,
                1024 * 1024,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(dir_esc_err, BackendError::InvalidInput(_))
                    && dir_esc_err
                        .to_string()
                        .contains("outside allowed screenshot directories"),
                "expected symlinked-parent escape rejection, got: {dir_esc_err}"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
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
