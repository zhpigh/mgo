//! Direction C (Phone -> Self) unified on-device mobile self-control backends.
//!
//! All three mobile self-control runtimes share the exact same `ControlBackend` trait,
//! `SessionManager`, 0ms human preemption, 3-state idempotency (`Sent` / `NotSent` /
//! `OutcomeUnknown`), high-risk approval gate, and redacted JSONL audit trail:
//!
//! - **`AndroidSelfBackend` (`mobile-self:android`)**:
//!   Connects strictly over local loopback TCP (`127.0.0.1:17331`, override via
//!   `MGO_ANDROID_SELF_ADDR`; on-device abstract socket `@mgo_android_self` contract)
//!   to an MIT Kotlin/Java Android `AccessibilityService` + `app_process` bridge
//!   (`mobile/android/MgoSelfBridgeService.kt`) using newline-delimited JSON framing:
//!   `{"op":"health"|"screenshot"|"ui_tree"|"action"|"human_input", ...}\n`.
//!
//! - **`IosSelfBackend` (`mobile-self:ios`)**:
//!   Connects strictly over localhost (`http://127.0.0.1:8187`, override via
//!   `MGO_IOS_SELF_URL`) to the MIT `MgoRunnerServer` XCUITest loopback bridge
//!   (`ios-runner/MgoRunnerUITests/MgoRunnerServer.swift`, identical wire contract to B2).
//!   Strictly honest about iOS Developer Mode / non-App-Store XCUITest boundary and
//!   strictly fail-closed whenever the localhost runner is absent.
//!
//! - **`HarmonySelfBackend` (`mobile-self:harmonyos`)**:
//!   Connects strictly over local loopback TCP (`127.0.0.1:17333`, override via
//!   `MGO_HARMONY_SELF_ADDR`) to a HarmonyOS Accessibility Extension / `uitest` IPC bridge
//!   (`mobile/harmonyos/MgoSelfBridgeExtension.ets`), strictly fail-closed when absent.

use async_trait::async_trait;
use base64::Engine as _;
use bytes::Bytes;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, ErrorCode, FramePacket, HumanInputEvent, LatencyStats, Platform, RgbaFrame,
    StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, encode_rgba_to_png,
    now_ms, validate_app_id,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, broadcast, watch};
use tokio::time::{Duration, timeout};

/// Default loopback TCP port for the on-device Android Accessibility / `app_process` bridge.
pub const DEFAULT_ANDROID_SELF_PORT: u16 = 17331;
/// Documented Linux/Android Unix abstract socket name for on-device Android bridge deployments.
pub const ANDROID_SELF_ABSTRACT_SOCKET: &str = "@mgo_android_self";
/// Default localhost HTTP port for the MIT `MgoRunnerServer` XCUITest runner on iOS.
pub const DEFAULT_IOS_SELF_PORT: u16 = 8187;
/// Default loopback TCP port for the on-device HarmonyOS Accessibility / `uitest` IPC bridge.
pub const DEFAULT_HARMONY_SELF_PORT: u16 = 17333;
/// Maximum JSON-line frame size accepted from a local mobile self-control bridge (16 MiB).
pub const MAX_MOBILE_BRIDGE_LINE_BYTES: usize = 16 * 1024 * 1024;
/// Bounded I/O timeout for real on-device screenshot, UI tree, and action bridge calls
/// (real Android 12 `screencap -p` can exceed 3s on mid-range SoCs).
const MOBILE_BRIDGE_IO_TIMEOUT: Duration = Duration::from_secs(10);

/// Newline-delimited JSON request sent over loopback to Android / HarmonyOS on-device bridges.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MobileBridgeRequest {
    Health,
    Screenshot,
    UiTree,
    Action { action: Action },
    HumanInput { event: HumanInputEvent },
}

/// Newline-delimited JSON response returned by Android / HarmonyOS on-device bridges.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MobileBridgeResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<UiNode>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

enum BridgeIoError {
    /// Failed before dispatching the request (safe to report as `NotSent` / `Unavailable`).
    PreSend(String),
    /// Failed after dispatching bytes over the socket (must seal as `OutcomeUnknown`).
    PostSend(String),
}

fn validate_loopback_addr(addr: SocketAddr) -> Result<(), BackendError> {
    if !addr.ip().is_loopback() {
        return Err(BackendError::InvalidInput(format!(
            "refusing non-loopback mobile-self bridge address {addr}"
        )));
    }
    Ok(())
}

fn validate_loopback_http_url(raw: &str) -> Result<String, BackendError> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| {
        BackendError::InvalidInput(format!("invalid mobile-self iOS bridge URL {trimmed}: {e}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BackendError::InvalidInput(format!(
            "mobile-self iOS bridge URL must use http:// or https:// (got scheme {})",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(BackendError::InvalidInput(
            "refusing mobile-self iOS bridge URL containing userinfo credentials".into(),
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        BackendError::InvalidInput("mobile-self iOS bridge URL missing host".into())
    })?;
    let is_loopback =
        host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost");
    if !is_loopback {
        return Err(BackendError::InvalidInput(format!(
            "refusing non-loopback iOS self bridge host {host}"
        )));
    }
    let port_suffix = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!("{}://{host}{port_suffix}", parsed.scheme()))
}

async fn send_json_line_request(
    addr: SocketAddr,
    req: &MobileBridgeRequest,
    io_timeout: Duration,
) -> Result<MobileBridgeResponse, BridgeIoError> {
    if !addr.ip().is_loopback() {
        return Err(BridgeIoError::PreSend(format!(
            "refusing non-loopback mobile-self address {addr}"
        )));
    }
    let mut line = serde_json::to_vec(req)
        .map_err(|e| BridgeIoError::PreSend(format!("encode failed: {e}")))?;
    line.push(b'\n');

    let mut stream = timeout(io_timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| BridgeIoError::PreSend(format!("connect timeout to {addr}")))?
        .map_err(|e| BridgeIoError::PreSend(format!("connect failed to {addr}: {e}")))?;

    // Once write_all begins, any downstream I/O failure is post-send.
    timeout(io_timeout, stream.write_all(&line))
        .await
        .map_err(|_| BridgeIoError::PostSend("write timeout after connect".into()))?
        .map_err(|e| BridgeIoError::PostSend(format!("write failed: {e}")))?;
    let _ = stream.flush().await;

    let mut limited = BufReader::new(stream).take((MAX_MOBILE_BRIDGE_LINE_BYTES + 1) as u64);
    let mut buf = Vec::new();
    let n = timeout(io_timeout, limited.read_until(b'\n', &mut buf))
        .await
        .map_err(|_| BridgeIoError::PostSend("response read timeout".into()))?
        .map_err(|e| BridgeIoError::PostSend(format!("response read failed: {e}")))?;
    if n == 0 {
        return Err(BridgeIoError::PostSend(
            "bridge closed connection before response".into(),
        ));
    }
    if buf.len() > MAX_MOBILE_BRIDGE_LINE_BYTES {
        return Err(BridgeIoError::PostSend(
            "bridge response exceeded MAX_MOBILE_BRIDGE_LINE_BYTES".into(),
        ));
    }
    serde_json::from_slice::<MobileBridgeResponse>(&buf)
        .map_err(|e| BridgeIoError::PostSend(format!("malformed bridge JSON response: {e}")))
}

fn map_bridge_error(resp: &MobileBridgeResponse, fallback_ctx: &str) -> BackendError {
    let msg = resp
        .error
        .clone()
        .or_else(|| resp.detail.clone())
        .unwrap_or_else(|| format!("{fallback_ctx} rejected by on-device bridge"));
    match resp.code {
        Some(code) => BackendError::Peer(code, msg),
        None => BackendError::Unavailable(msg),
    }
}

fn spawn_png_poll_stream<F, Fut>(
    streams: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
    device_id: String,
    initial_frame: RgbaFrame,
    fetch_frame: F,
) -> Result<StreamHandle, BackendError>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<RgbaFrame, BackendError>> + Send,
{
    let width = initial_frame.width;
    let height = initial_frame.height;
    let init_png = encode_rgba_to_png(&initial_frame).map_err(BackendError::Internal)?;
    let initial_pkt = FramePacket {
        seq: 1,
        timestamp_ms: initial_frame.captured_at_ms,
        codec: VideoCodecKind::Png,
        is_config: false,
        is_keyframe: true,
        width,
        height,
        payload: Bytes::from(init_png),
    };

    let (tx, rx) = broadcast::channel(16);
    let (cancel_tx, mut cancel_rx) = watch::channel(false);

    tokio::spawn(async move {
        {
            let mut guard = streams.lock().await;
            if let Some(prev) = guard.insert(device_id.clone(), cancel_tx) {
                let _ = prev.send(true);
            }
        }
        let mut seq: u32 = 2;
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    if tx.receiver_count() == 0 {
                        continue;
                    }
                    if let Ok(frame) = fetch_frame().await
                        && let Ok(png) = encode_rgba_to_png(&frame)
                    {
                        let pkt = FramePacket {
                            seq,
                            timestamp_ms: frame.captured_at_ms,
                            codec: VideoCodecKind::Png,
                            is_config: false,
                            is_keyframe: true,
                            width: frame.width,
                            height: frame.height,
                            payload: Bytes::from(png),
                        };
                        seq = seq.wrapping_add(1);
                        let _ = tx.send(pkt);
                    }
                }
            }
        }
        let _ = streams.lock().await.remove(&device_id);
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

// ============================================================================
// 1. Android On-Device Self-Control Backend (`AndroidSelfBackend`)
// ============================================================================

/// Direction C1 (`Android -> Android`): connects over local loopback (or `@mgo_android_self`
/// abstract socket bridge) to an MIT Android AccessibilityService / `app_process` uid 2000 bridge.
pub struct AndroidSelfBackend {
    node_id: String,
    endpoint: Option<SocketAddr>,
    streams: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl AndroidSelfBackend {
    pub const DEVICE_ID: &'static str = "mobile-self:android";

    pub fn from_env(node_id: impl Into<String>) -> Self {
        let endpoint = std::env::var("MGO_ANDROID_SELF_ADDR")
            .ok()
            .and_then(|v| v.trim().parse::<SocketAddr>().ok())
            .or_else(|| {
                if cfg!(target_os = "android") {
                    Some(SocketAddr::from((
                        [127, 0, 0, 1],
                        DEFAULT_ANDROID_SELF_PORT,
                    )))
                } else {
                    None
                }
            });
        Self {
            node_id: node_id.into(),
            endpoint,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_endpoint(node_id: impl Into<String>, endpoint: SocketAddr) -> Self {
        Self {
            node_id: node_id.into(),
            endpoint: Some(endpoint),
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn require_endpoint(&self) -> Result<SocketAddr, BackendError> {
        let addr = self.endpoint.ok_or_else(|| {
            BackendError::Unavailable(
                "android-self bridge not configured (set MGO_ANDROID_SELF_ADDR on-device)".into(),
            )
        })?;
        validate_loopback_addr(addr)?;
        Ok(addr)
    }

    async fn fetch_rgba_from(addr: SocketAddr) -> Result<RgbaFrame, BackendError> {
        let resp = send_json_line_request(
            addr,
            &MobileBridgeRequest::Screenshot,
            MOBILE_BRIDGE_IO_TIMEOUT,
        )
        .await
        .map_err(|e| match e {
            BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => BackendError::Unavailable(m),
        })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "android-self screenshot"));
        }
        let b64 = resp.png_base64.ok_or_else(|| {
            BackendError::Internal("android-self screenshot response missing png_base64".into())
        })?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BackendError::Internal(format!("invalid android-self png base64: {e}")))?;
        let ts = resp.captured_at_ms.unwrap_or_else(now_ms);
        decode_png_to_rgba(&png, ts).map_err(BackendError::Internal)
    }
}

#[async_trait]
impl ControlBackend for AndroidSelfBackend {
    fn name(&self) -> &'static str {
        "android-self"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let Some(addr) = self.endpoint else {
            return Vec::new();
        };
        if validate_loopback_addr(addr).is_err() {
            return vec![MobileSelfBackend::descriptor_for(
                Platform::Android,
                &self.node_id,
            )];
        }
        match send_json_line_request(
            addr,
            &MobileBridgeRequest::Health,
            Duration::from_millis(500),
        )
        .await
        {
            Ok(resp) if resp.ok => vec![DeviceDescriptor {
                id: Self::DEVICE_ID.to_string(),
                name: "Android On-Device Self Runtime".to_string(),
                platform: Platform::Android,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Ready,
                is_mock: false,
                width: resp.width.unwrap_or(1080),
                height: resp.height.unwrap_or(2400),
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: true,
                    screenshot_rgba: true,
                    ui_tree: true,
                    touch: true,
                    pointer: false,
                    keyboard: true,
                    text_input: true,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(format!(
                    "Android on-device loopback bridge ready ({}, contract {})",
                    resp.bridge
                        .as_deref()
                        .unwrap_or("accessibility+app_process"),
                    ANDROID_SELF_ABSTRACT_SOCKET
                )),
                display_corner_radii_px: None,
            }],
            _ => vec![MobileSelfBackend::descriptor_for(
                Platform::Android,
                &self.node_id,
            )],
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let initial = Self::fetch_rgba_from(addr).await?;
        spawn_png_poll_stream(
            Arc::clone(&self.streams),
            device_id.to_string(),
            initial,
            move || Self::fetch_rgba_from(addr),
        )
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some(tx) = self.streams.lock().await.remove(device_id) {
            let _ = tx.send(true);
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let txs: Vec<_> = self
            .streams
            .lock()
            .await
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        let count = txs.len();
        for tx in txs {
            let _ = tx.send(true);
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        Self::fetch_rgba_from(addr).await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let resp =
            send_json_line_request(addr, &MobileBridgeRequest::UiTree, MOBILE_BRIDGE_IO_TIMEOUT)
                .await
                .map_err(|e| match e {
                    BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => {
                        BackendError::Unavailable(m)
                    }
                })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "android-self ui_tree"));
        }
        Ok(resp.nodes.unwrap_or_default())
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let resp = send_json_line_request(
            addr,
            &MobileBridgeRequest::HumanInput {
                event: event.clone(),
            },
            Duration::from_secs(3),
        )
        .await
        .map_err(|e| match e {
            BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => BackendError::Unavailable(m),
        })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "android-self human_input"));
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        if let Action::LaunchApp { app_id } = action
            && !validate_app_id(app_id)
        {
            return Err(BackendError::InvalidInput(format!(
                "invalid Android package app_id: {app_id:?}"
            )));
        }
        let addr = self.require_endpoint()?;
        if simulate_unknown {
            return Ok(ActionExecResult::unknown(
                "simulated post-dispatch unknown outcome on android-self",
            ));
        }
        match send_json_line_request(
            addr,
            &MobileBridgeRequest::Action {
                action: action.clone(),
            },
            MOBILE_BRIDGE_IO_TIMEOUT,
        )
        .await
        {
            Ok(resp) if resp.ok => Ok(ActionExecResult::ok(
                resp.detail
                    .unwrap_or_else(|| "android-self action executed".into()),
            )),
            Ok(resp) => Err(map_bridge_error(&resp, "android-self action")),
            Err(BridgeIoError::PreSend(m)) => Err(BackendError::Unavailable(m)),
            Err(BridgeIoError::PostSend(m)) => Ok(ActionExecResult::unknown(format!(
                "android-self bridge transport failed after dispatch (sealed unknown): {m}"
            ))),
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

// ============================================================================
// 2. iOS On-Device Self-Control Backend (`IosSelfBackend`)
// ============================================================================

#[derive(Debug, Deserialize)]
struct IosRunnerDimensions {
    width: u32,
    height: u32,
}

#[derive(Debug, Deserialize)]
struct IosRunnerHealth {
    ok: bool,
    #[serde(default)]
    screen_pixels: Option<IosRunnerDimensions>,
    #[serde(default)]
    screen_points: Option<IosRunnerDimensions>,
}

#[derive(Debug, Deserialize)]
struct IosRunnerTree {
    #[serde(default)]
    nodes: Vec<UiNode>,
}

/// Direction C2 (`iOS -> iOS`): connects strictly over localhost to the MIT `MgoRunnerServer`
/// XCUITest loopback bridge (same clean HTTP wire contract as B2). Strictly honest about iOS
/// Developer Mode / non-App-Store XCUITest boundary and strictly fail-closed when runner absent.
pub struct IosSelfBackend {
    node_id: String,
    runner_url: Option<String>,
    http: reqwest::Client,
    streams: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl IosSelfBackend {
    pub const DEVICE_ID: &'static str = "mobile-self:ios";

    pub fn from_env(node_id: impl Into<String>) -> Self {
        let runner_url = std::env::var("MGO_IOS_SELF_URL")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| {
                if cfg!(target_os = "ios") {
                    Some(format!("http://127.0.0.1:{DEFAULT_IOS_SELF_PORT}"))
                } else {
                    None
                }
            });
        Self::build(node_id.into(), runner_url)
    }

    pub fn with_endpoint(node_id: impl Into<String>, runner_url: impl Into<String>) -> Self {
        Self::build(node_id.into(), Some(runner_url.into()))
    }

    fn build(node_id: String, runner_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("reqwest client");
        Self {
            node_id,
            runner_url,
            http,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn require_url(&self) -> Result<String, BackendError> {
        let raw = self.runner_url.as_deref().ok_or_else(|| {
            BackendError::Unavailable(
                "iOS on-device self-control is fail-closed without localhost MIT MgoRunnerServer (Developer Mode / non-App-Store boundary)".into(),
            )
        })?;
        validate_loopback_http_url(raw)
    }

    async fn fetch_rgba_from(
        http: &reqwest::Client,
        base_url: &str,
    ) -> Result<RgbaFrame, BackendError> {
        let resp = http
            .get(format!("{base_url}/screenshot"))
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("ios-self screenshot failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(BackendError::Unavailable(format!(
                "ios-self runner returned HTTP {}",
                resp.status()
            )));
        }
        let png = resp
            .bytes()
            .await
            .map_err(|e| BackendError::Internal(format!("ios-self read png failed: {e}")))?;
        decode_png_to_rgba(&png, now_ms()).map_err(BackendError::Internal)
    }
}

#[async_trait]
impl ControlBackend for IosSelfBackend {
    fn name(&self) -> &'static str {
        "ios-self"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let Some(raw) = self.runner_url.as_deref() else {
            return Vec::new();
        };
        let Ok(base) = validate_loopback_http_url(raw) else {
            return vec![MobileSelfBackend::descriptor_for(
                Platform::Ios,
                &self.node_id,
            )];
        };
        let probe = timeout(
            Duration::from_millis(500),
            self.http.get(format!("{base}/health")).send(),
        )
        .await;
        match probe {
            Ok(Ok(resp)) if resp.status().is_success() => {
                if let Ok(health) = resp.json::<IosRunnerHealth>().await
                    && health.ok
                {
                    let dims = health.screen_pixels.or(health.screen_points);
                    return vec![DeviceDescriptor {
                        id: Self::DEVICE_ID.to_string(),
                        name: "iOS On-Device Self Runtime (XCUITest Loopback)".to_string(),
                        platform: Platform::Ios,
                        target_kind: TargetKind::LocalMobile,
                        state: ConnectionState::Ready,
                        is_mock: false,
                        width: dims.as_ref().map(|d| d.width).unwrap_or(1170),
                        height: dims.as_ref().map(|d| d.height).unwrap_or(2532),
                        node_id: self.node_id.clone(),
                        remote_peer_id: None,
                        capabilities: DeviceCapabilities {
                            video_stream: true,
                            screenshot_rgba: true,
                            ui_tree: true,
                            touch: true,
                            pointer: false,
                            keyboard: true,
                            text_input: true,
                            launch_app: true,
                            clipboard_readback: false,
                            human_preemption: true,
                        },
                        detail: Some(
                            "iOS localhost MIT MgoRunnerServer active (Developer Mode / non-App-Store XCUITest boundary)".into(),
                        ),
                        display_corner_radii_px: None,
                    }];
                }
                vec![MobileSelfBackend::descriptor_for(
                    Platform::Ios,
                    &self.node_id,
                )]
            }
            _ => vec![MobileSelfBackend::descriptor_for(
                Platform::Ios,
                &self.node_id,
            )],
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let base = self.require_url()?;
        let initial = Self::fetch_rgba_from(&self.http, &base).await?;
        let http = self.http.clone();
        spawn_png_poll_stream(
            Arc::clone(&self.streams),
            device_id.to_string(),
            initial,
            move || {
                let http = http.clone();
                let base = base.clone();
                async move { Self::fetch_rgba_from(&http, &base).await }
            },
        )
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some(tx) = self.streams.lock().await.remove(device_id) {
            let _ = tx.send(true);
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let txs: Vec<_> = self
            .streams
            .lock()
            .await
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        let count = txs.len();
        for tx in txs {
            let _ = tx.send(true);
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let base = self.require_url()?;
        Self::fetch_rgba_from(&self.http, &base).await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let base = self.require_url()?;
        let resp = self
            .http
            .get(format!("{base}/tree"))
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("ios-self tree failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(BackendError::Unavailable(format!(
                "ios-self tree returned HTTP {}",
                resp.status()
            )));
        }
        let parsed: IosRunnerTree = resp
            .json()
            .await
            .map_err(|e| BackendError::Internal(format!("ios-self tree decode failed: {e}")))?;
        Ok(parsed.nodes)
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let action = match event {
            HumanInputEvent::PointerDown { x, y } => Action::Tap { x: *x, y: *y },
            HumanInputEvent::KeyPress { key } => Action::Key { key: key.clone() },
            HumanInputEvent::PointerMove { .. } | HumanInputEvent::PointerUp { .. } => {
                return Ok(());
            }
        };
        let _ = self.execute_action(device_id, &action, false).await?;
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let base = self.require_url()?;
        if simulate_unknown {
            return Ok(ActionExecResult::unknown(
                "simulated post-dispatch unknown outcome on ios-self",
            ));
        }

        let (endpoint, body) = match action {
            Action::Tap { x, y } => ("/tap", json!({ "x": x, "y": y })),
            Action::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => (
                "/swipe",
                json!({ "x1": x1, "y1": y1, "x2": x2, "y2": y2, "duration_ms": duration_ms }),
            ),
            Action::Key { key } => ("/key", json!({ "key": key })),
            Action::Text { text } => ("/text", json!({ "text": text })),
            Action::LaunchApp { app_id } => {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid iOS bundle app_id: {app_id:?}"
                    )));
                }
                ("/launch", json!({ "bundle_id": app_id }))
            }
            Action::Home => ("/key", json!({ "key": "home" })),
            Action::Back => ("/key", json!({ "key": "back" })),
        };

        let resp = match self
            .http
            .post(format!("{base}{endpoint}"))
            .json(&body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) if e.is_connect() => {
                return Err(BackendError::Unavailable(format!(
                    "ios-self MgoRunnerServer unavailable before send: {e}"
                )));
            }
            Err(e) => {
                return Ok(ActionExecResult::unknown(format!(
                    "ios-self MgoRunnerServer transport error after dispatch (sealed unknown): {e}"
                )));
            }
        };
        if !resp.status().is_success() {
            return Err(BackendError::Unavailable(format!(
                "ios-self MgoRunnerServer returned HTTP {}",
                resp.status()
            )));
        }
        Ok(ActionExecResult::ok("ios-self XCUITest action executed"))
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

// ============================================================================
// 3. HarmonyOS On-Device Self-Control Backend (`HarmonySelfBackend`)
// ============================================================================

/// Direction C3 (`HarmonyOS -> HarmonyOS`): connects strictly over local loopback IPC to an
/// on-device HarmonyOS Accessibility Extension / `uitest` bridge. Strictly fail-closed when absent.
pub struct HarmonySelfBackend {
    node_id: String,
    endpoint: Option<SocketAddr>,
    streams: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl HarmonySelfBackend {
    pub const DEVICE_ID: &'static str = "mobile-self:harmonyos";

    pub fn from_env(node_id: impl Into<String>) -> Self {
        let endpoint = std::env::var("MGO_HARMONY_SELF_ADDR")
            .ok()
            .and_then(|v| v.trim().parse::<SocketAddr>().ok());
        Self {
            node_id: node_id.into(),
            endpoint,
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_endpoint(node_id: impl Into<String>, endpoint: SocketAddr) -> Self {
        Self {
            node_id: node_id.into(),
            endpoint: Some(endpoint),
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn require_endpoint(&self) -> Result<SocketAddr, BackendError> {
        let addr = self.endpoint.ok_or_else(|| {
            BackendError::Unavailable(
                "harmonyos-self bridge not configured (fail-closed without MGO_HARMONY_SELF_ADDR)"
                    .into(),
            )
        })?;
        validate_loopback_addr(addr)?;
        Ok(addr)
    }

    async fn fetch_rgba_from(addr: SocketAddr) -> Result<RgbaFrame, BackendError> {
        let resp = send_json_line_request(
            addr,
            &MobileBridgeRequest::Screenshot,
            MOBILE_BRIDGE_IO_TIMEOUT,
        )
        .await
        .map_err(|e| match e {
            BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => BackendError::Unavailable(m),
        })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "harmonyos-self screenshot"));
        }
        let b64 = resp.png_base64.ok_or_else(|| {
            BackendError::Internal("harmonyos-self screenshot missing png_base64".into())
        })?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| {
                BackendError::Internal(format!("invalid harmonyos-self png base64: {e}"))
            })?;
        let ts = resp.captured_at_ms.unwrap_or_else(now_ms);
        decode_png_to_rgba(&png, ts).map_err(BackendError::Internal)
    }
}

#[async_trait]
impl ControlBackend for HarmonySelfBackend {
    fn name(&self) -> &'static str {
        "harmonyos-self"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let Some(addr) = self.endpoint else {
            return Vec::new();
        };
        if validate_loopback_addr(addr).is_err() {
            return vec![MobileSelfBackend::descriptor_for(
                Platform::HarmonyOs,
                &self.node_id,
            )];
        }
        match send_json_line_request(
            addr,
            &MobileBridgeRequest::Health,
            Duration::from_millis(500),
        )
        .await
        {
            Ok(resp) if resp.ok => vec![DeviceDescriptor {
                id: Self::DEVICE_ID.to_string(),
                name: "HarmonyOS On-Device Self Runtime".to_string(),
                platform: Platform::HarmonyOs,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Ready,
                is_mock: false,
                width: resp.width.unwrap_or(1080),
                height: resp.height.unwrap_or(2340),
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: true,
                    screenshot_rgba: true,
                    ui_tree: true,
                    touch: true,
                    pointer: false,
                    keyboard: true,
                    text_input: true,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(format!(
                    "HarmonyOS on-device loopback IPC bridge ready ({})",
                    resp.bridge.as_deref().unwrap_or("accessibility+uitest")
                )),
                display_corner_radii_px: None,
            }],
            _ => vec![MobileSelfBackend::descriptor_for(
                Platform::HarmonyOs,
                &self.node_id,
            )],
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let initial = Self::fetch_rgba_from(addr).await?;
        spawn_png_poll_stream(
            Arc::clone(&self.streams),
            device_id.to_string(),
            initial,
            move || Self::fetch_rgba_from(addr),
        )
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some(tx) = self.streams.lock().await.remove(device_id) {
            let _ = tx.send(true);
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let txs: Vec<_> = self
            .streams
            .lock()
            .await
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        let count = txs.len();
        for tx in txs {
            let _ = tx.send(true);
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        Self::fetch_rgba_from(addr).await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let resp =
            send_json_line_request(addr, &MobileBridgeRequest::UiTree, MOBILE_BRIDGE_IO_TIMEOUT)
                .await
                .map_err(|e| match e {
                    BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => {
                        BackendError::Unavailable(m)
                    }
                })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "harmonyos-self ui_tree"));
        }
        Ok(resp.nodes.unwrap_or_default())
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        let addr = self.require_endpoint()?;
        let resp = send_json_line_request(
            addr,
            &MobileBridgeRequest::HumanInput {
                event: event.clone(),
            },
            Duration::from_secs(3),
        )
        .await
        .map_err(|e| match e {
            BridgeIoError::PreSend(m) | BridgeIoError::PostSend(m) => BackendError::Unavailable(m),
        })?;
        if !resp.ok {
            return Err(map_bridge_error(&resp, "harmonyos-self human_input"));
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        if device_id != Self::DEVICE_ID {
            return Err(BackendError::DeviceNotFound(device_id.to_string()));
        }
        if let Action::LaunchApp { app_id } = action
            && !validate_app_id(app_id)
        {
            return Err(BackendError::InvalidInput(format!(
                "invalid HarmonyOS bundle app_id: {app_id:?}"
            )));
        }
        let addr = self.require_endpoint()?;
        if simulate_unknown {
            return Ok(ActionExecResult::unknown(
                "simulated post-dispatch unknown outcome on harmonyos-self",
            ));
        }
        match send_json_line_request(
            addr,
            &MobileBridgeRequest::Action {
                action: action.clone(),
            },
            MOBILE_BRIDGE_IO_TIMEOUT,
        )
        .await
        {
            Ok(resp) if resp.ok => {
                Ok(ActionExecResult::ok(resp.detail.unwrap_or_else(|| {
                    "harmonyos-self action executed".into()
                })))
            }
            Ok(resp) => Err(map_bridge_error(&resp, "harmonyos-self action")),
            Err(BridgeIoError::PreSend(m)) => Err(BackendError::Unavailable(m)),
            Err(BridgeIoError::PostSend(m)) => Ok(ActionExecResult::unknown(format!(
                "harmonyos-self bridge transport failed after dispatch (sealed unknown): {m}"
            ))),
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

// ============================================================================
// 4. Unified Direction C Aggregator (`MobileSelfBackend`)
// ============================================================================

/// Unified Direction C (Phone -> Self) router exposing `AndroidSelfBackend`,
/// `IosSelfBackend`, and `HarmonySelfBackend` under a single `ControlBackend`.
pub struct MobileSelfBackend {
    android: AndroidSelfBackend,
    ios: IosSelfBackend,
    harmony: HarmonySelfBackend,
}

impl MobileSelfBackend {
    pub fn for_current_runtime(node_id: impl Into<String>) -> Self {
        let node_id = node_id.into();
        Self {
            android: AndroidSelfBackend::from_env(node_id.clone()),
            ios: IosSelfBackend::from_env(node_id.clone()),
            harmony: HarmonySelfBackend::from_env(node_id),
        }
    }

    /// Deterministic constructor for tests and explicit bridge wiring (avoids global env state).
    pub fn with_endpoints(
        node_id: impl Into<String>,
        android_addr: Option<SocketAddr>,
        ios_url: Option<String>,
        harmony_addr: Option<SocketAddr>,
    ) -> Self {
        let node_id = node_id.into();
        Self {
            android: match android_addr {
                Some(addr) => AndroidSelfBackend::with_endpoint(node_id.clone(), addr),
                None => AndroidSelfBackend {
                    node_id: node_id.clone(),
                    endpoint: None,
                    streams: Arc::new(Mutex::new(HashMap::new())),
                },
            },
            ios: match ios_url {
                Some(url) => IosSelfBackend::with_endpoint(node_id.clone(), url),
                None => IosSelfBackend::build(node_id.clone(), None),
            },
            harmony: match harmony_addr {
                Some(addr) => HarmonySelfBackend::with_endpoint(node_id, addr),
                None => HarmonySelfBackend {
                    node_id,
                    endpoint: None,
                    streams: Arc::new(Mutex::new(HashMap::new())),
                },
            },
        }
    }

    fn route(&self, device_id: &str) -> Result<&dyn ControlBackend, BackendError> {
        match device_id {
            AndroidSelfBackend::DEVICE_ID => Ok(&self.android),
            IosSelfBackend::DEVICE_ID => Ok(&self.ios),
            HarmonySelfBackend::DEVICE_ID => Ok(&self.harmony),
            _ => Err(BackendError::DeviceNotFound(device_id.to_string())),
        }
    }

    /// Explicit fail-closed contract descriptor for a mobile platform (used when bridge is absent).
    pub fn descriptor_for(platform: Platform, node_id: &str) -> DeviceDescriptor {
        match platform {
            Platform::Android => DeviceDescriptor {
                id: AndroidSelfBackend::DEVICE_ID.to_string(),
                name: "Android On-Device Self Runtime".to_string(),
                platform: Platform::Android,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: false,
                    screenshot_rgba: true,
                    ui_tree: true,
                    touch: true,
                    pointer: false,
                    keyboard: true,
                    text_input: true,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(
                    "Direction C1 fail-closed: on-device Android AccessibilityService / app_process bridge not connected (unverified on hardware)".into(),
                ),
                display_corner_radii_px: None,
            },
            Platform::HarmonyOs => DeviceDescriptor {
                id: HarmonySelfBackend::DEVICE_ID.to_string(),
                name: "HarmonyOS On-Device Self Runtime".to_string(),
                platform: Platform::HarmonyOs,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    human_preemption: true,
                    ..Default::default()
                },
                detail: Some(
                    "Direction C3 fail-closed: on-device HarmonyOS Accessibility / uitest IPC bridge not connected (unverified on hardware)".into(),
                ),
                display_corner_radii_px: None,
            },
            _ => DeviceDescriptor {
                id: IosSelfBackend::DEVICE_ID.to_string(),
                name: "iOS On-Device Self Runtime".to_string(),
                platform: Platform::Ios,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    human_preemption: true,
                    ..Default::default()
                },
                detail: Some(
                    "Direction C2 iOS boundary (fail-closed): iOS App Sandbox prohibits cross-app touch injection; requires Developer Mode localhost MIT MgoRunnerServer XCUITest bridge (non-App-Store)".into(),
                ),
                display_corner_radii_px: None,
            },
        }
    }
}

#[async_trait]
impl ControlBackend for MobileSelfBackend {
    fn name(&self) -> &'static str {
        "mobile-self"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let mut out = Vec::new();
        out.extend(self.android.discover().await);
        out.extend(self.ios.discover().await);
        out.extend(self.harmony.discover().await);
        out
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        self.route(device_id)?.start_stream(device_id).await
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        self.route(device_id)?.stop_stream(device_id).await
    }

    async fn stop_all_streams(&self) -> usize {
        self.android.stop_all_streams().await
            + self.ios.stop_all_streams().await
            + self.harmony.stop_all_streams().await
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        self.route(device_id)?.latest_rgba(device_id).await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        self.route(device_id)?.ui_tree(device_id).await
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        self.route(device_id)?
            .inject_human_input(device_id, event)
            .await
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        self.route(device_id)?
            .execute_action(device_id, action, simulate_unknown)
            .await
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        match self.route(device_id) {
            Ok(b) => b.latency_stats(device_id).await,
            Err(_) => LatencyStats::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use tokio::net::TcpListener;

    fn make_test_png(color_seed: u8) -> Vec<u8> {
        let width = 32u32;
        let height = 32u32;
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                rgba[i] = color_seed.wrapping_add((x * 4) as u8);
                rgba[i + 1] = color_seed.wrapping_add((y * 4) as u8);
                rgba[i + 2] = 180;
                rgba[i + 3] = 255;
            }
        }
        encode_rgba_to_png(&RgbaFrame {
            width,
            height,
            captured_at_ms: now_ms(),
            rgba,
        })
        .unwrap()
    }

    /// Spawns a real TCP loopback JSON-line harness mimicking the on-device Android/HarmonyOS bridge.
    async fn spawn_loopback_json_bridge(
        bridge_name: &'static str,
        human_active: Arc<AtomicBool>,
        action_count: Arc<AtomicU32>,
    ) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let human_active = Arc::clone(&human_active);
                let action_count = Arc::clone(&action_count);
                tokio::spawn(async move {
                    let (reader, mut writer) = stream.into_split();
                    let mut buf_reader = BufReader::new(reader);
                    let mut line = String::new();
                    if buf_reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: MobileBridgeRequest = match serde_json::from_str(&line) {
                        Ok(r) => r,
                        Err(_) => return,
                    };
                    let resp = match req {
                        MobileBridgeRequest::Health => MobileBridgeResponse {
                            ok: true,
                            bridge: Some(bridge_name.into()),
                            version: Some("2.0".into()),
                            width: Some(32),
                            height: Some(32),
                            human_active: Some(human_active.load(Ordering::SeqCst)),
                            ..Default::default()
                        },
                        MobileBridgeRequest::Screenshot => {
                            let seed = (action_count.load(Ordering::SeqCst) * 40) as u8;
                            let png = make_test_png(seed);
                            MobileBridgeResponse {
                                ok: true,
                                width: Some(32),
                                height: Some(32),
                                captured_at_ms: Some(now_ms()),
                                png_base64: Some(
                                    base64::engine::general_purpose::STANDARD.encode(png),
                                ),
                                ..Default::default()
                            }
                        }
                        MobileBridgeRequest::UiTree => MobileBridgeResponse {
                            ok: true,
                            nodes: Some(vec![UiNode {
                                id: "btn_confirm".into(),
                                text: "Continue".into(),
                                class_name: "android.widget.Button".into(),
                                bounds: [4, 4, 28, 28],
                                clickable: true,
                            }]),
                            ..Default::default()
                        },
                        MobileBridgeRequest::Action { .. } => {
                            if human_active.load(Ordering::SeqCst) {
                                MobileBridgeResponse {
                                    ok: false,
                                    code: Some(ErrorCode::HumanControlActive),
                                    error: Some(
                                        "on-device human touch active; AI action preempted in 0ms"
                                            .into(),
                                    ),
                                    ..Default::default()
                                }
                            } else {
                                action_count.fetch_add(1, Ordering::SeqCst);
                                MobileBridgeResponse {
                                    ok: true,
                                    detail: Some("bridge_action_ok".into()),
                                    ..Default::default()
                                }
                            }
                        }
                        MobileBridgeRequest::HumanInput { .. } => {
                            human_active.store(true, Ordering::SeqCst);
                            MobileBridgeResponse {
                                ok: true,
                                detail: Some("human_input_injected".into()),
                                ..Default::default()
                            }
                        }
                    };
                    let mut out = serde_json::to_vec(&resp).unwrap();
                    out.push(b'\n');
                    let _ = writer.write_all(&out).await;
                });
            }
        });
        addr
    }

    /// Spawns a real localhost HTTP harness matching MIT `MgoRunnerServer` (`ios-runner`).
    async fn spawn_loopback_ios_runner(action_count: Arc<AtomicU32>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let action_count = Arc::clone(&action_count);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (content_type, body): (&str, Vec<u8>) =
                        if first_line.starts_with("GET /health") {
                            (
                                "application/json",
                                serde_json::to_vec(&json!({
                                    "ok": true,
                                    "runner": "mgo-ios-xcuitest",
                                    "screen_pixels": { "width": 32, "height": 32 },
                                    "scale": 3.0
                                }))
                                .unwrap(),
                            )
                        } else if first_line.starts_with("GET /screenshot") {
                            let seed = (action_count.load(Ordering::SeqCst) * 50) as u8;
                            ("image/png", make_test_png(seed))
                        } else if first_line.starts_with("GET /tree") {
                            (
                                "application/json",
                                serde_json::to_vec(&json!({
                                    "nodes": [{
                                        "id": "ios_btn_1",
                                        "text": "Settings",
                                        "class_name": "XCUIElementTypeButton",
                                        "bounds": [2, 2, 24, 24],
                                        "clickable": true
                                    }]
                                }))
                                .unwrap(),
                            )
                        } else if first_line.starts_with("POST /tap")
                            || first_line.starts_with("POST /launch")
                            || first_line.starts_with("POST /key")
                            || first_line.starts_with("POST /text")
                            || first_line.starts_with("POST /swipe")
                        {
                            action_count.fetch_add(1, Ordering::SeqCst);
                            ("application/json", br#"{"ok":true}"#.to_vec())
                        } else {
                            ("application/json", br#"{"ok":false}"#.to_vec())
                        };
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn ios_mobile_self_is_strictly_fail_closed() {
        let d = MobileSelfBackend::descriptor_for(Platform::Ios, "node-ios");
        assert_eq!(d.target_kind, TargetKind::LocalMobile);
        assert_eq!(d.state, ConnectionState::Unavailable);
        assert!(!d.capabilities.touch);
    }

    #[test]
    fn loopback_url_validator_rejects_userinfo_bypass_and_evil_hosts() {
        // Valid loopback URLs accepted
        assert_eq!(
            validate_loopback_http_url("http://127.0.0.1:8187").unwrap(),
            "http://127.0.0.1:8187"
        );
        assert_eq!(
            validate_loopback_http_url("http://[::1]:8187/").unwrap(),
            "http://[::1]:8187"
        );
        assert_eq!(
            validate_loopback_http_url("https://localhost:8187").unwrap(),
            "https://localhost:8187"
        );

        // Userinfo injection & non-loopback hosts MUST fail closed
        for bad in [
            "http://127.0.0.1:8187@evil",
            "http://127.0.0.1@evil.example:8187",
            "http://user:pass@127.0.0.1:8187",
            "http://user@localhost:8187",
            "http://127.0.0.1.evil.example:8187",
            "http://localhost.evil.example:8187",
            "http://192.168.1.10:8187",
            "ftp://127.0.0.1:8187",
        ] {
            let err = validate_loopback_http_url(bad)
                .expect_err(&format!("must reject malicious/non-loopback URL {bad}"));
            assert_eq!(err.error_code(), ErrorCode::InvalidInput);
        }
    }

    #[tokio::test]
    async fn android_self_loopback_roundtrip_frame_tree_action_and_human_preemption() {
        let human_active = Arc::new(AtomicBool::new(false));
        let action_count = Arc::new(AtomicU32::new(0));
        let addr = spawn_loopback_json_bridge(
            "android-accessibility-app-process",
            Arc::clone(&human_active),
            Arc::clone(&action_count),
        )
        .await;

        let backend = AndroidSelfBackend::with_endpoint("node-android", addr);
        let devs = backend.discover().await;
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].id, AndroidSelfBackend::DEVICE_ID);
        assert_eq!(devs[0].state, ConnectionState::Ready);
        assert_eq!(devs[0].target_kind, TargetKind::LocalMobile);

        let before = backend
            .latest_rgba(AndroidSelfBackend::DEVICE_ID)
            .await
            .unwrap();
        assert_eq!((before.width, before.height), (32, 32));

        let tree = backend
            .ui_tree(AndroidSelfBackend::DEVICE_ID)
            .await
            .unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].id, "btn_confirm");

        // Live stream produces initial PNG frame packet
        let stream = backend
            .start_stream(AndroidSelfBackend::DEVICE_ID)
            .await
            .unwrap();
        assert!(stream.initial_config.is_some());
        backend
            .stop_stream(AndroidSelfBackend::DEVICE_ID)
            .await
            .unwrap();

        // Action succeeds and changes the rendered frame
        let res = backend
            .execute_action(
                AndroidSelfBackend::DEVICE_ID,
                &Action::Tap { x: 12, y: 12 },
                false,
            )
            .await
            .unwrap();
        assert!(!res.unknown_outcome);
        assert_eq!(action_count.load(Ordering::SeqCst), 1);
        let after = backend
            .latest_rgba(AndroidSelfBackend::DEVICE_ID)
            .await
            .unwrap();
        assert_ne!(before.rgba, after.rgba);

        // Human input triggers 0ms on-device preemption -> HUMAN_CONTROL_ACTIVE
        backend
            .inject_human_input(
                AndroidSelfBackend::DEVICE_ID,
                &HumanInputEvent::PointerDown { x: 8, y: 8 },
            )
            .await
            .unwrap();
        let err = backend
            .execute_action(
                AndroidSelfBackend::DEVICE_ID,
                &Action::Tap { x: 10, y: 10 },
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(err.error_code(), ErrorCode::HumanControlActive);

        // Invalid app_id fails closed before touching socket
        let bad = backend
            .execute_action(
                AndroidSelfBackend::DEVICE_ID,
                &Action::LaunchApp {
                    app_id: "com.evil; rm -rf /".into(),
                },
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(bad.error_code(), ErrorCode::InvalidInput);
    }

    #[tokio::test]
    async fn ios_self_localhost_xcuitest_roundtrip_and_fail_closed_when_absent() {
        // Absent runner -> strictly fail-closed
        let absent = IosSelfBackend::with_endpoint("node-ios", "http://127.0.0.1:1");
        let absent_devs = absent.discover().await;
        assert_eq!(absent_devs.len(), 1);
        assert_eq!(absent_devs[0].state, ConnectionState::Unavailable);
        assert!(!absent_devs[0].capabilities.touch);
        assert!(
            absent
                .execute_action(IosSelfBackend::DEVICE_ID, &Action::Home, false)
                .await
                .is_err()
        );

        // Non-loopback URL -> rejected fail-closed
        let remote_url = IosSelfBackend::with_endpoint("node-ios", "http://192.168.1.55:8187");
        assert_eq!(
            remote_url
                .execute_action(IosSelfBackend::DEVICE_ID, &Action::Home, false)
                .await
                .unwrap_err()
                .error_code(),
            ErrorCode::InvalidInput
        );

        // Active localhost MgoRunnerServer -> full observe/tree/action roundtrip
        let action_count = Arc::new(AtomicU32::new(0));
        let url = spawn_loopback_ios_runner(Arc::clone(&action_count)).await;
        let ios = IosSelfBackend::with_endpoint("node-ios", url);
        let devs = ios.discover().await;
        assert_eq!(devs[0].state, ConnectionState::Ready);
        let frame = ios.latest_rgba(IosSelfBackend::DEVICE_ID).await.unwrap();
        assert_eq!((frame.width, frame.height), (32, 32));
        let tree = ios.ui_tree(IosSelfBackend::DEVICE_ID).await.unwrap();
        assert_eq!(tree[0].id, "ios_btn_1");
        let act = ios
            .execute_action(
                IosSelfBackend::DEVICE_ID,
                &Action::LaunchApp {
                    app_id: "com.apple.Preferences".into(),
                },
                false,
            )
            .await
            .unwrap();
        assert!(!act.unknown_outcome);
        assert_eq!(action_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn harmony_self_loopback_and_fail_closed_when_absent() {
        // Absent bridge -> strictly fail-closed
        let absent = HarmonySelfBackend::with_endpoint(
            "node-harmony",
            SocketAddr::from(([127, 0, 0, 1], 1)),
        );
        let devs = absent.discover().await;
        assert_eq!(devs[0].state, ConnectionState::Unavailable);
        assert!(
            absent
                .execute_action(HarmonySelfBackend::DEVICE_ID, &Action::Back, false)
                .await
                .is_err()
        );

        // Active loopback bridge -> full roundtrip via unified MobileSelfBackend router
        let human_active = Arc::new(AtomicBool::new(false));
        let action_count = Arc::new(AtomicU32::new(0));
        let addr = spawn_loopback_json_bridge(
            "harmony-accessibility-uitest",
            Arc::clone(&human_active),
            Arc::clone(&action_count),
        )
        .await;
        let unified = MobileSelfBackend::with_endpoints("node-harmony", None, None, Some(addr));
        let devs = unified.discover().await;
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].id, HarmonySelfBackend::DEVICE_ID);
        assert_eq!(devs[0].state, ConnectionState::Ready);
        let res = unified
            .execute_action(
                HarmonySelfBackend::DEVICE_ID,
                &Action::Tap { x: 16, y: 16 },
                false,
            )
            .await
            .unwrap();
        assert!(!res.unknown_outcome);
        assert_eq!(action_count.load(Ordering::SeqCst), 1);
    }
}
