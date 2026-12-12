//! Async multi-device `mgo-daemon` REST + WebSocket mirror client.
//!
//! Automatically discovers connected devices (`GET /api/v2/devices`), opens independent
//! sessions (`POST /api/v2/sessions`), runs concurrent Mirror WebSockets with bounded
//! exponential backoff (`500ms -> 1s -> 2s -> 5s`), decodes frames off the UI thread,
//! forwards 0ms human preemption pointer/key events over each device's WS, and cleanly
//! tears down sessions (`DELETE /api/v2/sessions/{id}`) on device removal or window exit.

use crate::decoder::{DecodedFrame, DecoderBackendKind, FrameDecoder};
use crate::telemetry::{
    DecodeTelemetrySnapshot, DecodeTelemetryTracker, format_verbose_telemetry_line,
};
use futures_util::{SinkExt, StreamExt};
use mgo_core::{
    ApprovalToken, ConnectionState, ControlOwner, DeviceDescriptor, HumanInputEvent, LatencyStats,
    LatencyTracker, PendingApproval, SessionView, TargetKind, now_ms,
};
use mgo_daemon::DevicesResponse;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Duration, sleep};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tracing::{debug, warn};
use uuid::Uuid;

const RECONNECT_BACKOFF_MS: [u64; 4] = [500, 1_000, 2_000, 5_000];
/// Default low-cadence polling interval for pending high-risk approvals on active sessions.
pub const DEFAULT_APPROVAL_POLL_INTERVAL: Duration = Duration::from_secs(1);
const APPROVAL_HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const VERBOSE_TELEMETRY_LOG_INTERVAL: Duration = Duration::from_secs(2);
/// Transient display duration (4s) for per-window daemon `input_error` notices.
pub const INPUT_ERROR_TTL_MS: u64 = 4_000;
/// Grace window (ms) so an `input_error` paired with its same-click `state` update is never
/// immediately cleared, while a subsequent successful input clears the notice automatically.
const INPUT_ERROR_CLEAR_GRACE_MS: u64 = 150;
/// Maximum queued H.264 frames before dropping stale deltas and waiting for the next IDR keyframe.
const MAX_H264_QUEUE_LEN: usize = 8;
/// Maximum queued independent PNG frames before replacing older queued PNGs with the latest frame.
/// Combined with `pop_with_lookahead()`, superseded PNGs in short bursts are skipped in <1µs
/// (zero backlog latency) while tolerating multi-device startup bursts on busy CI VMs with 0 drops.
const MAX_PNG_QUEUE_LEN: usize = 8;

/// Returns `true` while a [`PendingApproval`] has not yet passed its `expires_at_ms` deadline.
pub fn is_pending_approval_active(pending: &PendingApproval, now: u64) -> bool {
    pending.expires_at_ms > now
}

/// Transient per-device input injection error surfaced by `mgo-daemon` over mirror WS
/// (`{"type":"input_error","code":...,"message":...,"hint":...}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputErrorNotice {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub received_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Returns `true` while an [`InputErrorNotice`] has not yet passed its `expires_at_ms` deadline.
pub fn is_input_error_active(err: &InputErrorNotice, now: u64) -> bool {
    err.expires_at_ms > now
}

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Debug, Clone)]
pub struct TileSnapshot {
    pub descriptor: DeviceDescriptor,
    pub session_id: Option<Uuid>,
    pub owner: ControlOwner,
    pub fence_epoch: u64,
    pub reconnecting: bool,
    pub latest_frame: Option<Arc<DecodedFrame>>,
    pub frame_generation: u64,
    pub frames_decoded: u64,
    pub last_backend: Option<DecoderBackendKind>,
    pub latency: LatencyStats,
    pub telemetry: DecodeTelemetrySnapshot,
    pub pending_approval: Option<PendingApproval>,
    pub last_input_error: Option<InputErrorNotice>,
}

impl TileSnapshot {
    pub fn is_desktop(&self) -> bool {
        self.descriptor.target_kind == TargetKind::LocalDesktop
    }
}

/// Outbound human input message sent over a device's mirror WebSocket (0ms preemption).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WsClientMessage {
    PointerDown { x: i32, y: i32 },
    PointerMove { x: i32, y: i32 },
    PointerUp { x: i32, y: i32 },
    KeyPress { key: String },
    Text { text: String },
}

impl From<HumanInputEvent> for WsClientMessage {
    fn from(ev: HumanInputEvent) -> Self {
        match ev {
            HumanInputEvent::PointerDown { x, y } => Self::PointerDown { x, y },
            HumanInputEvent::PointerMove { x, y } => Self::PointerMove { x, y },
            HumanInputEvent::PointerUp { x, y } => Self::PointerUp { x, y },
            HumanInputEvent::KeyPress { key } => Self::KeyPress { key },
        }
    }
}

struct TileEntry {
    descriptor: DeviceDescriptor,
    session_id: Option<Uuid>,
    owner: ControlOwner,
    fence_epoch: u64,
    reconnecting: bool,
    latest_frame: Option<Arc<DecodedFrame>>,
    frame_generation: u64,
    frames_decoded: u64,
    last_backend: Option<DecoderBackendKind>,
    latency_ms: LatencyTracker,
    telemetry: DecodeTelemetryTracker,
    input_tx: Option<mpsc::UnboundedSender<WsClientMessage>>,
    pending_approval: Option<PendingApproval>,
    last_input_error: Option<InputErrorNotice>,
}

impl TileEntry {
    fn new(descriptor: DeviceDescriptor) -> Self {
        Self {
            descriptor,
            session_id: None,
            owner: ControlOwner::Idle,
            fence_epoch: 0,
            reconnecting: false,
            latest_frame: None,
            frame_generation: 0,
            frames_decoded: 0,
            last_backend: None,
            latency_ms: LatencyTracker::new(256),
            telemetry: DecodeTelemetryTracker::new(),
            input_tx: None,
            pending_approval: None,
            last_input_error: None,
        }
    }

    fn snapshot_at(&self, now: u64) -> TileSnapshot {
        TileSnapshot {
            descriptor: self.descriptor.clone(),
            session_id: self.session_id,
            owner: self.owner.clone(),
            fence_epoch: self.fence_epoch,
            reconnecting: self.reconnecting,
            latest_frame: self.latest_frame.clone(),
            frame_generation: self.frame_generation,
            frames_decoded: self.frames_decoded,
            last_backend: self.last_backend,
            latency: self.latency_ms.stats(),
            telemetry: self.telemetry.snapshot(),
            pending_approval: self
                .pending_approval
                .as_ref()
                .filter(|p| is_pending_approval_active(p, now))
                .cloned(),
            last_input_error: self
                .last_input_error
                .as_ref()
                .filter(|e| is_input_error_active(e, now))
                .cloned(),
        }
    }
}

#[derive(Default)]
pub struct TileStore {
    tiles: BTreeMap<String, TileEntry>,
    user_dismissed_devices: HashSet<String>,
    daemon_connected: bool,
}

impl TileStore {
    pub fn snapshots(&self) -> Vec<TileSnapshot> {
        let now = now_ms();
        self.tiles
            .iter()
            .filter(|(id, _)| !self.user_dismissed_devices.contains(id.as_str()))
            .map(|(_, t)| t.snapshot_at(now))
            .collect()
    }

    /// Returns a targeted snapshot for a single device without cloning all other connected devices.
    pub fn snapshot_for(&self, device_id: &str, now: u64) -> Option<TileSnapshot> {
        if self.user_dismissed_devices.contains(device_id) {
            return None;
        }
        self.tiles.get(device_id).map(|t| t.snapshot_at(now))
    }

    pub fn is_user_dismissed(&self, device_id: &str) -> bool {
        self.user_dismissed_devices.contains(device_id)
    }

    /// Removes any pending approvals whose `expires_at_ms <= now`.
    /// Returns `true` if at least one stale pending approval was cleared.
    pub fn prune_expired_approvals(&mut self, now: u64) -> bool {
        let mut changed = false;
        for tile in self.tiles.values_mut() {
            if let Some(ref p) = tile.pending_approval
                && !is_pending_approval_active(p, now)
            {
                tile.pending_approval = None;
                changed = true;
            }
        }
        changed
    }

    /// Removes any transient input error notices whose `expires_at_ms <= now`.
    /// Returns `true` if at least one expired error notice was cleared.
    pub fn prune_expired_input_errors(&mut self, now: u64) -> bool {
        let mut changed = false;
        for tile in self.tiles.values_mut() {
            if let Some(ref err) = tile.last_input_error
                && !is_input_error_active(err, now)
            {
                tile.last_input_error = None;
                changed = true;
            }
        }
        changed
    }

    pub fn set_input_error(&mut self, device_id: &str, error: Option<InputErrorNotice>) -> bool {
        let Some(tile) = self.tiles.get_mut(device_id) else {
            return false;
        };
        if tile.last_input_error != error {
            tile.last_input_error = error;
            return true;
        }
        false
    }

    pub fn set_pending_approval(
        &mut self,
        device_id: &str,
        pending: Option<PendingApproval>,
    ) -> bool {
        let Some(tile) = self.tiles.get_mut(device_id) else {
            return false;
        };
        if tile.pending_approval != pending {
            tile.pending_approval = pending;
            return true;
        }
        false
    }

    pub fn daemon_connected(&self) -> bool {
        self.daemon_connected
    }

    pub fn send_input(&self, device_id: &str, event: HumanInputEvent) -> bool {
        self.send_ws_message(device_id, event.into())
    }

    pub fn send_ws_message(&self, device_id: &str, msg: WsClientMessage) -> bool {
        self.tiles
            .get(device_id)
            .and_then(|t| t.input_tx.as_ref())
            .is_some_and(|tx| tx.send(msg).is_ok())
    }

    pub fn session_id_for(&self, device_id: &str) -> Option<Uuid> {
        self.tiles.get(device_id).and_then(|t| t.session_id)
    }

    pub fn all_session_ids(&self) -> Vec<Uuid> {
        self.tiles.values().filter_map(|t| t.session_id).collect()
    }

    #[cfg(test)]
    pub(crate) fn insert_test_tile(
        &mut self,
        descriptor: DeviceDescriptor,
        input_tx: Option<mpsc::UnboundedSender<WsClientMessage>>,
    ) {
        let id = descriptor.id.clone();
        let mut entry = TileEntry::new(descriptor);
        entry.input_tx = input_tx;
        self.tiles.insert(id, entry);
    }
}

enum ClientCommand {
    Takeover {
        device_id: String,
        reason: String,
    },
    Release {
        device_id: String,
    },
    Dismiss {
        device_id: String,
    },
    ApprovePending {
        device_id: String,
        approval_id: Uuid,
        reply: Option<oneshot::Sender<Result<ApprovalToken, String>>>,
    },
    DismissPending {
        device_id: String,
        approval_id: Uuid,
        reply: Option<oneshot::Sender<bool>>,
    },
    Shutdown {
        done: oneshot::Sender<usize>,
    },
}

#[derive(Clone)]
pub struct DaemonClientHandle {
    pub base_url: String,
    pub store: Arc<Mutex<TileStore>>,
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
    wake: WakeCallback,
}

pub fn should_mirror_device(dev: &DeviceDescriptor, include_local_desktop: bool) -> bool {
    if dev.state != ConnectionState::Ready {
        return false;
    }
    match dev.target_kind {
        TargetKind::LocalDesktop => include_local_desktop,
        TargetKind::AttachedPhone | TargetKind::LocalMobile | TargetKind::PairedRemote => true,
    }
}

impl DaemonClientHandle {
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        base_url: String,
        poll_interval: Duration,
        wake: WakeCallback,
    ) -> Self {
        Self::spawn_with_options(rt, base_url, poll_interval, false, wake)
    }

    pub fn spawn_with_options(
        rt: &tokio::runtime::Handle,
        base_url: String,
        poll_interval: Duration,
        include_local_desktop: bool,
        wake: WakeCallback,
    ) -> Self {
        Self::spawn_with_approval_poll_interval(
            rt,
            base_url,
            poll_interval,
            DEFAULT_APPROVAL_POLL_INTERVAL,
            include_local_desktop,
            wake,
        )
    }

    pub fn spawn_with_approval_poll_interval(
        rt: &tokio::runtime::Handle,
        base_url: String,
        poll_interval: Duration,
        approval_poll_interval: Duration,
        include_local_desktop: bool,
        wake: WakeCallback,
    ) -> Self {
        Self::spawn_with_telemetry_options(
            rt,
            base_url,
            poll_interval,
            approval_poll_interval,
            include_local_desktop,
            false,
            wake,
        )
    }

    pub fn spawn_with_telemetry_options(
        rt: &tokio::runtime::Handle,
        base_url: String,
        poll_interval: Duration,
        approval_poll_interval: Duration,
        include_local_desktop: bool,
        verbose_telemetry: bool,
        wake: WakeCallback,
    ) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let store = Arc::new(Mutex::new(TileStore::default()));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

        let orchestrator_url = base_url.clone();
        let orchestrator_store = Arc::clone(&store);
        rt.spawn(run_orchestrator(
            orchestrator_url,
            orchestrator_store,
            cmd_rx,
            poll_interval,
            approval_poll_interval,
            include_local_desktop,
            verbose_telemetry,
            Arc::clone(&wake),
        ));

        Self {
            base_url,
            store,
            cmd_tx,
            wake,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(wake: WakeCallback) -> Self {
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        Self {
            base_url: "http://127.0.0.1:0".to_string(),
            store: Arc::new(Mutex::new(TileStore::default())),
            cmd_tx,
            wake,
        }
    }

    pub fn snapshots(&self) -> Vec<TileSnapshot> {
        self.store.lock().expect("tile store lock").snapshots()
    }

    /// Fetches a single device's snapshot without cloning unrelated devices (fast path for
    /// per-window `RedrawRequested` and pointer-button handlers).
    pub fn snapshot_for(&self, device_id: &str, now: u64) -> Option<TileSnapshot> {
        self.store
            .lock()
            .expect("tile store lock")
            .snapshot_for(device_id, now)
    }

    pub fn prune_expired_approvals(&self, now: u64) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .prune_expired_approvals(now)
    }

    pub fn prune_expired_input_errors(&self, now: u64) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .prune_expired_input_errors(now)
    }

    /// Records a local transient input-delivery error (e.g. click/key/paste attempted while stream
    /// WS is still reconnecting, or empty/unavailable host clipboard) and immediately wakes the UI
    /// event loop so the user receives crisp visual toast feedback.
    pub fn record_local_input_error(
        &self,
        device_id: &str,
        code: impl Into<String>,
        message: impl Into<String>,
        hint: Option<String>,
    ) {
        let now = now_ms();
        let notice = InputErrorNotice {
            code: code.into(),
            message: message.into(),
            hint,
            received_at_ms: now,
            expires_at_ms: now.saturating_add(INPUT_ERROR_TTL_MS),
        };
        let changed = self
            .store
            .lock()
            .expect("tile store lock")
            .set_input_error(device_id, Some(notice));
        if changed {
            (self.wake)();
        }
    }

    pub fn daemon_connected(&self) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .daemon_connected()
    }

    /// Sends a human pointer/key event directly over that device's WebSocket (0ms preemption).
    pub fn send_input(&self, device_id: &str, event: HumanInputEvent) -> bool {
        self.send_ws_message(device_id, event.into())
    }

    /// Sends bounded UTF-8 text or clipboard paste directly over that device's WebSocket (0ms preemption).
    pub fn send_text(&self, device_id: &str, text: impl Into<String>) -> bool {
        let text = text.into();
        if text.is_empty() {
            return false;
        }
        self.send_ws_message(device_id, WsClientMessage::Text { text })
    }

    /// Sends a typed [`WsClientMessage`] over that device's mirror WebSocket.
    pub fn send_ws_message(&self, device_id: &str, msg: WsClientMessage) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .send_ws_message(device_id, msg)
    }

    pub fn takeover(&self, device_id: impl Into<String>, reason: impl Into<String>) {
        let _ = self.cmd_tx.send(ClientCommand::Takeover {
            device_id: device_id.into(),
            reason: reason.into(),
        });
    }

    pub fn release(&self, device_id: impl Into<String>) {
        let _ = self.cmd_tx.send(ClientCommand::Release {
            device_id: device_id.into(),
        });
    }

    /// Closes ONLY the specified device's mirror stream and daemon session without affecting other
    /// windows, and immediately suppresses hotplug reopening until physically unplugged & replugged.
    pub fn dismiss_device(&self, device_id: impl Into<String>) {
        let device_id = device_id.into();
        {
            let mut guard = self.store.lock().expect("tile store lock");
            guard.user_dismissed_devices.insert(device_id.clone());
        }
        let _ = self.cmd_tx.send(ClientCommand::Dismiss { device_id });
    }

    /// Approves a pending high-risk action for `device_id` via `POST /api/v2/sessions/{id}/human/approve`.
    pub fn approve_pending(&self, device_id: impl Into<String>, approval_id: Uuid) {
        let _ = self.cmd_tx.send(ClientCommand::ApprovePending {
            device_id: device_id.into(),
            approval_id,
            reply: None,
        });
    }

    /// Async variant of [`approve_pending`] returning the daemon-signed [`ApprovalToken`].
    pub async fn approve_pending_async(
        &self,
        device_id: &str,
        approval_id: Uuid,
    ) -> Result<ApprovalToken, String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(ClientCommand::ApprovePending {
                device_id: device_id.to_string(),
                approval_id,
                reply: Some(tx),
            })
            .map_err(|_| "desktop client orchestrator shut down".to_string())?;
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .map_err(|_| "approve_pending timed out".to_string())?
            .map_err(|_| "approve_pending channel closed".to_string())?
    }

    /// Dismisses a pending high-risk action locally (instant UI clear) and best-effort on daemon.
    pub fn dismiss_pending(&self, device_id: impl Into<String>, approval_id: Uuid) {
        let device_id = device_id.into();
        {
            let mut guard = self.store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(&device_id)
                && tile
                    .pending_approval
                    .as_ref()
                    .is_some_and(|p| p.pending_id == approval_id)
            {
                tile.pending_approval = None;
            }
        }
        let _ = self.cmd_tx.send(ClientCommand::DismissPending {
            device_id,
            approval_id,
            reply: None,
        });
    }

    /// Async variant of [`dismiss_pending`] that waits for best-effort daemon dismissal.
    pub async fn dismiss_pending_async(&self, device_id: &str, approval_id: Uuid) -> bool {
        {
            let mut guard = self.store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(device_id)
                && tile
                    .pending_approval
                    .as_ref()
                    .is_some_and(|p| p.pending_id == approval_id)
            {
                tile.pending_approval = None;
            }
        }
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(ClientCommand::DismissPending {
                device_id: device_id.to_string(),
                approval_id,
                reply: Some(tx),
            })
            .is_err()
        {
            return false;
        }
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false)
    }

    /// Stops all device streams and sends `DELETE /api/v2/sessions/{id}` for every active session.
    pub async fn shutdown_async(&self) -> usize {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(ClientCommand::Shutdown { done: tx })
            .is_err()
        {
            return 0;
        }
        tokio::time::timeout(Duration::from_secs(3), rx)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(0)
    }

    pub fn shutdown_blocking(&self, rt: &tokio::runtime::Handle) -> usize {
        rt.block_on(self.shutdown_async())
    }
}

struct WorkerHandle {
    cancel_tx: watch::Sender<bool>,
    join: tokio::task::JoinHandle<()>,
}

#[allow(clippy::too_many_arguments)]
async fn run_orchestrator(
    base_url: String,
    store: Arc<Mutex<TileStore>>,
    mut cmd_rx: mpsc::UnboundedReceiver<ClientCommand>,
    poll_interval: Duration,
    approval_poll_interval: Duration,
    include_local_desktop: bool,
    verbose_telemetry: bool,
    wake: WakeCallback,
) {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("reqwest client");

    let mut workers: HashMap<String, WorkerHandle> = HashMap::new();
    let mut dismissed_devices: HashSet<String> = HashSet::new();
    let mut ticker = tokio::time::interval(poll_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                poll_devices(
                    &http,
                    &base_url,
                    &store,
                    &mut workers,
                    &mut dismissed_devices,
                    approval_poll_interval,
                    include_local_desktop,
                    verbose_telemetry,
                    &wake,
                )
                .await;
            }
            cmd = cmd_rx.recv() => match cmd {
                Some(ClientCommand::Takeover { device_id, reason }) => {
                    handle_takeover(&http, &base_url, &store, &device_id, &reason, &wake).await;
                }
                Some(ClientCommand::Release { device_id }) => {
                    handle_release(&http, &base_url, &store, &device_id, &wake).await;
                }
                Some(ClientCommand::Dismiss { device_id }) => {
                    dismissed_devices.insert(device_id.clone());
                    teardown_single_device(&http, &base_url, &store, &mut workers, &device_id).await;
                    wake();
                }
                Some(ClientCommand::ApprovePending { device_id, approval_id, reply }) => {
                    let res = handle_approve_pending(
                        &http,
                        &base_url,
                        &store,
                        &device_id,
                        approval_id,
                        &wake,
                    )
                    .await;
                    if let Some(tx) = reply {
                        let _ = tx.send(res);
                    }
                }
                Some(ClientCommand::DismissPending { device_id, approval_id, reply }) => {
                    let ok = handle_dismiss_pending(
                        &http,
                        &base_url,
                        &store,
                        &device_id,
                        approval_id,
                        &wake,
                    )
                    .await;
                    if let Some(tx) = reply {
                        let _ = tx.send(ok);
                    }
                }
                Some(ClientCommand::Shutdown { done }) => {
                    let cleaned = shutdown_all(&http, &base_url, &store, &mut workers).await;
                    let _ = done.send(cleaned);
                    break;
                }
                None => {
                    let _ = shutdown_all(&http, &base_url, &store, &mut workers).await;
                    break;
                }
            }
        }
    }
}

async fn teardown_single_device(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    workers: &mut HashMap<String, WorkerHandle>,
    device_id: &str,
) {
    if let Some(mut handle) = workers.remove(device_id) {
        let _ = handle.cancel_tx.send(true);
        if tokio::time::timeout(Duration::from_millis(500), &mut handle.join)
            .await
            .is_err()
        {
            handle.join.abort();
        }
    }
    let sid = {
        let mut guard = store.lock().expect("tile store lock");
        guard.tiles.remove(device_id).and_then(|t| t.session_id)
    };
    if let Some(session_id) = sid {
        delete_session_best_effort(http, base_url, session_id).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn poll_devices(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    workers: &mut HashMap<String, WorkerHandle>,
    dismissed_devices: &mut HashSet<String>,
    approval_poll_interval: Duration,
    include_local_desktop: bool,
    verbose_telemetry: bool,
    wake: &WakeCallback,
) {
    let resp = match http.get(format!("{base_url}/api/v2/devices")).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => {
            let changed = {
                let mut guard = store.lock().expect("tile store lock");
                let prev = guard.daemon_connected;
                guard.daemon_connected = false;
                prev
            };
            if changed {
                wake();
            }
            return;
        }
    };

    let Ok(payload) = resp.json::<DevicesResponse>().await else {
        return;
    };

    let all_ready: Vec<DeviceDescriptor> = payload
        .devices
        .into_iter()
        .filter(|d| should_mirror_device(d, include_local_desktop))
        .collect();
    let all_ready_ids: HashSet<String> = all_ready.iter().map(|d| d.id.clone()).collect();
    // Synchronize UI-initiated dismissals with orchestrator state, and forget any dismissed device
    // that was physically unplugged so replugging it later opens a fresh mirror window!
    {
        let mut guard = store.lock().expect("tile store lock");
        for id in &guard.user_dismissed_devices {
            dismissed_devices.insert(id.clone());
        }
        dismissed_devices.retain(|id| all_ready_ids.contains(id));
        guard
            .user_dismissed_devices
            .retain(|id| all_ready_ids.contains(id));
    }

    let ready_devices: Vec<DeviceDescriptor> = all_ready
        .into_iter()
        .filter(|d| !dismissed_devices.contains(&d.id))
        .collect();
    let live_ids: HashSet<String> = ready_devices.iter().map(|d| d.id.clone()).collect();

    let mut dirty = false;
    {
        let mut guard = store.lock().expect("tile store lock");
        if !guard.daemon_connected {
            guard.daemon_connected = true;
            dirty = true;
        }
        for dev in &ready_devices {
            if let Some(entry) = guard.tiles.get_mut(&dev.id) {
                if entry.descriptor != *dev {
                    entry.descriptor = dev.clone();
                    dirty = true;
                }
            } else {
                guard
                    .tiles
                    .insert(dev.id.clone(), TileEntry::new(dev.clone()));
                dirty = true;
            }
        }
    }

    // Spawn workers for newly connected devices.
    for dev in ready_devices {
        if let std::collections::hash_map::Entry::Vacant(slot) = workers.entry(dev.id.clone()) {
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let join = tokio::spawn(run_device_worker(
                http.clone(),
                base_url.to_string(),
                dev.id,
                Arc::clone(store),
                cancel_rx,
                approval_poll_interval,
                verbose_telemetry,
                Arc::clone(wake),
            ));
            slot.insert(WorkerHandle { cancel_tx, join });
            dirty = true;
        }
    }

    // Tear down workers and sessions for unplugged devices, and prune any stale tiles whose
    // worker already exited so offline phones can never block a newly hot-plugged phone.
    let mut removed_ids: Vec<String> = workers
        .keys()
        .filter(|id| !live_ids.contains(*id))
        .cloned()
        .collect();
    {
        let guard = store.lock().expect("tile store lock");
        for id in guard.tiles.keys() {
            if !live_ids.contains(id) && !removed_ids.contains(id) {
                removed_ids.push(id.clone());
            }
        }
    }

    for id in removed_ids {
        teardown_single_device(http, base_url, store, workers, &id).await;
        dirty = true;
    }

    if dirty {
        wake();
    }
}

async fn handle_takeover(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    reason: &str,
    wake: &WakeCallback,
) {
    let Some(sid) = store
        .lock()
        .expect("tile store lock")
        .session_id_for(device_id)
    else {
        return;
    };
    if let Ok(resp) = http
        .post(format!("{base_url}/api/v2/sessions/{sid}/human/takeover"))
        .json(&json!({ "reason": reason }))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(view) = resp.json::<SessionView>().await
    {
        if let Some(tile) = store
            .lock()
            .expect("tile store lock")
            .tiles
            .get_mut(device_id)
        {
            tile.owner = view.owner;
            tile.fence_epoch = view.fence_epoch;
        }
        wake();
    }
}

async fn handle_release(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    wake: &WakeCallback,
) {
    let Some(sid) = store
        .lock()
        .expect("tile store lock")
        .session_id_for(device_id)
    else {
        return;
    };
    if let Ok(resp) = http
        .post(format!("{base_url}/api/v2/sessions/{sid}/human/release"))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(view) = resp.json::<SessionView>().await
    {
        if let Some(tile) = store
            .lock()
            .expect("tile store lock")
            .tiles
            .get_mut(device_id)
        {
            tile.owner = view.owner;
            tile.fence_epoch = view.fence_epoch;
        }
        wake();
    }
}

async fn handle_approve_pending(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    approval_id: Uuid,
    wake: &WakeCallback,
) -> Result<ApprovalToken, String> {
    let now = now_ms();
    let target_session_id = {
        let guard = store.lock().expect("tile store lock");
        guard.tiles.get(device_id).and_then(|t| {
            t.pending_approval
                .as_ref()
                .filter(|p| {
                    p.pending_id == approval_id
                        && p.device_id == device_id
                        && is_pending_approval_active(p, now)
                })
                .map(|p| p.session_id)
        })
    }
    .ok_or_else(|| {
        format!("no active matching pending approval {approval_id} for device {device_id}")
    })?;

    let resp = http
        .post(format!(
            "{base_url}/api/v2/sessions/{target_session_id}/human/approve"
        ))
        .timeout(APPROVAL_HTTP_TIMEOUT)
        .json(&json!({
            "pending_id": approval_id,
            "approver": "mgo-desktop",
        }))
        .send()
        .await
        .map_err(|e| format!("approve HTTP request failed: {e}"))?;

    let status = resp.status();
    if status.is_success() {
        let token = resp
            .json::<ApprovalToken>()
            .await
            .map_err(|e| format!("invalid approval token response: {e}"))?;
        {
            let mut guard = store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(device_id)
                && tile
                    .pending_approval
                    .as_ref()
                    .is_some_and(|p| p.pending_id == approval_id)
            {
                tile.pending_approval = None;
            }
        }
        wake();
        return Ok(token);
    }

    if status == reqwest::StatusCode::NOT_FOUND {
        let mut guard = store.lock().expect("tile store lock");
        if let Some(tile) = guard.tiles.get_mut(device_id)
            && tile
                .pending_approval
                .as_ref()
                .is_some_and(|p| p.pending_id == approval_id)
        {
            tile.pending_approval = None;
        }
        drop(guard);
        wake();
    }

    Err(format!("daemon rejected human/approve with HTTP {status}"))
}

async fn handle_dismiss_pending(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    approval_id: Uuid,
    wake: &WakeCallback,
) -> bool {
    {
        let mut guard = store.lock().expect("tile store lock");
        if let Some(tile) = guard.tiles.get_mut(device_id)
            && tile
                .pending_approval
                .as_ref()
                .is_some_and(|p| p.pending_id == approval_id)
        {
            tile.pending_approval = None;
        }
    }
    wake();

    http.delete(format!("{base_url}/api/v2/approvals/pending/{approval_id}"))
        .timeout(APPROVAL_HTTP_TIMEOUT)
        .send()
        .await
        .is_ok_and(|r| r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND)
}

/// Polls the explicit local loopback human-UI pending-approval endpoint scoped to `device_id`
/// (`GET /api/v2/approvals/pending?device_id=<url_encoded_device_id>`).
///
/// Strictly verifies `p.device_id == device_id` and `is_pending_approval_active(p, now)` before
/// surfacing any entry on the tile (no ambiguous 404 fallback across endpoints).
async fn fetch_device_pending_approval(
    http: &reqwest::Client,
    base_url: &str,
    device_id: &str,
) -> Result<Option<PendingApproval>, ()> {
    let resp = http
        .get(format!("{base_url}/api/v2/approvals/pending"))
        .query(&[("device_id", device_id)])
        .timeout(APPROVAL_HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|_| ())?;

    if !resp.status().is_success() {
        return Err(());
    }

    let list: Vec<PendingApproval> = resp.json().await.map_err(|_| ())?;
    let now = now_ms();
    Ok(list
        .into_iter()
        .find(|p| p.device_id == device_id && is_pending_approval_active(p, now)))
}

async fn run_device_approval_poller(
    http: reqwest::Client,
    base_url: String,
    device_id: String,
    store: Arc<Mutex<TileStore>>,
    mut stop_rx: watch::Receiver<bool>,
    poll_interval: Duration,
    wake: WakeCallback,
) {
    let mut ticker = tokio::time::interval(poll_interval.max(Duration::from_millis(25)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;
            _ = wait_for_cancel(&mut stop_rx) => break,
            _ = ticker.tick() => {
                let fetched = tokio::select! {
                    biased;
                    _ = wait_for_cancel(&mut stop_rx) => break,
                    res = fetch_device_pending_approval(&http, &base_url, &device_id) => res,
                };
                let changed = match fetched {
                    Ok(pending) => store
                        .lock()
                        .expect("tile store lock")
                        .set_pending_approval(&device_id, pending),
                    Err(()) => store
                        .lock()
                        .expect("tile store lock")
                        .prune_expired_approvals(now_ms()),
                };
                if changed {
                    wake();
                }
            }
        }
    }
}

async fn shutdown_all(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    workers: &mut HashMap<String, WorkerHandle>,
) -> usize {
    for handle in workers.values() {
        let _ = handle.cancel_tx.send(true);
    }
    for (_, mut handle) in workers.drain() {
        if tokio::time::timeout(Duration::from_millis(500), &mut handle.join)
            .await
            .is_err()
        {
            handle.join.abort();
        }
    }
    let session_ids = store.lock().expect("tile store lock").all_session_ids();
    let count = session_ids.len();
    for sid in session_ids {
        delete_session_best_effort(http, base_url, sid).await;
    }
    store.lock().expect("tile store lock").tiles.clear();
    count
}

async fn delete_session_best_effort(http: &reqwest::Client, base_url: &str, session_id: Uuid) {
    let _ = http
        .delete(format!("{base_url}/api/v2/sessions/{session_id}"))
        .send()
        .await;
}

#[derive(Debug, Deserialize)]
struct WsControlMessage {
    #[serde(rename = "type")]
    msg_type: String,
    #[serde(default)]
    owner: Option<ControlOwner>,
    #[serde(default)]
    fence_epoch: Option<u64>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    hint: Option<String>,
}

/// Parses an inbound mirror WebSocket JSON text frame and applies state / `input_error` updates
/// to `tile`. Returns `true` iff any UI-visible state changed (so identical heartbeat/state
/// updates never wake the winit event loop unnecessarily).
fn apply_ws_text_message(
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    txt: &str,
    now: u64,
) -> bool {
    let Ok(msg) = serde_json::from_str::<WsControlMessage>(txt) else {
        return false;
    };

    match msg.msg_type.as_str() {
        "init" | "state" => {
            let mut guard = store.lock().expect("tile store lock");
            let Some(tile) = guard.tiles.get_mut(device_id) else {
                return false;
            };
            let mut changed = false;
            if let Some(owner) = msg.owner {
                // If a subsequent human input succeeded after the grace window, auto-clear any
                // previous transient input error indicator immediately.
                if matches!(owner, ControlOwner::Human { .. })
                    && tile.last_input_error.as_ref().is_some_and(|err| {
                        now.saturating_sub(err.received_at_ms) >= INPUT_ERROR_CLEAR_GRACE_MS
                    })
                {
                    tile.last_input_error = None;
                    changed = true;
                }
                if tile.owner != owner {
                    tile.owner = owner;
                    changed = true;
                }
            }
            if let Some(epoch) = msg.fence_epoch
                && tile.fence_epoch != epoch
            {
                tile.fence_epoch = epoch;
                changed = true;
            }
            changed
        }
        "input_error" => {
            let code = msg
                .code
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "INPUT_ERROR".to_string());
            let message = msg
                .message
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Device input injection failed".to_string());
            let hint = msg.hint.filter(|s| !s.trim().is_empty());
            warn!(
                device = %device_id,
                code = %code,
                message = %message,
                hint = ?hint,
                "daemon reported input injection error"
            );
            let notice = InputErrorNotice {
                code,
                message,
                hint,
                received_at_ms: now,
                expires_at_ms: now.saturating_add(INPUT_ERROR_TTL_MS),
            };
            store
                .lock()
                .expect("tile store lock")
                .set_input_error(device_id, Some(notice))
        }
        _ => false,
    }
}

#[derive(Default)]
struct FrameQueueInner {
    queue: VecDeque<Vec<u8>>,
    awaiting_keyframe: bool,
    closed: bool,
}

/// Bounded zero-backlog coalescing queue between the async WS reader and the off-main-thread
/// H.264/PNG decode worker.
///
/// Latency invariants:
/// - `kind == 1` (H.264 SPS/PPS config) is NEVER dropped.
/// - `kind == 2` (H.264 IDR keyframe) immediately evicts any obsolete queued pre-IDR frames
///   (while preserving any queued SPS/PPS config) and clears `awaiting_keyframe`.
/// - `kind == 3` (H.264 delta P-frame) drops queued deltas and waits for the next IDR if the
///   backlog reaches `MAX_H264_QUEUE_LEN`, preventing unbounded latency accumulation.
/// - `kind == 4` (independent PNG) keeps at most `MAX_PNG_QUEUE_LEN` frames, replacing older
///   queued PNGs with the latest frame.
/// - `pop_with_lookahead()` informs the decode worker when a newer video frame is ALREADY
///   waiting in the queue so hardware VideoToolbox can update DPB references in <0.2ms without
///   copying 10MB of superseded pixels or waking the GPU renderer.
pub(crate) struct BoundedFrameQueue {
    inner: Mutex<FrameQueueInner>,
    cond: Condvar,
}

impl BoundedFrameQueue {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(FrameQueueInner::default()),
            cond: Condvar::new(),
        }
    }

    /// Enqueues a raw WS binary packet and returns the number of obsolete video packets dropped.
    pub(crate) fn push(&self, packet: Vec<u8>) -> u64 {
        let kind = packet.first().copied().unwrap_or(0);
        let mut inner = self.inner.lock().expect("frame queue lock");
        if inner.closed {
            return 0;
        }
        let mut dropped = 0u64;

        match kind {
            1 => {
                // Keep only the latest un-decoded SPS/PPS config ahead of incoming frames.
                let before = inner.queue.len();
                inner.queue.retain(|p| p.first().copied() != Some(1));
                let _ = before;
                inner.queue.push_back(packet);
            }
            2 => {
                // Fresh IDR keyframe makes all queued pre-IDR video frames obsolete immediately!
                let before = inner.queue.len();
                inner.queue.retain(|p| p.first().copied() == Some(1));
                dropped += before.saturating_sub(inner.queue.len()) as u64;
                inner.awaiting_keyframe = false;
                inner.queue.push_back(packet);
            }
            3 => {
                if inner.awaiting_keyframe {
                    dropped += 1;
                } else {
                    let queued_video = inner
                        .queue
                        .iter()
                        .filter(|p| matches!(p.first().copied(), Some(2 | 3)))
                        .count();
                    if queued_video >= MAX_H264_QUEUE_LEN {
                        let before = inner.queue.len();
                        inner.queue.retain(|p| p.first().copied() == Some(1));
                        dropped += (before.saturating_sub(inner.queue.len()) + 1) as u64;
                        inner.awaiting_keyframe = true;
                    } else {
                        inner.queue.push_back(packet);
                    }
                }
            }
            4 => {
                // Independent PNG: coalesce oldest queued PNG when backlog reaches cap.
                let mut queued_png = inner
                    .queue
                    .iter()
                    .filter(|p| p.first().copied() == Some(4))
                    .count();
                while queued_png >= MAX_PNG_QUEUE_LEN {
                    if let Some(pos) = inner
                        .queue
                        .iter()
                        .position(|p| p.first().copied() == Some(4))
                    {
                        inner.queue.remove(pos);
                        dropped += 1;
                        queued_png -= 1;
                    } else {
                        break;
                    }
                }
                inner.queue.push_back(packet);
            }
            _ => {
                inner.queue.push_back(packet);
            }
        }

        self.cond.notify_one();
        dropped
    }

    /// Blocks until a packet arrives or the queue is closed.
    ///
    /// Returns `Some((packet, superseded_by_newer_video_frame))`.
    pub(crate) fn pop_with_lookahead(&self) -> Option<(Vec<u8>, bool)> {
        let mut inner = self.inner.lock().expect("frame queue lock");
        while inner.queue.is_empty() && !inner.closed {
            inner = self.cond.wait(inner).expect("frame queue condvar");
        }
        if inner.closed {
            return None;
        }
        let pkt = inner.queue.pop_front()?;
        let kind = pkt.first().copied().unwrap_or(0);
        let superseded = matches!(kind, 2..=4)
            && inner
                .queue
                .iter()
                .any(|next| matches!(next.first().copied(), Some(2..=4)));
        Some((pkt, superseded))
    }

    pub(crate) fn close(&self) {
        let mut inner = self.inner.lock().expect("frame queue lock");
        inner.closed = true;
        inner.queue.clear();
        self.cond.notify_all();
    }
}

fn run_decode_thread_loop(
    device_id: String,
    queue: Arc<BoundedFrameQueue>,
    store: Arc<Mutex<TileStore>>,
    verbose_telemetry: bool,
    wake: WakeCallback,
) {
    let mut decoder = FrameDecoder::new();
    let mut last_verbose_log: Option<std::time::Instant> = None;

    while let Some((bin, superseded)) = queue.pop_with_lookahead() {
        let prev_dropped = decoder.frames_dropped();
        // When a newer H.264/PNG frame is already waiting in the queue, decode H.264 reference
        // pictures with `skip_output = true` (zero 10MB pixel copy, zero wasted GPU upload) so
        // only the genuinely latest frame is published to the UI!
        match decoder.decode_ws_binary_options(&bin, superseded) {
            Ok(Some(frame)) => {
                let decode_us = frame.decode_us;
                let ms = decode_us / 1_000;
                let backend = frame.backend;
                let dropped_delta = decoder.frames_dropped().saturating_sub(prev_dropped);
                let arc_frame = Arc::new(frame);
                let mut verbose_line: Option<String> = None;
                {
                    let mut guard = store.lock().expect("tile store lock");
                    if let Some(tile) = guard.tiles.get_mut(&device_id) {
                        tile.latest_frame = Some(arc_frame);
                        tile.frame_generation = tile.frame_generation.wrapping_add(1);
                        tile.frames_decoded += 1;
                        tile.last_backend = Some(backend);
                        tile.latency_ms.record(ms);
                        tile.telemetry.record_dropped(dropped_delta);
                        tile.telemetry.record_decoded(decode_us, backend);
                        if verbose_telemetry
                            && last_verbose_log
                                .is_none_or(|t| t.elapsed() >= VERBOSE_TELEMETRY_LOG_INTERVAL)
                        {
                            let snap = tile.telemetry.snapshot();
                            verbose_line = Some(format_verbose_telemetry_line(&device_id, &snap));
                            last_verbose_log = Some(std::time::Instant::now());
                        }
                    }
                }
                if let Some(line) = verbose_line {
                    println!("{line}");
                }
                wake();
            }
            Ok(None) => {
                let dropped_delta = decoder.frames_dropped().saturating_sub(prev_dropped);
                if dropped_delta > 0 {
                    let mut guard = store.lock().expect("tile store lock");
                    if let Some(tile) = guard.tiles.get_mut(&device_id) {
                        tile.telemetry.record_dropped(dropped_delta);
                    }
                }
            }
            Err(err) => {
                let dropped_delta = decoder.frames_dropped().saturating_sub(prev_dropped).max(1);
                {
                    let mut guard = store.lock().expect("tile store lock");
                    if let Some(tile) = guard.tiles.get_mut(&device_id) {
                        tile.telemetry.record_dropped(dropped_delta);
                    }
                }
                warn!(device = %device_id, error = %err, "frame decode error");
            }
        }
    }
}

fn http_to_ws_url(base_url: &str, session_id: Uuid) -> String {
    let ws_base = if let Some(rest) = base_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{base_url}")
    };
    format!("{ws_base}/ws/v2/sessions/{session_id}/mirror")
}

#[allow(clippy::too_many_arguments)]
async fn run_device_worker(
    http: reqwest::Client,
    base_url: String,
    device_id: String,
    store: Arc<Mutex<TileStore>>,
    mut cancel_rx: watch::Receiver<bool>,
    approval_poll_interval: Duration,
    verbose_telemetry: bool,
    wake: WakeCallback,
) {
    let mut backoff_idx = 0usize;
    let mut active_session: Option<Uuid> = None;

    while !*cancel_rx.borrow() {
        // 1. Ensure an open daemon session for this device (cancellable on shutdown).
        let session_id = match active_session {
            Some(sid) => sid,
            None => {
                let open_res = tokio::select! {
                    biased;
                    _ = wait_for_cancel(&mut cancel_rx) => break,
                    res = open_session(&http, &base_url, &device_id) => res,
                };
                match open_res {
                    Ok(view) => {
                        active_session = Some(view.session_id);
                        if let Some(tile) = store
                            .lock()
                            .expect("tile store lock")
                            .tiles
                            .get_mut(&device_id)
                        {
                            tile.session_id = Some(view.session_id);
                            tile.owner = view.owner;
                            tile.fence_epoch = view.fence_epoch;
                        }
                        wake();
                        view.session_id
                    }
                    Err(err) => {
                        debug!(device = %device_id, error = %err, "session open failed; backing off");
                        set_reconnecting(&store, &device_id, true, &wake);
                        if sleep_or_cancel(RECONNECT_BACKOFF_MS[backoff_idx], &mut cancel_rx).await
                        {
                            break;
                        }
                        backoff_idx = (backoff_idx + 1).min(RECONNECT_BACKOFF_MS.len() - 1);
                        continue;
                    }
                }
            }
        };

        // 2. Connect live mirror WebSocket (cancellable on shutdown; disable Nagle so live 60Hz
        //    PointerMove/PointerUp frames are never coalesced into artificial velocity bursts).
        let ws_url = http_to_ws_url(&base_url, session_id);
        let ws_connect = tokio::select! {
            biased;
            _ = wait_for_cancel(&mut cancel_rx) => break,
            res = tokio_tungstenite::connect_async_with_config(&ws_url, None, true) => res,
        };
        let ws_stream = match ws_connect {
            Ok((stream, _)) => stream,
            Err(err) => {
                debug!(device = %device_id, error = %err, "ws connect failed; reopening session");
                delete_session_best_effort(&http, &base_url, session_id).await;
                active_session = None;
                set_reconnecting(&store, &device_id, true, &wake);
                if sleep_or_cancel(RECONNECT_BACKOFF_MS[backoff_idx], &mut cancel_rx).await {
                    break;
                }
                backoff_idx = (backoff_idx + 1).min(RECONNECT_BACKOFF_MS.len() - 1);
                continue;
            }
        };

        backoff_idx = 0;
        let (input_tx, mut input_rx) = mpsc::unbounded_channel::<WsClientMessage>();
        {
            let mut guard = store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(&device_id) {
                tile.reconnecting = false;
                tile.input_tx = Some(input_tx);
            }
        }
        wake();

        // Spawn a dedicated off-async-loop decode worker backed by BoundedFrameQueue so heavy
        // H.264/PNG decoding NEVER stalls WebSocket human input sends or TCP frame reads!
        let frame_queue = Arc::new(BoundedFrameQueue::new());
        let decode_task = {
            let dev_id = device_id.clone();
            let q = Arc::clone(&frame_queue);
            let st = Arc::clone(&store);
            let w = Arc::clone(&wake);
            tokio::task::spawn_blocking(move || {
                run_decode_thread_loop(dev_id, q, st, verbose_telemetry, w);
            })
        };

        let (mut ws_tx, mut ws_rx) = ws_stream.split();
        let (approval_stop_tx, approval_stop_rx) = watch::channel(false);
        let approval_task = tokio::spawn(run_device_approval_poller(
            http.clone(),
            base_url.clone(),
            device_id.clone(),
            Arc::clone(&store),
            approval_stop_rx,
            approval_poll_interval,
            Arc::clone(&wake),
        ));
        let mut session_lost = false;

        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                ev = input_rx.recv() => {
                    if let Some(event) = ev
                        && let Ok(text) = serde_json::to_string(&event)
                        && ws_tx.send(WsMsg::Text(text.into())).await.is_err()
                    {
                        session_lost = true;
                        break;
                    }
                }
                incoming = ws_rx.next() => match incoming {
                    Some(Ok(WsMsg::Text(txt))) => {
                        if apply_ws_text_message(&store, &device_id, &txt, now_ms()) {
                            wake();
                        }
                    }
                    Some(Ok(WsMsg::Binary(bin))) => {
                        // Intentional latest-frame coalescing keeps display latency bounded without
                        // counting healthy coalesced frames as decoder/wire errors.
                        let coalesced = frame_queue.push(bin.to_vec());
                        if coalesced > 0 {
                            debug!(
                                device = %device_id,
                                coalesced,
                                "coalesced superseded video frames in bounded decode queue"
                            );
                        }
                    }
                    Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => {
                        session_lost = true;
                        break;
                    }
                    _ => {}
                },
            }
        }

        frame_queue.close();
        let _ = tokio::time::timeout(Duration::from_millis(500), decode_task).await;
        let _ = approval_stop_tx.send(true);
        approval_task.abort();
        {
            let mut guard = store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(&device_id) {
                tile.input_tx = None;
                tile.pending_approval = None;
                tile.last_input_error = None;
            }
        }

        if *cancel_rx.borrow() {
            break;
        }
        if session_lost {
            set_reconnecting(&store, &device_id, true, &wake);
            if sleep_or_cancel(RECONNECT_BACKOFF_MS[backoff_idx], &mut cancel_rx).await {
                break;
            }
            backoff_idx = (backoff_idx + 1).min(RECONNECT_BACKOFF_MS.len() - 1);
        }
    }
}

async fn open_session(
    http: &reqwest::Client,
    base_url: &str,
    device_id: &str,
) -> Result<SessionView, String> {
    let resp = http
        .post(format!("{base_url}/api/v2/sessions"))
        .json(&json!({ "device_id": device_id }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    resp.json::<SessionView>().await.map_err(|e| e.to_string())
}

fn set_reconnecting(
    store: &Arc<Mutex<TileStore>>,
    device_id: &str,
    reconnecting: bool,
    wake: &WakeCallback,
) {
    let mut guard = store.lock().expect("tile store lock");
    if let Some(tile) = guard.tiles.get_mut(device_id) {
        tile.reconnecting = reconnecting;
    }
    drop(guard);
    wake();
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
}

async fn sleep_or_cancel(ms: u64, cancel_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        biased;
        _ = wait_for_cancel(cancel_rx) => true,
        _ = sleep(Duration::from_millis(ms)) => *cancel_rx.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn shutdown_cancels_stalled_connect_within_budget_and_deletes_sessions() {
        // Serve a synthetic daemon where `/api/v2/devices` returns 1 ready device,
        // `POST /api/v2/sessions` returns a session ID, and WS upgrade stalls intentionally,
        // while `DELETE /api/v2/sessions/{id}` succeeds and records cleanup.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let deleted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let deleted_srv = Arc::clone(&deleted);
        let sid = Uuid::new_v4();

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let deleted_srv = Arc::clone(&deleted_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    if first.starts_with("GET /ws/") {
                        // Stall WS handshake intentionally to verify `cancel_rx` interrupts it immediately.
                        sleep(Duration::from_secs(10)).await;
                        return;
                    }
                    let (status, body) = if first.starts_with("GET /api/v2/devices") {
                        let resp = serde_json::json!({
                            "node": {
                                "node_id": "node-stall",
                                "node_name": "stall",
                                "platform": "macos",
                                "version": "2.0.0",
                                "is_mock": true
                            },
                            "devices": [{
                                "id": "mock-stall-01",
                                "name": "Stall Mock",
                                "platform": "android",
                                "target_kind": "attached_phone",
                                "state": "ready",
                                "is_mock": true,
                                "width": 360,
                                "height": 640,
                                "node_id": "node-stall",
                                "capabilities": {
                                    "video_stream": true,
                                    "screenshot_rgba": true,
                                    "ui_tree": true,
                                    "touch": true,
                                    "pointer": false,
                                    "keyboard": true,
                                    "text_input": true,
                                    "launch_app": true,
                                    "clipboard_readback": false,
                                    "human_preemption": true
                                }
                            }]
                        });
                        ("200 OK", serde_json::to_string(&resp).unwrap())
                    } else if first.starts_with("POST /api/v2/sessions") {
                        let view = SessionView {
                            session_id: sid,
                            device_id: "mock-stall-01".to_string(),
                            is_mock: true,
                            owner: ControlOwner::Idle,
                            fence_epoch: 1,
                            created_at_ms: 1,
                            last_activity_ms: 1,
                        };
                        ("201 Created", serde_json::to_string(&view).unwrap())
                    } else if first.starts_with("DELETE /api/v2/sessions/") {
                        deleted_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        ("200 OK", "{}".to_string())
                    } else {
                        ("404 Not Found", "{}".to_string())
                    };
                    let raw = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });

        let handle = DaemonClientHandle::spawn(
            &tokio::runtime::Handle::current(),
            format!("http://{addr}"),
            Duration::from_millis(50),
            Arc::new(|| {}),
        );

        // Wait until worker opens the session and enters the stalled `connect_async`.
        let mut opened = false;
        for _ in 0..40 {
            if handle.snapshots().iter().any(|s| s.session_id == Some(sid)) {
                opened = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(
            opened,
            "worker should have opened session before stalling on WS"
        );

        let t0 = std::time::Instant::now();
        let cleaned = handle.shutdown_async().await;
        let elapsed = t0.elapsed();
        assert_eq!(cleaned, 1);
        assert_eq!(deleted.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(
            elapsed < Duration::from_secs(1),
            "shutdown should cancel stalled connect_async well within budget (took {elapsed:?})"
        );
        server.abort();
    }

    fn make_dev(id: &str, kind: TargetKind, state: ConnectionState) -> DeviceDescriptor {
        DeviceDescriptor {
            id: id.to_string(),
            name: id.to_string(),
            platform: mgo_core::Platform::Ios,
            target_kind: kind,
            state,
            is_mock: false,
            width: 1170,
            height: 2532,
            node_id: "node-test".to_string(),
            remote_peer_id: None,
            capabilities: mgo_core::DeviceCapabilities::default(),
            detail: None,
            display_corner_radii_px: None,
        }
    }

    #[test]
    fn default_filter_excludes_local_desktop_and_mirrors_phones_and_remotes() {
        let local_desktop = make_dev(
            "desktop:macos-local",
            TargetKind::LocalDesktop,
            ConnectionState::Ready,
        );
        let phone = make_dev(
            "ios:00008101",
            TargetKind::AttachedPhone,
            ConnectionState::Ready,
        );
        let local_mobile = make_dev(
            "mobile:self",
            TargetKind::LocalMobile,
            ConnectionState::Ready,
        );
        let remote = make_dev(
            "peer:remote-mac",
            TargetKind::PairedRemote,
            ConnectionState::Ready,
        );
        let offline_phone = make_dev(
            "ios:offline",
            TargetKind::AttachedPhone,
            ConnectionState::Offline,
        );

        assert!(!should_mirror_device(&local_desktop, false));
        assert!(should_mirror_device(&local_desktop, true));

        assert!(should_mirror_device(&phone, false));
        assert!(should_mirror_device(&local_mobile, false));
        assert!(should_mirror_device(&remote, false));
        assert!(!should_mirror_device(&offline_phone, false));
        assert!(!should_mirror_device(&offline_phone, true));
    }

    #[test]
    fn pending_approval_ttl_expiration_clears_stale_entries_and_preserves_fresh_ones() {
        let mut store = TileStore::default();
        store.tiles.insert(
            "phone-1".to_string(),
            TileEntry::new(make_dev(
                "phone-1",
                TargetKind::AttachedPhone,
                ConnectionState::Ready,
            )),
        );
        store.tiles.insert(
            "phone-2".to_string(),
            TileEntry::new(make_dev(
                "phone-2",
                TargetKind::AttachedPhone,
                ConnectionState::Ready,
            )),
        );

        let now = now_ms();
        let stale = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "phone-1".to_string(),
            app_id: Some("com.example.wallet".to_string()),
            action_kind: "text".to_string(),
            payload_digest: "a".repeat(64),
            created_at_ms: now.saturating_sub(120_000),
            expires_at_ms: now.saturating_sub(1),
        };
        let fresh = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "phone-2".to_string(),
            app_id: Some("com.example.bank".to_string()),
            action_kind: "tap".to_string(),
            payload_digest: "b".repeat(64),
            created_at_ms: now,
            expires_at_ms: now.saturating_add(60_000),
        };

        assert!(store.set_pending_approval("phone-1", Some(stale.clone())));
        assert!(store.set_pending_approval("phone-2", Some(fresh.clone())));

        // Even before explicit prune, `snapshots()` filters out expired entries fail-closed.
        let snaps = store.snapshots();
        let snap1 = snaps
            .iter()
            .find(|s| s.descriptor.id == "phone-1")
            .expect("phone-1 snapshot");
        let snap2 = snaps
            .iter()
            .find(|s| s.descriptor.id == "phone-2")
            .expect("phone-2 snapshot");
        assert!(
            snap1.pending_approval.is_none(),
            "expired pending approval must never surface in snapshots"
        );
        assert_eq!(snap2.pending_approval.as_ref(), Some(&fresh));

        // Explicit prune clears stale entry and returns true once, then false when already clean.
        assert!(store.prune_expired_approvals(now));
        assert!(!store.prune_expired_approvals(now));
        assert!(store.tiles["phone-1"].pending_approval.is_none());
        assert_eq!(
            store.tiles["phone-2"].pending_approval.as_ref(),
            Some(&fresh)
        );

        // Advancing time past `fresh.expires_at_ms` expires phone-2 as well.
        assert!(store.prune_expired_approvals(fresh.expires_at_ms));
        assert!(store.tiles["phone-2"].pending_approval.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_loopback_daemon_fetches_and_approves_real_high_risk_pending_entry() {
        use mgo_core::{Action, ActionOutcome, ErrorCode};
        use mgo_daemon::{AiActionResponse, DaemonConfig, start_daemon};
        use std::net::SocketAddr;

        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-desktop-approval-e2e".to_string()),
            node_name: "approval-e2e".to_string(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .expect("start loopback mock daemon");
        let base = daemon.base_url();

        let client = DaemonClientHandle::spawn_with_approval_poll_interval(
            &tokio::runtime::Handle::current(),
            base.clone(),
            Duration::from_millis(60),
            Duration::from_millis(50),
            false,
            Arc::new(|| {}),
        );

        // 1. Wait for mgo-desktop client to mirror `mock-android-01` with an active session & idle approval bar.
        let mut device_ready = false;
        for _ in 0..80 {
            if client
                .snapshots()
                .iter()
                .any(|s| s.descriptor.id == "mock-android-01" && s.session_id.is_some())
            {
                device_ready = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(device_ready, "desktop client should mirror mock-android-01");
        assert!(
            client
                .snapshots()
                .iter()
                .all(|s| s.pending_approval.is_none()),
            "idle tiles must have zero pending approvals"
        );

        // 2. Open an independent AI session on `mock-android-01` and trigger a real APPROVAL_REQUIRED block.
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let ai_session: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&json!({ "device_id": "mock-android-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let acq: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/acquire",
                ai_session.session_id
            ))
            .json(&json!({ "actor": "ai-approval-e2e" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lease_id = match acq.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            other => panic!("expected AI lease, got {other:?}"),
        };

        let high_risk_action = Action::Text {
            text: "confirm_payment 42".to_string(),
        };
        let blocked_resp: AiActionResponse = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                ai_session.session_id
            ))
            .json(&json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": high_risk_action,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(
            blocked_resp.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::ApprovalRequired,
                ..
            }
        ));

        // 3. Verify `client.rs` polls `GET /api/v2/approvals/pending?device_id=...` and surfaces
        //    the entry strictly on `mock-android-01`.
        let mut fetched_pending: Option<PendingApproval> = None;
        for _ in 0..80 {
            if let Some(p) = client
                .snapshots()
                .into_iter()
                .find(|s| s.descriptor.id == "mock-android-01")
                .and_then(|s| s.pending_approval)
            {
                fetched_pending = Some(p);
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let pending = fetched_pending.expect("client.rs should poll and surface pending approval");
        assert_eq!(pending.device_id, "mock-android-01");
        assert_eq!(pending.action_kind, "text");
        assert_eq!(pending.payload_digest, high_risk_action.payload_sha256());

        // Mismatched device or unknown approval_id MUST fail closed without approving.
        assert!(
            client
                .approve_pending_async("mock-desktop-01", pending.pending_id)
                .await
                .is_err()
        );
        assert!(
            client
                .approve_pending_async("mock-android-01", Uuid::new_v4())
                .await
                .is_err()
        );

        // 4. Approve via `client.approve_pending_async` -> POST `/api/v2/sessions/{p.session_id}/human/approve`.
        let token = client
            .approve_pending_async("mock-android-01", pending.pending_id)
            .await
            .expect("approve_pending_async must return daemon-signed token");
        assert_eq!(token.device_id, "mock-android-01");
        assert_eq!(token.approver, "mgo-desktop");
        assert!(!token.signature.is_empty());

        // Tile's pending approval clears after approval (allow bounded settle window for any
        // in-flight background poll response on busy CI runners).
        let mut cleared_after_approve = false;
        for _ in 0..80 {
            if client
                .snapshots()
                .iter()
                .find(|s| s.descriptor.id == "mock-android-01")
                .and_then(|s| s.pending_approval.as_ref())
                .is_none()
            {
                cleared_after_approve = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(
            cleared_after_approve,
            "pending approval should clear after approve_pending_async"
        );

        // 5. Retrying the AI action with the daemon-signed token now executes cleanly (`Sent`).
        let approved_exec: AiActionResponse = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                ai_session.session_id
            ))
            .json(&json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": high_risk_action,
                "approval_token": token,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            matches!(approved_exec.outcome, ActionOutcome::Sent { .. }),
            "expected Sent with approved token, got {:?}",
            approved_exec.outcome
        );

        // 6. Trigger a second high-risk action and verify `dismiss_pending_async` removes it cleanly.
        let second_action = Action::LaunchApp {
            app_id: "com.example.wallet".to_string(),
        };
        let _: AiActionResponse = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                ai_session.session_id
            ))
            .json(&json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": second_action,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let mut second_pending = None;
        for _ in 0..80 {
            if let Some(p) = client
                .snapshots()
                .into_iter()
                .find(|s| s.descriptor.id == "mock-android-01")
                .and_then(|s| s.pending_approval)
            {
                second_pending = Some(p);
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let p2 = second_pending.expect("second pending approval should appear");
        assert!(
            client
                .dismiss_pending_async("mock-android-01", p2.pending_id)
                .await
        );
        let mut cleared_after_dismiss = false;
        for _ in 0..80 {
            if client
                .snapshots()
                .iter()
                .find(|s| s.descriptor.id == "mock-android-01")
                .and_then(|s| s.pending_approval.as_ref())
                .is_none()
            {
                cleared_after_dismiss = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(
            cleared_after_dismiss,
            "pending approval should clear after dismiss_pending_async"
        );

        let _ = client.shutdown_async().await;
        let _ = http
            .delete(format!("{base}/api/v2/sessions/{}", ai_session.session_id))
            .send()
            .await;
        daemon.shutdown().await;
    }

    #[test]
    fn user_dismissed_device_is_immediately_suppressed_from_snapshots() {
        let mut store = TileStore::default();
        store.tiles.insert(
            "phone-a".to_string(),
            TileEntry::new(make_dev(
                "phone-a",
                TargetKind::AttachedPhone,
                ConnectionState::Ready,
            )),
        );
        store.tiles.insert(
            "phone-b".to_string(),
            TileEntry::new(make_dev(
                "phone-b",
                TargetKind::AttachedPhone,
                ConnectionState::Ready,
            )),
        );

        assert_eq!(store.snapshots().len(), 2);
        store.user_dismissed_devices.insert("phone-a".to_string());
        assert!(store.is_user_dismissed("phone-a"));
        assert!(!store.is_user_dismissed("phone-b"));

        let snaps = store.snapshots();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].descriptor.id, "phone-b");

        // Clearing after physical unplug allows phone-a back on replug.
        store.user_dismissed_devices.remove("phone-a");
        assert!(!store.is_user_dismissed("phone-a"));
        assert_eq!(store.snapshots().len(), 2);
    }

    #[tokio::test]
    async fn ws_idle_state_update_wakes_ui_without_new_video_frames() {
        use mgo_daemon::{AppState, DaemonConfig, start_daemon_with_state};
        use std::net::SocketAddr;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 1,
            node_id: Some("node-desktop-idle-wake".into()),
            node_name: "desktop-idle-wake".into(),
            audit_path: None,
            ..Default::default()
        };
        let state = AppState::from_config(&cfg).with_ws_human_idle_release_ms(120);
        let daemon = start_daemon_with_state(cfg, state)
            .await
            .expect("start mock daemon");

        let wake_count = Arc::new(AtomicUsize::new(0));
        let wake_cb_counter = Arc::clone(&wake_count);
        let client = DaemonClientHandle::spawn(
            &tokio::runtime::Handle::current(),
            daemon.base_url(),
            Duration::from_millis(50),
            Arc::new(move || {
                wake_cb_counter.fetch_add(1, Ordering::SeqCst);
            }),
        );

        // Wait until mirror WS is connected and accepting input.
        let mut connected = false;
        for _ in 0..80 {
            if client.send_input(
                "mock-android-01",
                HumanInputEvent::PointerDown { x: 40, y: 80 },
            ) {
                connected = true;
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(connected, "client should connect mirror WS");
        let _ = client.send_input(
            "mock-android-01",
            HumanInputEvent::PointerUp { x: 40, y: 80 },
        );

        // Confirm Human owner reflected in TileStore.
        let mut saw_human = false;
        for _ in 0..80 {
            if client.snapshots().iter().any(|s| {
                s.descriptor.id == "mock-android-01"
                    && matches!(s.owner, ControlOwner::Human { .. })
            }) {
                saw_human = true;
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
        assert!(
            saw_human,
            "TileStore must transition to Human after WS input"
        );

        // Record wake count, then wait for idle auto-release -> TileStore MUST revert to Idle
        // and invoke the wake callback so the winit EventLoop redraws the hairline immediately!
        let wakes_before_idle = wake_count.load(Ordering::SeqCst);
        let mut reverted_idle = false;
        for _ in 0..120 {
            if client
                .snapshots()
                .iter()
                .any(|s| s.descriptor.id == "mock-android-01" && s.owner == ControlOwner::Idle)
            {
                reverted_idle = true;
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
        assert!(
            reverted_idle,
            "TileStore must automatically revert from Human back to Idle after idle timeout"
        );
        assert!(
            wake_count.load(Ordering::SeqCst) > wakes_before_idle,
            "receiving Idle state over WS must invoke wake() so static windows redraw immediately"
        );

        let _ = client.shutdown_async().await;
        daemon.shutdown().await;
    }

    #[tokio::test]
    async fn ws_idle_state_wakes_ui_with_zero_video_frames() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Synthetic static-screen server: sends ZERO video frames over WS, only `init` ->
        // `state` (Human) -> `state` (Idle) upon receiving `pointer_up`, proving `client.rs`
        // wakes the winit EventLoop immediately even when the phone screen is completely static.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sid = Uuid::new_v4();

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.peek(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let first = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    if first.starts_with("GET /ws/") {
                        let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        let (mut ws_tx, mut ws_rx) = ws.split();
                        let init = serde_json::json!({
                            "type": "init",
                            "session_id": sid,
                            "device_id": "mock-static-01",
                            "codec": "png",
                            "width": 360,
                            "height": 640,
                            "is_mock": true,
                            "owner": { "kind": "idle" },
                            "fence_epoch": 1
                        });
                        if ws_tx
                            .send(WsMsg::Text(init.to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        while let Some(Ok(WsMsg::Text(txt))) = ws_rx.next().await {
                            if txt.contains("pointer_down") {
                                let human = serde_json::json!({
                                    "type": "state",
                                    "owner": { "kind": "human", "since_ms": 1, "reason": "ws_human_input" },
                                    "fence_epoch": 2,
                                    "is_mock": true
                                });
                                let _ = ws_tx.send(WsMsg::Text(human.to_string().into())).await;
                            } else if txt.contains("pointer_up") {
                                sleep(Duration::from_millis(60)).await;
                                let idle = serde_json::json!({
                                    "type": "state",
                                    "owner": { "kind": "idle" },
                                    "fence_epoch": 3,
                                    "is_mock": true
                                });
                                let _ = ws_tx.send(WsMsg::Text(idle.to_string().into())).await;
                            }
                        }
                        return;
                    }

                    let _ = stream.read(&mut buf).await;
                    let (status, body) = if first.starts_with("GET /api/v2/devices") {
                        let resp = serde_json::json!({
                            "node": {
                                "node_id": "node-static",
                                "node_name": "static",
                                "platform": "macos",
                                "version": "2.0.0",
                                "is_mock": true
                            },
                            "devices": [{
                                "id": "mock-static-01",
                                "name": "Static Phone",
                                "platform": "android",
                                "target_kind": "attached_phone",
                                "state": "ready",
                                "is_mock": true,
                                "width": 360,
                                "height": 640,
                                "node_id": "node-static",
                                "capabilities": {
                                    "video_stream": true,
                                    "screenshot_rgba": true,
                                    "ui_tree": true,
                                    "touch": true,
                                    "pointer": false,
                                    "keyboard": true,
                                    "text_input": true,
                                    "launch_app": true,
                                    "clipboard_readback": false,
                                    "human_preemption": true
                                }
                            }]
                        });
                        ("200 OK", serde_json::to_string(&resp).unwrap())
                    } else if first.starts_with("POST /api/v2/sessions") {
                        let view = SessionView {
                            session_id: sid,
                            device_id: "mock-static-01".to_string(),
                            is_mock: true,
                            owner: ControlOwner::Idle,
                            fence_epoch: 1,
                            created_at_ms: 1,
                            last_activity_ms: 1,
                        };
                        ("201 Created", serde_json::to_string(&view).unwrap())
                    } else if first.starts_with("GET /api/v2/approvals/pending") {
                        ("200 OK", "[]".to_string())
                    } else if first.starts_with("DELETE /api/v2/sessions/") {
                        ("200 OK", "{}".to_string())
                    } else {
                        ("404 Not Found", "{}".to_string())
                    };
                    let raw = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                });
            }
        });

        let wake_count = Arc::new(AtomicUsize::new(0));
        let wake_cb = Arc::clone(&wake_count);
        let client = DaemonClientHandle::spawn(
            &tokio::runtime::Handle::current(),
            format!("http://{addr}"),
            Duration::from_millis(50),
            Arc::new(move || {
                wake_cb.fetch_add(1, Ordering::SeqCst);
            }),
        );

        let mut connected = false;
        for _ in 0..80 {
            if client.send_input(
                "mock-static-01",
                HumanInputEvent::PointerDown { x: 10, y: 20 },
            ) {
                connected = true;
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(connected);

        let mut saw_human = false;
        for _ in 0..80 {
            if client.snapshots().iter().any(|s| {
                s.descriptor.id == "mock-static-01" && matches!(s.owner, ControlOwner::Human { .. })
            }) {
                saw_human = true;
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(saw_human);

        let wakes_at_human = wake_count.load(Ordering::SeqCst);
        assert!(client.send_input(
            "mock-static-01",
            HumanInputEvent::PointerUp { x: 10, y: 20 },
        ));

        let mut reverted_idle = false;
        for _ in 0..80 {
            if client
                .snapshots()
                .iter()
                .any(|s| s.descriptor.id == "mock-static-01" && s.owner == ControlOwner::Idle)
            {
                reverted_idle = true;
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(reverted_idle, "static screen tile must revert to Idle");
        let snap = client
            .snapshots()
            .into_iter()
            .find(|s| s.descriptor.id == "mock-static-01")
            .unwrap();
        assert_eq!(
            snap.frames_decoded, 0,
            "must have received zero video frames"
        );
        assert_eq!(snap.fence_epoch, 3);
        assert!(
            wake_count.load(Ordering::SeqCst) > wakes_at_human,
            "Idle WS state MUST trigger wake() even with zero video frames"
        );

        let _ = client.shutdown_async().await;
        server.abort();
    }

    #[test]
    fn ws_input_error_message_parses_expires_and_clears_on_subsequent_human_state() {
        let store = Arc::new(Mutex::new(TileStore::default()));
        {
            let mut guard = store.lock().unwrap();
            guard.tiles.insert(
                "android:oppo".to_string(),
                TileEntry::new(make_dev(
                    "android:oppo",
                    TargetKind::AttachedPhone,
                    ConnectionState::Ready,
                )),
            );
        }

        let t0 = 50_000u64;
        // 1. Daemon sends `input_error` with code + message + hint.
        let err_json = serde_json::json!({
            "type": "input_error",
            "code": "PERMISSION_DENIED",
            "message": "USB debugging (Security settings) disabled on OPPO",
            "hint": "Enable Disable Permission Monitoring in Developer Options"
        })
        .to_string();
        assert!(apply_ws_text_message(&store, "android:oppo", &err_json, t0));

        let snap = store
            .lock()
            .unwrap()
            .snapshot_for("android:oppo", t0)
            .unwrap();
        let notice = snap
            .last_input_error
            .expect("active input_error must surface in snapshot");
        assert_eq!(notice.code, "PERMISSION_DENIED");
        assert!(notice.message.contains("OPPO"));
        assert!(
            notice
                .hint
                .as_deref()
                .unwrap()
                .contains("Permission Monitoring")
        );
        assert_eq!(notice.expires_at_ms, t0 + INPUT_ERROR_TTL_MS);

        // 2. Identical `state` arriving immediately (<150ms grace window) does NOT prematurely clear
        //    the same-click error, and unchanged state returns `false` (no redundant wake).
        let human_state = serde_json::json!({
            "type": "state",
            "owner": { "kind": "human", "since_ms": t0, "reason": "ws_human_input" },
            "fence_epoch": 2
        })
        .to_string();
        assert!(apply_ws_text_message(
            &store,
            "android:oppo",
            &human_state,
            t0 + 20
        ));
        assert!(
            store
                .lock()
                .unwrap()
                .snapshot_for("android:oppo", t0 + 20)
                .unwrap()
                .last_input_error
                .is_some(),
            "same-click state within grace window must preserve input_error"
        );
        // Repeating identical state within grace window causes ZERO spurious wake!
        assert!(!apply_ws_text_message(
            &store,
            "android:oppo",
            &human_state,
            t0 + 30
        ));

        // 3. Subsequent successful Human input (>=150ms later) auto-clears the error immediately!
        assert!(apply_ws_text_message(
            &store,
            "android:oppo",
            &human_state,
            t0 + INPUT_ERROR_CLEAR_GRACE_MS + 10
        ));
        assert!(
            store
                .lock()
                .unwrap()
                .snapshot_for("android:oppo", t0 + INPUT_ERROR_CLEAR_GRACE_MS + 10)
                .unwrap()
                .last_input_error
                .is_none()
        );

        // 4. Minimal `input_error` with missing optional fields falls back gracefully and expires after 4s TTL.
        let minimal_err = serde_json::json!({ "type": "input_error" }).to_string();
        assert!(apply_ws_text_message(
            &store,
            "android:oppo",
            &minimal_err,
            t0 + 500
        ));
        let min_notice = store
            .lock()
            .unwrap()
            .snapshot_for("android:oppo", t0 + 500)
            .unwrap()
            .last_input_error
            .unwrap();
        assert_eq!(min_notice.code, "INPUT_ERROR");
        assert!(min_notice.hint.is_none());

        // After TTL expiry, snapshot filters it out fail-closed and prune removes it.
        assert!(
            store
                .lock()
                .unwrap()
                .snapshot_for("android:oppo", t0 + 500 + INPUT_ERROR_TTL_MS)
                .unwrap()
                .last_input_error
                .is_none()
        );
        assert!(
            store
                .lock()
                .unwrap()
                .prune_expired_input_errors(t0 + 500 + INPUT_ERROR_TTL_MS)
        );
        assert!(
            !store
                .lock()
                .unwrap()
                .prune_expired_input_errors(t0 + 500 + INPUT_ERROR_TTL_MS)
        );

        // 5. Unknown WS JSON message types are gracefully ignored without error or wake.
        assert!(!apply_ws_text_message(
            &store,
            "android:oppo",
            r#"{"type":"future_telemetry","foo":123}"#,
            t0 + 600
        ));
    }

    #[test]
    fn bounded_frame_queue_prevents_backlog_and_signals_lookahead_skip_for_bursts() {
        let q = BoundedFrameQueue::new();

        // 1. H.264 config (kind=1) + IDR (kind=2) + P-frame (kind=3), then a fresh IDR (kind=2):
        //    Fresh IDR MUST evict stale pre-IDR video frames while preserving SPS/PPS config!
        assert_eq!(q.push(vec![1, 10]), 0);
        assert_eq!(q.push(vec![2, 11]), 0);
        assert_eq!(q.push(vec![3, 12]), 0);
        assert_eq!(q.push(vec![2, 13]), 2); // evicted old IDR(11) + P(12), kept config(10)!

        let (p0, sup0) = q.pop_with_lookahead().unwrap();
        assert_eq!(p0, vec![1, 10]);
        assert!(!sup0, "SPS/PPS config is never marked superseded");

        // Push a delta frame behind the fresh IDR -> IDR reports `superseded = true` so hardware
        // VT updates DPB references without copying 10MB of superseded pixels!
        assert_eq!(q.push(vec![3, 14]), 0);
        let (p1, sup1) = q.pop_with_lookahead().unwrap();
        assert_eq!(p1, vec![2, 13]);
        assert!(
            sup1,
            "IDR followed by newer delta should allow zero-copy DPB catch-up"
        );

        let (p2, sup2) = q.pop_with_lookahead().unwrap();
        assert_eq!(p2, vec![3, 14]);
        assert!(!sup2, "latest frame in queue must NOT be superseded");

        // 2. Excess H.264 P-frame backlog (> MAX_H264_QUEUE_LEN) drops stale deltas and waits for
        //    next IDR so scrolling latency can never accumulate unboundedly.
        for i in 0..MAX_H264_QUEUE_LEN {
            assert_eq!(q.push(vec![3, 20 + i as u8]), 0);
        }
        let overflow_dropped = q.push(vec![3, 99]);
        assert_eq!(overflow_dropped, (MAX_H264_QUEUE_LEN + 1) as u64);
        // Further deltas while awaiting_keyframe are dropped immediately.
        assert_eq!(q.push(vec![3, 100]), 1);
        // Next IDR clears awaiting_keyframe and delivers cleanly.
        assert_eq!(q.push(vec![2, 101]), 0);
        let (p3, sup3) = q.pop_with_lookahead().unwrap();
        assert_eq!(p3, vec![2, 101]);
        assert!(!sup3);

        // 3. Independent PNG frames coalesce when backlog exceeds MAX_PNG_QUEUE_LEN, and short bursts
        //    mark earlier PNGs as `superseded = true` so only the latest PNG is decoded!
        for i in 1..=MAX_PNG_QUEUE_LEN {
            assert_eq!(q.push(vec![4, i as u8]), 0);
        }
        assert_eq!(q.push(vec![4, 99]), 1); // dropped oldest PNG(1) when exceeding cap
        let mut popped_pngs = Vec::new();
        for _ in 0..MAX_PNG_QUEUE_LEN {
            popped_pngs.push(q.pop_with_lookahead().unwrap());
        }
        assert_eq!(popped_pngs.first().unwrap().0, vec![4, 2]);
        assert!(
            popped_pngs.first().unwrap().1,
            "older PNG must be superseded"
        );
        assert_eq!(popped_pngs.last().unwrap().0, vec![4, 99]);
        assert!(
            !popped_pngs.last().unwrap().1,
            "latest PNG must NOT be superseded"
        );

        q.close();
        assert!(q.pop_with_lookahead().is_none());
    }
}
