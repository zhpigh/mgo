//! Clean-room on-device Android Direction C (`Android -> Android`) loopback self-bridge.
//!
//! Runs directly ON an Android device (under `shell` uid 2000 or an elevated local process),
//! binds strictly to loopback (`127.0.0.1:17331` by default, refusing non-loopback addresses),
//! and serves the `mgo` newline-delimited JSON contract (`MobileBridgeRequest` /
//! `MobileBridgeResponse`) backed by native Android system tools (`screencap`, `input`,
//! `am` / `monkey`, `wm`, `dumpsys`).
//!
//! Invariants:
//! - Strictly loopback-only (`127.0.0.1` / `::1`).
//! - Never persists screenshots or free-text payloads to disk (all capture & PNG encoding is in-memory).
//! - 0ms human preemption: `human_input` immediately flips `human_active = true` and rejects
//!   subsequent AI actions with `HUMAN_CONTROL_ACTIVE`.
//! - Bounded socket I/O timeouts and `.kill_on_drop(true)` subprocess timeouts prevent wedged commands.

use base64::Engine as _;
use mgo_backends::{
    DEFAULT_ANDROID_SELF_PORT, MAX_MOBILE_BRIDGE_LINE_BYTES, MobileBridgeRequest,
    MobileBridgeResponse,
};
use mgo_core::{Action, ErrorCode, UiNode, now_ms, validate_app_id};
use std::net::SocketAddr;
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;
use tokio::time::timeout;

const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);
const SCREENCAP_TIMEOUT: Duration = Duration::from_secs(8);
const ACTION_CMD_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_TEXT_BYTES: usize = 300;
const MAX_SCREEN_DIM: u32 = 16_384;
const MAX_SWIPE_DURATION_MS: u32 = 10_000;

struct BridgeState {
    width: u32,
    height: u32,
    human_active: AtomicBool,
}

fn parse_bind_addr() -> Result<SocketAddr, String> {
    let mut args = std::env::args().skip(1);
    let mut addr = SocketAddr::from(([127, 0, 0, 1], DEFAULT_ANDROID_SELF_PORT));
    while let Some(arg) = args.next() {
        if arg == "--bind" {
            let val = args
                .next()
                .ok_or_else(|| "missing value for --bind".to_string())?;
            addr = val
                .parse::<SocketAddr>()
                .map_err(|e| format!("invalid --bind address {val:?}: {e}"))?;
        }
    }
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback bind address {addr}; android_self_bridge is loopback-only"
        ));
    }
    Ok(addr)
}

async fn run_cmd_output(bin: &str, args: &[&str], limit: Duration) -> Result<Output, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args).kill_on_drop(true);
    timeout(limit, cmd.output())
        .await
        .map_err(|_| format!("{bin} timed out after {}ms", limit.as_millis()))?
        .map_err(|e| format!("failed to spawn {bin}: {e}"))
}

async fn detect_display_size() -> (u32, u32) {
    if let Ok(out) = run_cmd_output("/system/bin/wm", &["size"], ACTION_CMD_TIMEOUT).await
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines().rev() {
            if let Some(dim) = line.split(':').nth(1) {
                let parts: Vec<&str> = dim.trim().split('x').collect();
                if parts.len() == 2
                    && let (Ok(w), Ok(h)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>())
                    && w > 0
                    && h > 0
                    && w <= MAX_SCREEN_DIM
                    && h <= MAX_SCREEN_DIM
                {
                    return (w, h);
                }
            }
        }
    }
    (1080, 2400)
}

fn encode_fast_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((width * height / 2) as usize);
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("png header error: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("png write error: {e}"))?;
    }
    Ok(out)
}

async fn capture_screenshot() -> Result<(u32, u32, u64, Vec<u8>), String> {
    // Fast path: raw `/system/bin/screencap` (RGBA8888, ~0.43s on Android 12 vs ~3.0s for `screencap -p`)
    let raw_out = run_cmd_output("/system/bin/screencap", &[], SCREENCAP_TIMEOUT).await?;
    if !raw_out.status.success() {
        return Err(format!(
            "/system/bin/screencap exited with {}",
            raw_out.status
        ));
    }
    let captured_at_ms = now_ms();
    let raw = raw_out.stdout;
    if raw.len() >= 16 {
        let w = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let h = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let fmt = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let expected_rgba = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        // PIXEL_FORMAT_RGBA_8888 == 1; Android 9+ has 16-byte header, older has 12-byte header
        if fmt == 1 && w > 0 && h > 0 && w <= MAX_SCREEN_DIM && h <= MAX_SCREEN_DIM {
            let header_len = if raw.len() == expected_rgba + 16 {
                Some(16)
            } else if raw.len() == expected_rgba + 12 {
                Some(12)
            } else {
                None
            };
            if let Some(off) = header_len {
                let png = tokio::task::spawn_blocking(move || {
                    encode_fast_png(w, h, &raw[off..off + expected_rgba])
                })
                .await
                .map_err(|e| format!("png encode task join error: {e}"))??;
                return Ok((w, h, captured_at_ms, png));
            }
        }
    }

    // Fallback: `/system/bin/screencap -p` directly in memory
    let png_out = run_cmd_output("/system/bin/screencap", &["-p"], SCREENCAP_TIMEOUT).await?;
    if !png_out.status.success() || png_out.stdout.len() < 24 {
        return Err("screencap -p failed to produce PNG bytes".into());
    }
    let png = png_out.stdout;
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    Ok((w, h, now_ms(), png))
}

async fn read_fast_ui_tree(width: u32, height: u32) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    if let Ok(out) = run_cmd_output(
        "/system/bin/dumpsys",
        &["window", "displays"],
        ACTION_CMD_TIMEOUT,
    )
    .await
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("mCurrentFocus=") || trimmed.starts_with("mFocusedApp=") {
                nodes.push(UiNode {
                    id: if trimmed.starts_with("mCurrentFocus=") {
                        "android.window.current_focus".into()
                    } else {
                        "android.window.focused_app".into()
                    },
                    text: trimmed.to_string(),
                    class_name: "android.view.Window".into(),
                    bounds: [0, 0, width as i32, height as i32],
                    clickable: false,
                });
                if nodes.len() >= 4 {
                    break;
                }
            }
        }
    }
    nodes
}

fn map_android_keycode(key: &str) -> Result<&'static str, String> {
    match key.trim().to_ascii_lowercase().as_str() {
        "home" | "keycode_home" => Ok("KEYCODE_HOME"),
        "back" | "keycode_back" => Ok("KEYCODE_BACK"),
        "enter" | "return" | "keycode_enter" => Ok("KEYCODE_ENTER"),
        "tab" | "keycode_tab" => Ok("KEYCODE_TAB"),
        "escape" | "esc" | "keycode_escape" => Ok("KEYCODE_ESCAPE"),
        "delete" | "backspace" | "keycode_del" => Ok("KEYCODE_DEL"),
        "menu" | "keycode_menu" => Ok("KEYCODE_MENU"),
        "app_switch" | "appswitch" | "app_switcher" | "appswitcher" | "recent" | "recents"
        | "recentapps" | "recent_apps" | "overview" | "multitask" | "keycode_app_switch" => {
            Ok("KEYCODE_APP_SWITCH")
        }
        "wakeup" | "keycode_wakeup" => Ok("KEYCODE_WAKEUP"),
        "volume_up" | "keycode_volume_up" => Ok("KEYCODE_VOLUME_UP"),
        "volume_down" | "keycode_volume_down" => Ok("KEYCODE_VOLUME_DOWN"),
        other => Err(format!("unsupported Android key: {other:?}")),
    }
}

fn validate_coord(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(u32, u32), (ErrorCode, String)> {
    let max_w = width.min(MAX_SCREEN_DIM);
    let max_h = height.min(MAX_SCREEN_DIM);
    if max_w == 0 || max_h == 0 {
        return Err((ErrorCode::InvalidInput, "invalid display bounds".into()));
    }
    if x < 0 || y < 0 || (x as u32) >= max_w || (y as u32) >= max_h {
        return Err((
            ErrorCode::InvalidInput,
            format!("coordinate ({x}, {y}) out of bounds for {max_w}x{max_h}"),
        ));
    }
    Ok((x as u32, y as u32))
}

fn validate_swipe_duration(duration_ms: u32) -> Result<u32, (ErrorCode, String)> {
    if duration_ms == 0 || duration_ms > MAX_SWIPE_DURATION_MS {
        return Err((
            ErrorCode::InvalidInput,
            format!("swipe duration_ms={duration_ms} must be in 1..={MAX_SWIPE_DURATION_MS}"),
        ));
    }
    Ok(duration_ms.clamp(50, 3_000))
}

fn validate_android_text(text: &str) -> Result<String, (ErrorCode, String)> {
    if text.is_empty() || text.len() > MAX_TEXT_BYTES {
        return Err((
            ErrorCode::InvalidInput,
            format!("text length must be in 1..={MAX_TEXT_BYTES} bytes"),
        ));
    }
    for &b in text.as_bytes() {
        if !b.is_ascii() || b < 0x20 || b == 0x7f {
            return Err((
                ErrorCode::InvalidInput,
                "text must contain printable ASCII characters only".into(),
            ));
        }
        if matches!(
            b,
            b'%' | b';'
                | b'&'
                | b'|'
                | b'$'
                | b'`'
                | b'('
                | b')'
                | b'<'
                | b'>'
                | b'\\'
                | b'"'
                | b'\''
                | b'*'
                | b'?'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'~'
                | b'!'
                | b'#'
        ) {
            return Err((
                ErrorCode::InvalidInput,
                "text contains forbidden shell/escape characters".into(),
            ));
        }
    }
    Ok(text.replace(' ', "%s"))
}

async fn run_cmd(bin: &str, args: &[&str]) -> Result<(), String> {
    let out = run_cmd_output(bin, args, ACTION_CMD_TIMEOUT).await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{bin} exited with {}: {}",
            out.status,
            stderr.trim()
        ));
    }
    Ok(())
}

async fn execute_android_action(
    action: &Action,
    width: u32,
    height: u32,
) -> Result<String, (ErrorCode, String)> {
    match action {
        Action::Tap { x, y } => {
            let (vx, vy) = validate_coord(*x, *y, width, height)?;
            let xs = vx.to_string();
            let ys = vy.to_string();
            run_cmd("/system/bin/input", &["tap", &xs, &ys])
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(250)).await;
            Ok("tap_dispatched".into())
        }
        Action::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => {
            let (vx1, vy1) = validate_coord(*x1, *y1, width, height)?;
            let (vx2, vy2) = validate_coord(*x2, *y2, width, height)?;
            let dur = validate_swipe_duration(*duration_ms)?;
            let x1s = vx1.to_string();
            let y1s = vy1.to_string();
            let x2s = vx2.to_string();
            let y2s = vy2.to_string();
            let durs = dur.to_string();
            run_cmd(
                "/system/bin/input",
                &["swipe", &x1s, &y1s, &x2s, &y2s, &durs],
            )
            .await
            .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok("swipe_dispatched".into())
        }
        Action::Home => {
            run_cmd("/system/bin/input", &["keyevent", "KEYCODE_HOME"])
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(600)).await;
            Ok("home_dispatched".into())
        }
        Action::Back => {
            run_cmd("/system/bin/input", &["keyevent", "KEYCODE_BACK"])
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok("back_dispatched".into())
        }
        Action::Key { key } => {
            let code = map_android_keycode(key).map_err(|e| (ErrorCode::InvalidInput, e))?;
            run_cmd("/system/bin/input", &["keyevent", code])
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(600)).await;
            Ok(format!("key_dispatched:{code}"))
        }
        Action::Text { text } => {
            let escaped = validate_android_text(text)?;
            run_cmd("/system/bin/input", &["text", &escaped])
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            tokio::time::sleep(Duration::from_millis(250)).await;
            Ok("text_dispatched".into())
        }
        Action::LaunchApp { app_id } => {
            if !validate_app_id(app_id) {
                return Err((
                    ErrorCode::InvalidInput,
                    format!("invalid Android app_id: {app_id:?}"),
                ));
            }
            // Prefer `cmd package resolve-activity --brief <app_id>` + `am start -W -n <component>`
            let resolved = run_cmd_output(
                "/system/bin/cmd",
                &["package", "resolve-activity", "--brief", app_id],
                ACTION_CMD_TIMEOUT,
            )
            .await
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .last()
                    .map(str::trim)
                    .filter(|l| l.contains('/'))
                    .map(str::to_string)
            });
            if let Some(component) = resolved {
                run_cmd("/system/bin/am", &["start", "-W", "-n", &component])
                    .await
                    .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            } else {
                run_cmd(
                    "/system/bin/monkey",
                    &["-p", app_id, "-c", "android.intent.category.LAUNCHER", "1"],
                )
                .await
                .map_err(|e| (ErrorCode::DeviceUnavailable, e))?;
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
            Ok("app_launched".into())
        }
    }
}

async fn handle_request(state: Arc<BridgeState>, req: MobileBridgeRequest) -> MobileBridgeResponse {
    match req {
        MobileBridgeRequest::Health => MobileBridgeResponse {
            ok: true,
            bridge: Some("android-shell-uid2000".into()),
            version: Some("2.0".into()),
            width: Some(state.width),
            height: Some(state.height),
            human_active: Some(state.human_active.load(Ordering::SeqCst)),
            ..Default::default()
        },
        MobileBridgeRequest::Screenshot => match capture_screenshot().await {
            Ok((w, h, ts, png)) => MobileBridgeResponse {
                ok: true,
                width: Some(w),
                height: Some(h),
                captured_at_ms: Some(ts),
                png_base64: Some(base64::engine::general_purpose::STANDARD.encode(png)),
                ..Default::default()
            },
            Err(err) => MobileBridgeResponse {
                ok: false,
                code: Some(ErrorCode::DeviceUnavailable),
                error: Some(err),
                ..Default::default()
            },
        },
        MobileBridgeRequest::UiTree => {
            let nodes = read_fast_ui_tree(state.width, state.height).await;
            MobileBridgeResponse {
                ok: true,
                nodes: Some(nodes),
                ..Default::default()
            }
        }
        MobileBridgeRequest::HumanInput { .. } => {
            state.human_active.store(true, Ordering::SeqCst);
            MobileBridgeResponse {
                ok: true,
                human_active: Some(true),
                detail: Some("human_preemption_active".into()),
                ..Default::default()
            }
        }
        MobileBridgeRequest::Action { action } => {
            if state.human_active.load(Ordering::SeqCst) {
                return MobileBridgeResponse {
                    ok: false,
                    code: Some(ErrorCode::HumanControlActive),
                    error: Some(
                        "human touch active on Android device; AI action blocked in 0ms".into(),
                    ),
                    ..Default::default()
                };
            }
            match execute_android_action(&action, state.width, state.height).await {
                Ok(detail) => MobileBridgeResponse {
                    ok: true,
                    detail: Some(detail),
                    ..Default::default()
                },
                Err((code, err)) => MobileBridgeResponse {
                    ok: false,
                    code: Some(code),
                    error: Some(err),
                    ..Default::default()
                },
            }
        }
    }
}

async fn handle_client(stream: TcpStream, state: Arc<BridgeState>) {
    let (reader, mut writer) = stream.into_split();
    let mut limited = BufReader::new(reader).take((MAX_MOBILE_BRIDGE_LINE_BYTES + 1) as u64);
    let mut line = Vec::new();
    match timeout(CLIENT_IO_TIMEOUT, limited.read_until(b'\n', &mut line)).await {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
        Ok(Ok(_)) => {}
    }
    let resp = if line.len() > MAX_MOBILE_BRIDGE_LINE_BYTES {
        MobileBridgeResponse {
            ok: false,
            code: Some(ErrorCode::InvalidInput),
            error: Some("bridge request exceeded MAX_MOBILE_BRIDGE_LINE_BYTES".into()),
            ..Default::default()
        }
    } else {
        match serde_json::from_slice::<MobileBridgeRequest>(&line) {
            Ok(req) => handle_request(state, req).await,
            Err(e) => MobileBridgeResponse {
                ok: false,
                code: Some(ErrorCode::InvalidInput),
                error: Some(format!("malformed bridge JSON request: {e}")),
                ..Default::default()
            },
        }
    };
    if let Ok(mut bytes) = serde_json::to_vec(&resp) {
        bytes.push(b'\n');
        let _ = timeout(CLIENT_IO_TIMEOUT, writer.write_all(&bytes)).await;
        let _ = timeout(CLIENT_IO_TIMEOUT, writer.flush()).await;
    }
}

async fn wait_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    let addr = match parse_bind_addr() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    let (width, height) = detect_display_size().await;
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: failed to bind loopback {addr}: {e}");
            std::process::exit(1);
        }
    };
    let state = Arc::new(BridgeState {
        width,
        height,
        human_active: AtomicBool::new(false),
    });
    eprintln!(
        "mgo android_self_bridge listening on {} ({}x{}, loopback-only)",
        addr, width, height
    );

    let shutdown = wait_shutdown();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => {
                eprintln!("mgo android_self_bridge shutting down cleanly");
                break;
            }
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    let st = Arc::clone(&state);
                    tokio::spawn(handle_client(stream, st));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_coord_rejects_negative_and_out_of_bounds() {
        assert_eq!(validate_coord(0, 0, 1080, 2400).unwrap(), (0, 0));
        assert_eq!(
            validate_coord(1079, 2399, 1080, 2400).unwrap(),
            (1079, 2399)
        );
        assert!(validate_coord(-1, 10, 1080, 2400).is_err());
        assert!(validate_coord(10, -5, 1080, 2400).is_err());
        assert!(validate_coord(1080, 0, 1080, 2400).is_err());
        assert!(validate_coord(0, 2400, 1080, 2400).is_err());
        assert!(validate_coord(10, 10, 0, 2400).is_err());
    }

    #[test]
    fn validate_swipe_duration_bounds_and_clamps() {
        assert_eq!(validate_swipe_duration(10).unwrap(), 50);
        assert_eq!(validate_swipe_duration(350).unwrap(), 350);
        assert_eq!(validate_swipe_duration(5_000).unwrap(), 3_000);
        assert!(validate_swipe_duration(0).is_err());
        assert!(validate_swipe_duration(MAX_SWIPE_DURATION_MS + 1).is_err());
    }

    #[test]
    fn validate_android_text_rejects_unsafe_and_escapes_spaces() {
        assert_eq!(
            validate_android_text("hello world-123").unwrap(),
            "hello%sworld-123"
        );
        assert!(validate_android_text("").is_err());
        assert!(validate_android_text(&"a".repeat(MAX_TEXT_BYTES + 1)).is_err());
        assert!(validate_android_text("bad%s").is_err());
        assert!(validate_android_text("bad;rm").is_err());
        assert!(validate_android_text("bad$(id)").is_err());
        assert!(validate_android_text("line1\nline2").is_err());
        assert!(validate_android_text("non-ascii-中文").is_err());
    }
}
