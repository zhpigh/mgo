//! Async multi-device `mgo-daemon` REST + WebSocket mirror client.
//!
//! Automatically discovers connected devices (`GET /api/v2/devices`), opens independent
//! sessions (`POST /api/v2/sessions`), runs concurrent Mirror WebSockets with bounded
//! exponential backoff (`500ms -> 1s -> 2s -> 5s`), decodes frames off the UI thread,
//! forwards 0ms human preemption pointer/key events over each device's WS, and cleanly
//! tears down sessions (`DELETE /api/v2/sessions/{id}`) on device removal or window exit.

use crate::decoder::{DecodedFrame, DecoderBackendKind, FrameDecoder};
use futures_util::{SinkExt, StreamExt};
use mgo_core::{
    ConnectionState, ControlOwner, DeviceDescriptor, HumanInputEvent, LatencyStats, LatencyTracker,
    SessionView, TargetKind,
};
use mgo_daemon::DevicesResponse;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Duration, sleep};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tracing::{debug, warn};
use uuid::Uuid;

const RECONNECT_BACKOFF_MS: [u64; 4] = [500, 1_000, 2_000, 5_000];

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
}

impl TileSnapshot {
    pub fn is_desktop(&self) -> bool {
        self.descriptor.target_kind == TargetKind::LocalDesktop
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
    input_tx: Option<mpsc::UnboundedSender<HumanInputEvent>>,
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
            input_tx: None,
        }
    }

    fn snapshot(&self) -> TileSnapshot {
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
        }
    }
}

#[derive(Default)]
pub struct TileStore {
    tiles: BTreeMap<String, TileEntry>,
    daemon_connected: bool,
}

impl TileStore {
    pub fn snapshots(&self) -> Vec<TileSnapshot> {
        self.tiles.values().map(TileEntry::snapshot).collect()
    }

    pub fn daemon_connected(&self) -> bool {
        self.daemon_connected
    }

    pub fn send_input(&self, device_id: &str, event: HumanInputEvent) -> bool {
        self.tiles
            .get(device_id)
            .and_then(|t| t.input_tx.as_ref())
            .is_some_and(|tx| tx.send(event).is_ok())
    }

    pub fn session_id_for(&self, device_id: &str) -> Option<Uuid> {
        self.tiles.get(device_id).and_then(|t| t.session_id)
    }

    pub fn all_session_ids(&self) -> Vec<Uuid> {
        self.tiles.values().filter_map(|t| t.session_id).collect()
    }
}

enum ClientCommand {
    Takeover { device_id: String, reason: String },
    Release { device_id: String },
    Shutdown { done: oneshot::Sender<usize> },
}

#[derive(Clone)]
pub struct DaemonClientHandle {
    pub base_url: String,
    pub store: Arc<Mutex<TileStore>>,
    cmd_tx: mpsc::UnboundedSender<ClientCommand>,
}

impl DaemonClientHandle {
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        base_url: String,
        poll_interval: Duration,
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
            wake,
        ));

        Self {
            base_url,
            store,
            cmd_tx,
        }
    }

    pub fn snapshots(&self) -> Vec<TileSnapshot> {
        self.store.lock().expect("tile store lock").snapshots()
    }

    pub fn daemon_connected(&self) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .daemon_connected()
    }

    /// Sends a human pointer/key event directly over that device's WebSocket (0ms preemption).
    pub fn send_input(&self, device_id: &str, event: HumanInputEvent) -> bool {
        self.store
            .lock()
            .expect("tile store lock")
            .send_input(device_id, event)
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

async fn run_orchestrator(
    base_url: String,
    store: Arc<Mutex<TileStore>>,
    mut cmd_rx: mpsc::UnboundedReceiver<ClientCommand>,
    poll_interval: Duration,
    wake: WakeCallback,
) {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("reqwest client");

    let mut workers: HashMap<String, WorkerHandle> = HashMap::new();
    let mut ticker = tokio::time::interval(poll_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                poll_devices(&http, &base_url, &store, &mut workers, &wake).await;
            }
            cmd = cmd_rx.recv() => match cmd {
                Some(ClientCommand::Takeover { device_id, reason }) => {
                    handle_takeover(&http, &base_url, &store, &device_id, &reason, &wake).await;
                }
                Some(ClientCommand::Release { device_id }) => {
                    handle_release(&http, &base_url, &store, &device_id, &wake).await;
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

async fn poll_devices(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    workers: &mut HashMap<String, WorkerHandle>,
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

    let ready_devices: Vec<DeviceDescriptor> = payload
        .devices
        .into_iter()
        .filter(|d| d.state == ConnectionState::Ready)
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
                entry.descriptor = dev.clone();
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
                Arc::clone(wake),
            ));
            slot.insert(WorkerHandle { cancel_tx, join });
            dirty = true;
        }
    }

    // Tear down workers and sessions for unplugged devices.
    let removed_ids: Vec<String> = workers
        .keys()
        .filter(|id| !live_ids.contains(*id))
        .cloned()
        .collect();

    for id in removed_ids {
        if let Some(handle) = workers.remove(&id) {
            let _ = handle.cancel_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_millis(500), handle.join).await;
        }
        let sid = {
            let mut guard = store.lock().expect("tile store lock");
            guard.tiles.remove(&id).and_then(|t| t.session_id)
        };
        if let Some(session_id) = sid {
            delete_session_best_effort(http, base_url, session_id).await;
        }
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

async fn shutdown_all(
    http: &reqwest::Client,
    base_url: &str,
    store: &Arc<Mutex<TileStore>>,
    workers: &mut HashMap<String, WorkerHandle>,
) -> usize {
    for handle in workers.values() {
        let _ = handle.cancel_tx.send(true);
    }
    for (_, handle) in workers.drain() {
        let _ = tokio::time::timeout(Duration::from_millis(500), handle.join).await;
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

async fn run_device_worker(
    http: reqwest::Client,
    base_url: String,
    device_id: String,
    store: Arc<Mutex<TileStore>>,
    mut cancel_rx: watch::Receiver<bool>,
    wake: WakeCallback,
) {
    let mut backoff_idx = 0usize;
    let mut decoder = FrameDecoder::new();
    let mut active_session: Option<Uuid> = None;

    while !*cancel_rx.borrow() {
        // 1. Ensure an open daemon session for this device.
        let session_id = match active_session {
            Some(sid) => sid,
            None => match open_session(&http, &base_url, &device_id).await {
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
                    if sleep_or_cancel(RECONNECT_BACKOFF_MS[backoff_idx], &mut cancel_rx).await {
                        break;
                    }
                    backoff_idx = (backoff_idx + 1).min(RECONNECT_BACKOFF_MS.len() - 1);
                    continue;
                }
            },
        };

        // 2. Connect live mirror WebSocket.
        let ws_url = http_to_ws_url(&base_url, session_id);
        let ws_stream = match tokio_tungstenite::connect_async(&ws_url).await {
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
        let (input_tx, mut input_rx) = mpsc::unbounded_channel::<HumanInputEvent>();
        {
            let mut guard = store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(&device_id) {
                tile.reconnecting = false;
                tile.input_tx = Some(input_tx);
            }
        }
        wake();

        let (mut ws_tx, mut ws_rx) = ws_stream.split();
        let mut session_lost = false;

        loop {
            tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                incoming = ws_rx.next() => match incoming {
                    Some(Ok(WsMsg::Text(txt))) => {
                        if let Ok(msg) = serde_json::from_str::<WsControlMessage>(&txt)
                            && matches!(msg.msg_type.as_str(), "init" | "state")
                        {
                            let mut guard = store.lock().expect("tile store lock");
                            if let Some(tile) = guard.tiles.get_mut(&device_id) {
                                if let Some(owner) = msg.owner {
                                    tile.owner = owner;
                                }
                                if let Some(epoch) = msg.fence_epoch {
                                    tile.fence_epoch = epoch;
                                }
                            }
                            drop(guard);
                            wake();
                        }
                    }
                    Some(Ok(WsMsg::Binary(bin))) => {
                        match decoder.decode_ws_binary(&bin) {
                            Ok(Some(frame)) => {
                                let ms = frame.decode_us / 1_000;
                                let backend = frame.backend;
                                let arc_frame = Arc::new(frame);
                                {
                                    let mut guard = store.lock().expect("tile store lock");
                                    if let Some(tile) = guard.tiles.get_mut(&device_id) {
                                        tile.latest_frame = Some(arc_frame);
                                        tile.frame_generation = tile.frame_generation.wrapping_add(1);
                                        tile.frames_decoded += 1;
                                        tile.last_backend = Some(backend);
                                        tile.latency_ms.record(ms);
                                    }
                                }
                                wake();
                                tokio::task::yield_now().await;
                            }
                            Ok(None) => {}
                            Err(err) => {
                                warn!(device = %device_id, error = %err, "frame decode error");
                            }
                        }
                    }
                    Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => {
                        session_lost = true;
                        break;
                    }
                    _ => {}
                },
                ev = input_rx.recv() => {
                    if let Some(event) = ev
                        && let Ok(text) = serde_json::to_string(&event)
                        && ws_tx.send(WsMsg::Text(text.into())).await.is_err()
                    {
                        session_lost = true;
                        break;
                    }
                }
            }
        }

        {
            let mut guard = store.lock().expect("tile store lock");
            if let Some(tile) = guard.tiles.get_mut(&device_id) {
                tile.input_tx = None;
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

async fn sleep_or_cancel(ms: u64, cancel_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = sleep(Duration::from_millis(ms)) => *cancel_rx.borrow(),
        _ = cancel_rx.changed() => *cancel_rx.borrow(),
    }
}
