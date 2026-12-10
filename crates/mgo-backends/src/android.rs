use crate::android_protocol::{
    AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP, AMOTION_EVENT_ACTION_DOWN,
    AMOTION_EVENT_ACTION_MOVE, AMOTION_EVENT_ACTION_UP, DEV_MSG_TYPE_ACK_CLIPBOARD,
    DEV_MSG_TYPE_CLIPBOARD, DEV_MSG_TYPE_UHID_OUTPUT, DEVICE_NAME_FIELD_LENGTH,
    POINTER_ID_GENERIC_FINGER, SCRCPY_REMOTE_JAR_PATH, VideoHeaderPacket, build_scrcpy_server_args,
    encode_inject_keycode, encode_inject_text, encode_inject_touch, encode_set_clipboard,
    map_key_to_android_keycode, parse_adb_devices_output, parse_device_meta_name,
    parse_uiautomator_xml, parse_video_packet_header,
};
use async_trait::async_trait;
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, FramePacket, HumanInputEvent, LatencyStats, LatencyTracker, Platform,
    RgbaFrame, StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, now_ms,
    validate_app_id,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock, broadcast};
use tokio::time::{Duration, sleep, timeout};
use tracing::{debug, warn};
use uuid::Uuid;

const INJECT_TEXT_MAX_LENGTH: usize = 300;
const MAX_GOP_PACKETS: usize = 60;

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

struct ScrcpyStreamState {
    serial: String,
    adb_bin: PathBuf,
    local_port: u16,
    width: Arc<RwLock<u32>>,
    height: Arc<RwLock<u32>>,
    tx: broadcast::Sender<FramePacket>,
    cached_config: Arc<RwLock<Option<FramePacket>>>,
    /// Retains the current GOP (`[latest_keyframe, delta1, ...]`, capped at `MAX_GOP_PACKETS`)
    /// so `ffmpeg` can decode the genuinely latest frame rather than a stale keyframe.
    gop_frames: Arc<RwLock<Vec<FramePacket>>>,
    control_writer: Arc<Mutex<tokio::net::tcp::OwnedWriteHalf>>,
    last_clipboard: Arc<RwLock<Option<String>>>,
    last_clipboard_ack: Arc<AtomicU64>,
    clipboard_seq: Arc<AtomicU64>,
    latency: Arc<Mutex<LatencyTracker>>,
    child: Mutex<Child>,
    reader_task: tokio::task::JoinHandle<()>,
    control_reader_task: tokio::task::JoinHandle<()>,
}

impl ScrcpyStreamState {
    async fn write_ctrl(&self, data: &[u8]) -> Result<(), BackendError> {
        self.control_writer
            .lock()
            .await
            .write_all(data)
            .await
            .map_err(|e| BackendError::Unavailable(e.to_string()))
    }

    /// Per scrcpy 5.0.1 `POINTER_ID_GENERIC_FINGER`, `action_button` and `buttons` MUST be 0.
    async fn send_touch(&self, action: u8, x: i32, y: i32, down: bool) -> Result<(), BackendError> {
        let w = *self.width.read().await as u16;
        let h = *self.height.read().await as u16;
        let pressure = if down { 0xffff } else { 0 };
        let pkt = encode_inject_touch(
            action,
            POINTER_ID_GENERIC_FINGER,
            x,
            y,
            w,
            h,
            pressure,
            0,
            0,
        );
        self.write_ctrl(&pkt).await
    }

    async fn send_keycode_tap(&self, keycode: u32) -> Result<(), BackendError> {
        let mut writer = self.control_writer.lock().await;
        writer
            .write_all(&encode_inject_keycode(
                AKEY_EVENT_ACTION_DOWN,
                keycode,
                0,
                0,
            ))
            .await
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;
        writer
            .write_all(&encode_inject_keycode(AKEY_EVENT_ACTION_UP, keycode, 0, 0))
            .await
            .map_err(|e| BackendError::Unavailable(e.to_string()))
    }

    async fn shutdown(&self) {
        self.reader_task.abort();
        self.control_reader_task.abort();
        let _ = self.child.lock().await.kill().await;
        let _ = Command::new(&self.adb_bin)
            .args([
                "-s",
                &self.serial,
                "forward",
                "--remove",
                &format!("tcp:{}", self.local_port),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

impl Drop for ScrcpyStreamState {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.control_reader_task.abort();
        let _ = std::process::Command::new(&self.adb_bin)
            .args([
                "-s",
                &self.serial,
                "forward",
                "--remove",
                &format!("tcp:{}", self.local_port),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub struct AndroidBackend {
    node_id: String,
    adb_bin: Option<PathBuf>,
    scrcpy_jar: Option<PathBuf>,
    ffmpeg_bin: Option<PathBuf>,
    streams: RwLock<HashMap<String, Arc<ScrcpyStreamState>>>,
}

impl AndroidBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            adb_bin: discover_adb_binary(),
            scrcpy_jar: discover_scrcpy_server_jar(),
            ffmpeg_bin: discover_ffmpeg_binary(),
            streams: RwLock::new(HashMap::new()),
        }
    }

    fn adb(&self) -> Result<&Path, BackendError> {
        self.adb_bin
            .as_deref()
            .ok_or_else(|| BackendError::Unavailable("adb binary not found".into()))
    }

    fn parse_serial(device_id: &str) -> &str {
        device_id.strip_prefix("android:").unwrap_or(device_id)
    }

    async fn check_device_ready(&self, serial: &str) -> Result<(), BackendError> {
        let out = Command::new(self.adb()?)
            .args(["devices", "-l"])
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("adb devices failed: {e}")))?;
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
        if let Some(existing) = self.streams.read().await.get(device_id).cloned() {
            return Ok(existing);
        }
        let serial = Self::parse_serial(device_id).to_string();
        self.check_device_ready(&serial).await?;

        let adb = self.adb()?.to_path_buf();
        let jar = self
            .scrcpy_jar
            .clone()
            .ok_or_else(|| BackendError::Unavailable("scrcpy-server jar not found".into()))?;

        let push = Command::new(&adb)
            .args([
                "-s",
                &serial,
                "push",
                jar.to_string_lossy().as_ref(),
                SCRCPY_REMOTE_JAR_PATH,
            ])
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("adb push failed: {e}")))?;
        if !push.status.success() {
            return Err(BackendError::Unavailable(format!(
                "adb push failed: {}",
                String::from_utf8_lossy(&push.stderr).trim()
            )));
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| BackendError::Internal(e.to_string()))?;
        let local_port = listener
            .local_addr()
            .map_err(|e| BackendError::Internal(e.to_string()))?
            .port();
        drop(listener);

        let scid =
            u32::from_be_bytes(Uuid::new_v4().as_bytes()[0..4].try_into().unwrap()) & 0x7fff_ffff;
        let fwd = Command::new(&adb)
            .args([
                "-s",
                &serial,
                "forward",
                &format!("tcp:{local_port}"),
                &format!("localabstract:scrcpy_{scid:08x}"),
            ])
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("adb forward failed: {e}")))?;
        if !fwd.status.success() {
            return Err(BackendError::Unavailable(format!(
                "adb forward failed: {}",
                String::from_utf8_lossy(&fwd.stderr).trim()
            )));
        }

        let child = Command::new(&adb)
            .args(["-s", &serial, "shell"])
            .args(build_scrcpy_server_args(scid, 1280, 30))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| BackendError::Internal(format!("spawn scrcpy-server failed: {e}")))?;

        let mut video_stream = None;
        for _ in 0..40 {
            if let Ok(Ok(mut s)) = timeout(
                Duration::from_millis(200),
                TcpStream::connect(("127.0.0.1", local_port)),
            )
            .await
            {
                let mut dummy = [0u8; 1];
                if timeout(Duration::from_millis(250), s.read_exact(&mut dummy))
                    .await
                    .is_ok_and(|r| r.is_ok())
                {
                    video_stream = Some(s);
                    break;
                }
            }
            sleep(Duration::from_millis(75)).await;
        }
        let mut video_stream = video_stream.ok_or_else(|| {
            BackendError::Unavailable("timed out waiting for scrcpy-server video socket".into())
        })?;

        let control_stream = timeout(
            Duration::from_secs(3),
            TcpStream::connect(("127.0.0.1", local_port)),
        )
        .await
        .map_err(|_| BackendError::Unavailable("control socket connect timeout".into()))?
        .map_err(|e| BackendError::Unavailable(e.to_string()))?;

        // Read 64B device meta + 4B video codec id
        let mut dev_meta = [0u8; DEVICE_NAME_FIELD_LENGTH];
        video_stream
            .read_exact(&mut dev_meta)
            .await
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;
        let mut codec_buf = [0u8; 4];
        video_stream
            .read_exact(&mut codec_buf)
            .await
            .map_err(|e| BackendError::Unavailable(e.to_string()))?;

        // Synchronously read initial SessionMeta + Config (SPS/PPS) before returning StreamHandle
        // so `width`/`height` match `scrcpy-server 5.0.1`'s `videoSize` and `initial_config` is ready on cold start!
        let mut init_w = 1080u32;
        let mut init_h = 2400u32;
        let mut init_cfg: Option<FramePacket> = None;
        let mut init_gop: Vec<FramePacket> = Vec::new();
        let mut init_seq = 0u32;

        for _ in 0..3 {
            let mut hdr = [0u8; 12];
            let read_res = timeout(Duration::from_secs(2), video_stream.read_exact(&mut hdr)).await;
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
                    let mut payload = vec![0u8; payload_size as usize];
                    video_stream
                        .read_exact(&mut payload)
                        .await
                        .map_err(|e| BackendError::Unavailable(e.to_string()))?;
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
                        break;
                    } else {
                        if is_keyframe {
                            init_gop.clear();
                        }
                        init_gop.push(pkt);
                        break;
                    }
                }
            }
        }

        debug!(
            serial = %serial,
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
        let gop_frames = Arc::new(RwLock::new(init_gop));
        let latency = Arc::new(Mutex::new(LatencyTracker::new(256)));
        let last_clipboard = Arc::new(RwLock::new(None));
        let last_clipboard_ack = Arc::new(AtomicU64::new(0));

        let (tx_c, w_c, h_c, cfg_c, gop_c, lat_c) = (
            tx.clone(),
            Arc::clone(&width),
            Arc::clone(&height),
            Arc::clone(&cached_config),
            Arc::clone(&gop_frames),
            Arc::clone(&latency),
        );
        let reader_task = tokio::spawn(async move {
            let mut seq = init_seq;
            let mut hdr = [0u8; 12];
            while video_stream.read_exact(&mut hdr).await.is_ok() {
                match parse_video_packet_header(&hdr) {
                    VideoHeaderPacket::SessionMeta {
                        width: w,
                        height: h,
                        ..
                    } => {
                        *w_c.write().await = w;
                        *h_c.write().await = h;
                    }
                    VideoHeaderPacket::FrameMeta {
                        is_config,
                        is_keyframe,
                        payload_size,
                        ..
                    } => {
                        let t0 = now_ms();
                        let mut payload = vec![0u8; payload_size as usize];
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
        });

        let (mut ctrl_read, ctrl_write) = control_stream.into_split();
        let (clip_store, clip_ack) = (Arc::clone(&last_clipboard), Arc::clone(&last_clipboard_ack));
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
                        clip_ack.store(u64::from_be_bytes(sb), Ordering::SeqCst);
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

        let state = Arc::new(ScrcpyStreamState {
            serial,
            adb_bin: adb,
            local_port,
            width,
            height,
            tx,
            cached_config,
            gop_frames,
            control_writer: Arc::new(Mutex::new(ctrl_write)),
            last_clipboard,
            last_clipboard_ack,
            clipboard_seq: Arc::new(AtomicU64::new(1)),
            latency,
            child: Mutex::new(child),
            reader_task,
            control_reader_task,
        });
        self.streams
            .write()
            .await
            .insert(device_id.to_string(), Arc::clone(&state));
        Ok(state)
    }

    /// Decodes the full retained GOP (`SPS/PPS + keyframe + deltas`) and extracts the LAST
    /// decoded RGBA frame, preserving the genuine `captured_at_ms` of the last packet.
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
        if frame_bytes == 0 {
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
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(annex_b).await;
            let _ = stdin.shutdown().await;
        }
        let out = timeout(Duration::from_secs(3), child.wait_with_output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() || out.stdout.len() < frame_bytes {
            return None;
        }
        let start = out.stdout.len() - frame_bytes;
        Some(RgbaFrame {
            width,
            height,
            captured_at_ms,
            rgba: out.stdout[start..].to_vec(),
        })
    }

    async fn adb_screencap_rgba(&self, serial: &str) -> Result<RgbaFrame, BackendError> {
        let out = Command::new(self.adb()?)
            .args(["-s", serial, "exec-out", "screencap", "-p"])
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("adb screencap failed: {e}")))?;
        if !out.status.success() || out.stdout.is_empty() {
            return Err(BackendError::Unavailable("adb screencap empty".into()));
        }
        decode_png_to_rgba(&out.stdout, now_ms()).map_err(BackendError::Internal)
    }

    async fn capture_rgba_internal(
        &self,
        device_id: &str,
        min_timestamp_ms: Option<u64>,
    ) -> Result<RgbaFrame, BackendError> {
        let serial = Self::parse_serial(device_id);
        self.check_device_ready(serial).await?;

        if let Some(stream) = self.streams.read().await.get(device_id).cloned()
            && let Some(cfg) = stream.cached_config.read().await.clone()
        {
            let gop = stream.gop_frames.read().await.clone();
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

        // Fall back to live adb screencap whenever stream GOP is unavailable or predates `min_timestamp_ms`.
        self.adb_screencap_rgba(serial).await
    }
}

#[async_trait]
impl ControlBackend for AndroidBackend {
    fn name(&self) -> &'static str {
        "android"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let Some(adb) = self.adb_bin.as_ref() else {
            return Vec::new();
        };
        let Ok(out) = Command::new(adb).args(["devices", "-l"]).output().await else {
            return Vec::new();
        };
        let has_scrcpy = self.scrcpy_jar.is_some();
        parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .map(|d| {
                let ready = d.state == ConnectionState::Ready;
                DeviceDescriptor {
                    id: format!("android:{}", d.serial),
                    name: d.model,
                    platform: Platform::Android,
                    target_kind: TargetKind::AttachedPhone,
                    state: d.state,
                    is_mock: false,
                    width: 1080,
                    height: 2400,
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
                    } else {
                        None
                    },
                }
            })
            .collect()
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let stream = self.ensure_stream(device_id).await?;
        Ok(StreamHandle {
            rx: stream.tx.subscribe(),
            width: *stream.width.read().await,
            height: *stream.height.read().await,
            codec: VideoCodecKind::H264,
            initial_config: stream.cached_config.read().await.clone(),
            initial_keyframe: None,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some(stream) = self.streams.write().await.remove(device_id) {
            stream.shutdown().await;
        }
        Ok(())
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
        let out = Command::new(self.adb()?)
            .args(["-s", serial, "exec-out", "uiautomator", "dump", "/dev/tty"])
            .output()
            .await
            .map_err(|e| BackendError::Internal(format!("uiautomator dump failed: {e}")))?;
        Ok(parse_uiautomator_xml(&String::from_utf8_lossy(&out.stdout)))
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let stream = self.ensure_stream(device_id).await?;
        let t0 = now_ms();
        match event {
            HumanInputEvent::PointerDown { x, y } => {
                stream
                    .send_touch(AMOTION_EVENT_ACTION_DOWN, *x, *y, true)
                    .await?;
            }
            HumanInputEvent::PointerMove { x, y } => {
                stream
                    .send_touch(AMOTION_EVENT_ACTION_MOVE, *x, *y, true)
                    .await?;
            }
            HumanInputEvent::PointerUp { x, y } => {
                stream
                    .send_touch(AMOTION_EVENT_ACTION_UP, *x, *y, false)
                    .await?;
            }
            HumanInputEvent::KeyPress { key } => {
                stream
                    .send_keycode_tap(map_key_to_android_keycode(key))
                    .await?;
            }
        }
        stream
            .latency
            .lock()
            .await
            .record(now_ms().saturating_sub(t0));
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let serial = Self::parse_serial(device_id);
        self.check_device_ready(serial).await?;

        if let Action::LaunchApp { app_id } = action {
            if !validate_app_id(app_id) {
                return Err(BackendError::InvalidInput(format!(
                    "invalid package name: {app_id}"
                )));
            }
            let out = Command::new(self.adb()?)
                .args([
                    "-s",
                    serial,
                    "shell",
                    "monkey",
                    "-p",
                    app_id,
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "1",
                ])
                .output()
                .await
                .map_err(|e| BackendError::Internal(e.to_string()))?;
            if !out.status.success() {
                return Err(BackendError::Unavailable(format!(
                    "launch_app failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            return Ok(ActionExecResult::ok(format!("launched {app_id}")));
        }

        let stream = self.ensure_stream(device_id).await?;
        match action {
            Action::Tap { x, y } => {
                stream
                    .send_touch(AMOTION_EVENT_ACTION_DOWN, *x, *y, true)
                    .await?;
                sleep(Duration::from_millis(25)).await;
                stream
                    .send_touch(AMOTION_EVENT_ACTION_UP, *x, *y, false)
                    .await?;
                Ok(ActionExecResult::ok("scrcpy tap injected"))
            }
            Action::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => {
                let steps = ((*duration_ms / 16).clamp(4, 30)) as i32;
                let delay = Duration::from_millis((*duration_ms as u64 / steps as u64).max(5));
                stream
                    .send_touch(AMOTION_EVENT_ACTION_DOWN, *x1, *y1, true)
                    .await?;
                for i in 1..=steps {
                    sleep(delay).await;
                    let nx = x1 + (x2 - x1) * i / steps;
                    let ny = y1 + (y2 - y1) * i / steps;
                    stream
                        .send_touch(AMOTION_EVENT_ACTION_MOVE, nx, ny, true)
                        .await?;
                }
                stream
                    .send_touch(AMOTION_EVENT_ACTION_UP, *x2, *y2, false)
                    .await?;
                Ok(ActionExecResult::ok("scrcpy swipe injected"))
            }
            Action::Key { key } => {
                let code = map_key_to_android_keycode(key);
                stream.send_keycode_tap(code).await?;
                Ok(ActionExecResult::ok(format!(
                    "scrcpy keycode {code} injected"
                )))
            }
            Action::Text { text } => {
                if text.is_ascii() && text.len() <= INJECT_TEXT_MAX_LENGTH {
                    stream.write_ctrl(&encode_inject_text(text)).await?;
                    Ok(ActionExecResult::ok("scrcpy ascii text injected"))
                } else {
                    // Non-ASCII UTF-8 or > 300B (`INJECT_TEXT_MAX_LENGTH`) routed via SET_CLIPBOARD + paste + ACK
                    let seq = stream.clipboard_seq.fetch_add(1, Ordering::SeqCst);
                    stream
                        .write_ctrl(&encode_set_clipboard(seq, true, text))
                        .await?;
                    for _ in 0..10 {
                        if stream.last_clipboard_ack.load(Ordering::SeqCst) >= seq {
                            return Ok(ActionExecResult::ok("scrcpy clipboard paste acked"));
                        }
                        sleep(Duration::from_millis(25)).await;
                    }
                    let _ = stream.last_clipboard.read().await;
                    Ok(ActionExecResult::unknown("clipboard paste ack timed out"))
                }
            }
            Action::Home => {
                stream.send_keycode_tap(3).await?;
                Ok(ActionExecResult::ok("scrcpy home injected"))
            }
            Action::Back => {
                stream.send_keycode_tap(4).await?;
                Ok(ActionExecResult::ok("scrcpy back injected"))
            }
            Action::LaunchApp { .. } => unreachable!(),
        }
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        if let Some(stream) = self.streams.read().await.get(device_id).cloned() {
            stream.latency.lock().await.stats()
        } else {
            LatencyStats::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
