use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use mgo_backends::{
    PEER_ACTION_AAD, PEER_ACTION_RESP_AAD, PEER_AUDIT_AAD, PEER_OBSERVE_AAD, RemotePeerBackend,
    build_live_backends, build_mock_backends_with_count, macos_accessibility_trusted,
};
use mgo_core::{
    AccountBindingRequest, AccountSlotStatus, AccountSlotsResponse, Action, ActionOutcome,
    AndroidHostProbeInput, ApprovalRequiredInfo, ApprovalToken, AuditJournal, AuditReport,
    BackendError, CompositeBackend, ConnectionState, ControlBackend, ControlOwner,
    DEFAULT_DISCOVERY_STALE_TTL_MS, DEFAULT_MOBILE_SYNC_TTL_MS, DYNAMIC_READINESS_SCHEMA_VERSION,
    DaemonMetrics, DesktopHostProbeInput, DeviceAccountSlot, DeviceDescriptor,
    DeviceReadinessSummary, DiscoveredPeer, DynamicReadinessStep, EffectEvidence, EffectVerdict,
    EffectVerifyConfig, ErrorCode, FleetReadinessReport, HarmonyHostProbeInput, HighRiskPolicy,
    HumanInputEvent, IosHostProbeInput, LAN_DISCOVERY_MULTICAST_ADDR, LAN_DISCOVERY_PORT,
    MAX_MOBILE_SYNC_PAYLOAD_BYTES, MgoNodeInfo, MobileReadinessReport, MobileSyncResponse,
    NodeBeacon, ObserveSnapshot, PairConfirmOptions, PeerAccessScope, PeerChallenge,
    PeerPublicView, PeerRegistry, PendingApproval, Platform, ReadinessStage, SessionManager,
    SessionTelemetry, SessionView, StepActionHint, StepActor, StepStatus, TargetKind,
    WS_HUMAN_INPUT_REASON, encode_rgba_to_png, evaluate_android_dynamic_readiness,
    evaluate_desktop_dynamic_readiness, evaluate_harmonyos_dynamic_readiness,
    evaluate_ios_dynamic_readiness, hex_decode, hex_encode, ios_account_isolation_key, now_ms,
    open_peer_envelope, random_bytes_32, seal_peer_envelope, validate_account_label,
    validate_readiness_device_id, validate_team_id, verify_frame_effect,
};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};
use uuid::Uuid;

const MIRROR_UI_HTML: &str = include_str!("../../../apps/mirror-ui/index.html");

/// Env var overriding the transient mirror WS human-input idle auto-release timeout (ms).
pub const ENV_WS_HUMAN_IDLE_RELEASE_MS: &str = "MGO_WS_HUMAN_IDLE_RELEASE_MS";
/// Default idle auto-release timeout (5 seconds) after transient mirror WS human input.
pub const DEFAULT_WS_HUMAN_IDLE_RELEASE_MS: u64 = 5_000;
/// Lower safety bound for `MGO_WS_HUMAN_IDLE_RELEASE_MS` (50ms).
pub const MIN_WS_HUMAN_IDLE_RELEASE_MS: u64 = 50;
/// Upper safety bound for `MGO_WS_HUMAN_IDLE_RELEASE_MS` (5 minutes).
pub const MAX_WS_HUMAN_IDLE_RELEASE_MS: u64 = 300_000;

/// Parses and clamps an optional `MGO_WS_HUMAN_IDLE_RELEASE_MS` string value.
pub fn parse_ws_human_idle_release_ms(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .map(|ms| ms.clamp(MIN_WS_HUMAN_IDLE_RELEASE_MS, MAX_WS_HUMAN_IDLE_RELEASE_MS))
        .unwrap_or(DEFAULT_WS_HUMAN_IDLE_RELEASE_MS)
}

/// Resolves the mirror WS human-input idle auto-release timeout from `MGO_WS_HUMAN_IDLE_RELEASE_MS`
/// (clamped to `50ms..=300_000ms`, default `5_000ms`).
pub fn resolve_ws_human_idle_release_ms() -> u64 {
    parse_ws_human_idle_release_ms(std::env::var(ENV_WS_HUMAN_IDLE_RELEASE_MS).ok().as_deref())
}

fn is_ws_human_owned(owner: &ControlOwner) -> bool {
    matches!(owner, ControlOwner::Human { reason, .. } if reason == WS_HUMAN_INPUT_REASON)
}

/// Configuration for UDP LAN auto-discovery beacons (`NodeBeacon`).
#[derive(Debug, Clone)]
pub struct LanDiscoveryConfig {
    pub bind_addr: SocketAddr,
    pub target_addr: SocketAddr,
    pub multicast_group: Option<Ipv4Addr>,
    pub advertise_peer_addr: String,
    pub interval_ms: u64,
    pub stale_ttl_ms: u64,
}

impl LanDiscoveryConfig {
    /// Production LAN multicast configuration (`239.255.173.20:17321`).
    pub fn lan_multicast(advertise_peer_addr: impl Into<String>) -> Self {
        Self {
            bind_addr: SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, LAN_DISCOVERY_PORT)),
            target_addr: SocketAddr::V4(SocketAddrV4::new(
                LAN_DISCOVERY_MULTICAST_ADDR,
                LAN_DISCOVERY_PORT,
            )),
            multicast_group: Some(LAN_DISCOVERY_MULTICAST_ADDR),
            advertise_peer_addr: advertise_peer_addr.into(),
            interval_ms: 1_500,
            stale_ttl_ms: DEFAULT_DISCOVERY_STALE_TTL_MS,
        }
    }

    /// Deterministic loopback UDP beacon config for automated tests (no multicast routing required).
    pub fn loopback_unicast(
        bind_addr: SocketAddr,
        target_addr: SocketAddr,
        advertise_peer_addr: impl Into<String>,
    ) -> Self {
        Self {
            bind_addr,
            target_addr,
            multicast_group: None,
            advertise_peer_addr: advertise_peer_addr.into(),
            interval_ms: 100,
            stale_ttl_ms: DEFAULT_DISCOVERY_STALE_TTL_MS,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub bind_addr: SocketAddr,
    pub mock: bool,
    pub mock_devices: usize,
    pub node_id: Option<String>,
    pub node_name: String,
    pub audit_path: Option<PathBuf>,
    /// Optional peer mesh listener address (e.g. `0.0.0.0:17321` or `127.0.0.1:0`).
    /// Serves ONLY authenticated peer routes; enables LAN UDP discovery by default unless disabled.
    pub peer_bind_addr: Option<SocketAddr>,
    /// Explicit LAN UDP discovery configuration (overrides default when `peer_bind_addr` is set).
    pub lan_discovery: Option<LanDiscoveryConfig>,
    /// Disables automatic LAN UDP discovery even when `peer_bind_addr` is set.
    pub disable_lan_discovery: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 17320)),
            mock: false,
            mock_devices: 2,
            node_id: None,
            node_name: "mgo-local".into(),
            audit_path: None,
            peer_bind_addr: None,
            lan_discovery: None,
            disable_lan_discovery: false,
        }
    }
}

/// Summary returned by [`AppState::shutdown`] and [`RunningDaemon::shutdown_with_report`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownReport {
    pub streams_stopped: usize,
    pub sessions_closed: usize,
    pub already_shut_down: bool,
}

/// Default live readiness discovery cache TTL (1.5s) so `GET /api/v2/readiness` polls stay <1ms.
pub const DEFAULT_READINESS_CACHE_TTL_MS: u64 = 1_500;
/// Maximum number of tracked mobile sync reports or account slots kept in daemon memory.
const MAX_READINESS_TRACKED_DEVICES: usize = 128;
/// Maximum payload bytes accepted by `POST /api/v2/readiness/{device_id}/account-binding`.
const MAX_ACCOUNT_BINDING_PAYLOAD_BYTES: usize = 4 * 1024;
/// Route-level Axum body limit (64 KiB) on readiness write endpoints so oversized HTTP bodies
/// are rejected before buffering/JSON parsing.
const READINESS_ROUTE_BODY_LIMIT_BYTES: usize = 64 * 1024;

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
}

/// Strictly read-only macOS Screen Recording TCC probe (`CGPreflightScreenCaptureAccess`).
/// Never prompts the user and executes in <1ms.
pub fn macos_screen_recording_granted() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { CGPreflightScreenCaptureAccess() }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

#[derive(Debug, Clone)]
struct StoredMobileSync {
    report: MobileReadinessReport,
    synced_at: Instant,
}

#[derive(Debug, Clone)]
struct StoredAccountSlot {
    slot: DeviceAccountSlot,
    updated_at: Instant,
}

type ReadinessFleetCache = Arc<tokio::sync::RwLock<Option<(Instant, Vec<DeviceDescriptor>)>>>;

/// Alias for [`AppState`] representing the full daemon runtime state.
pub type DaemonState = AppState;

#[derive(Clone)]
pub struct AppState {
    pub node_info: MgoNodeInfo,
    pub backend: Arc<CompositeBackend>,
    pub sessions: Arc<SessionManager>,
    pub policy: Arc<HighRiskPolicy>,
    pub audit: Arc<AuditJournal>,
    pub peers: Arc<PeerRegistry>,
    pub verify_cfg: EffectVerifyConfig,
    ws_human_idle_release_ms: u64,
    started_at: Instant,
    active_mirror_streams: Arc<AtomicUsize>,
    active_device_mirror_streams: Arc<Mutex<HashMap<String, usize>>>,
    device_descriptors: Arc<Mutex<HashMap<String, (Instant, DeviceDescriptor)>>>,
    readiness_fleet_cache: ReadinessFleetCache,
    readiness_cache_ttl: Duration,
    mobile_readiness_sync: Arc<Mutex<HashMap<String, StoredMobileSync>>>,
    mobile_sync_ttl: Duration,
    account_slots: Arc<Mutex<HashMap<String, StoredAccountSlot>>>,
    last_discovered_device_ids: Arc<Mutex<HashSet<String>>>,
    state_events_tx: broadcast::Sender<String>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    shutdown_completed: Arc<AtomicBool>,
}

struct ActiveStreamGuard {
    state: AppState,
    device_id: String,
    session_id: Uuid,
}

impl ActiveStreamGuard {
    fn enter(state: AppState, device_id: String, session_id: Uuid) -> Self {
        state.active_mirror_streams.fetch_add(1, Ordering::SeqCst);
        {
            let mut map = state
                .active_device_mirror_streams
                .lock()
                .expect("device mirror stream map lock");
            *map.entry(device_id.clone()).or_insert(0) += 1;
        }
        Self {
            state,
            device_id,
            session_id,
        }
    }
}

impl Drop for ActiveStreamGuard {
    fn drop(&mut self) {
        self.state
            .active_mirror_streams
            .fetch_sub(1, Ordering::SeqCst);
        let remaining = {
            let mut map = self
                .state
                .active_device_mirror_streams
                .lock()
                .expect("device mirror stream map lock");
            if let Some(count) = map.get_mut(&self.device_id) {
                *count = count.saturating_sub(1);
                let rem = *count;
                if rem == 0 {
                    map.remove(&self.device_id);
                }
                rem
            } else {
                0
            }
        };
        if remaining == 0 {
            if let Some(released) = self
                .state
                .sessions
                .release_device_ws_human_if_idle(&self.device_id, 0)
            {
                self.state.audit_simple(
                    Some(self.session_id),
                    &self.device_id,
                    "human",
                    "ws_human_idle_release",
                    released.fence_epoch,
                    "ws_disconnect_released_to_idle",
                    released.is_mock,
                );
                self.state.notify_device_state_changed(&self.device_id);
            }
        } else {
            // Notify surviving mirror WS(s) on this device so they re-arm their idle timer
            // if this disconnecting socket was the one holding `pointer_down` or the timer.
            self.state.notify_device_state_changed(&self.device_id);
        }
    }
}

impl AppState {
    /// Overrides the transient WS human-input idle auto-release timeout (clamped to `50..=300_000`ms).
    /// Useful for deterministic tests without mutating process-wide environment variables.
    pub fn with_ws_human_idle_release_ms(mut self, ms: u64) -> Self {
        self.ws_human_idle_release_ms =
            ms.clamp(MIN_WS_HUMAN_IDLE_RELEASE_MS, MAX_WS_HUMAN_IDLE_RELEASE_MS);
        self
    }

    /// Active idle auto-release timeout (ms) for transient mirror WS human input.
    pub fn ws_human_idle_release_ms(&self) -> u64 {
        self.ws_human_idle_release_ms
    }

    /// Overrides the mobile readiness sync TTL (useful for deterministic eviction tests).
    pub fn with_mobile_sync_ttl(mut self, ttl: Duration) -> Self {
        self.mobile_sync_ttl = ttl;
        self
    }

    /// Overrides the live fleet readiness discovery cache TTL.
    pub fn with_readiness_cache_ttl(mut self, ttl: Duration) -> Self {
        self.readiness_cache_ttl = ttl;
        self
    }

    /// Subscribes to device-scoped control-owner state change notifications (`device_id`).
    pub fn subscribe_state_events(&self) -> broadcast::Receiver<String> {
        self.state_events_tx.subscribe()
    }

    /// Broadcasts that a control-owner transition occurred on `device_id`.
    pub fn notify_device_state_changed(&self, device_id: &str) {
        let _ = self.state_events_tx.send(device_id.to_string());
    }

    /// Number of currently active WebSocket mirror stream connections.
    pub fn active_mirror_streams(&self) -> usize {
        self.active_mirror_streams.load(Ordering::SeqCst)
    }

    fn has_active_device_mirror_stream(&self, device_id: &str) -> bool {
        self.active_device_mirror_streams
            .lock()
            .expect("device mirror stream map lock")
            .get(device_id)
            .copied()
            .unwrap_or(0)
            > 0
    }

    fn cache_device_descriptor(&self, dev: &DeviceDescriptor) {
        let mut cache = self
            .device_descriptors
            .lock()
            .expect("device descriptor cache lock");
        cache.insert(dev.id.clone(), (Instant::now(), dev.clone()));
    }

    fn cache_device_descriptors(&self, devices: &[DeviceDescriptor]) {
        let now = Instant::now();
        let mut cache = self
            .device_descriptors
            .lock()
            .expect("device descriptor cache lock");
        for dev in devices {
            cache.insert(dev.id.clone(), (now, dev.clone()));
        }
    }

    fn cached_device_descriptor(&self, device_id: &str) -> Option<DeviceDescriptor> {
        const DEVICE_CAPABILITY_CACHE_TTL: Duration = Duration::from_secs(5);
        let cache = self
            .device_descriptors
            .lock()
            .expect("device descriptor cache lock");
        cache.get(device_id).and_then(|(seen_at, dev)| {
            (seen_at.elapsed() <= DEVICE_CAPABILITY_CACHE_TTL).then(|| dev.clone())
        })
    }

    /// Collects a real-time, redacted observability snapshot of daemon uptime, audit stats,
    /// pending approvals, WS mirror clients, and per-session telemetry.
    pub fn metrics(&self) -> DaemonMetrics {
        let sessions = self.sessions.list_session_metrics();
        DaemonMetrics {
            uptime_ms: self.started_at.elapsed().as_millis() as u64,
            is_mock: self.node_info.is_mock,
            active_sessions: sessions.len(),
            total_ws_mirror_clients: self.active_mirror_streams(),
            pending_approvals: self.policy.pending_count(),
            audit: self.audit.metrics(),
            sessions,
        }
    }

    /// Subscribes to the daemon-wide graceful shutdown watch channel.
    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Returns `true` once graceful shutdown has been signaled.
    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// Signals all HTTP listeners, LAN discovery beacons, and active WebSocket streams
    /// to begin graceful shutdown immediately.
    pub fn signal_shutdown(&self) {
        self.shutdown_tx.send_replace(true);
    }

    /// Cleanly stops every active backend stream across all sessions and child backends
    /// (e.g. `mgo-ios-capture`, `scrcpy`, `remote_peer` AEAD relays, `harmonyos`, desktop, mock).
    pub async fn shutdown_all_streams(&self) -> usize {
        self.signal_shutdown();
        let stopped = self.backend.shutdown_all_streams().await;
        let session_devices: HashSet<String> = self
            .sessions
            .list_sessions()
            .into_iter()
            .map(|v| v.device_id)
            .collect();
        for device_id in session_devices {
            let _ = self.backend.stop_stream(&device_id).await;
        }
        stopped
    }

    /// Performs idempotent graceful teardown of daemon state: signals shutdown to all
    /// listeners/streams/beacons, stops every active backend stream, closes all active
    /// sessions, records a redacted `daemon_shutdown` audit entry, and flushes the audit log.
    pub async fn shutdown(&self) -> ShutdownReport {
        self.signal_shutdown();
        let streams_stopped = self.shutdown_all_streams().await;
        let closed_sessions = self.sessions.close_all_sessions();
        let sessions_closed = closed_sessions.len();
        for v in closed_sessions {
            self.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "system",
                "session_close",
                v.fence_epoch,
                "daemon_shutdown",
                v.is_mock,
            );
        }
        let already_shut_down = self.shutdown_completed.swap(true, Ordering::SeqCst);
        if !already_shut_down {
            self.audit_simple(
                None,
                &self.node_info.node_id,
                "system",
                "daemon_shutdown",
                0,
                format!("streams_stopped={streams_stopped},sessions_closed={sessions_closed}"),
                self.node_info.is_mock,
            );
        }
        self.audit.flush();
        ShutdownReport {
            streams_stopped,
            sessions_closed,
            already_shut_down,
        }
    }

    pub fn from_config(cfg: &DaemonConfig) -> Self {
        let node_id = cfg
            .node_id
            .clone()
            .unwrap_or_else(|| format!("node-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let peers = Arc::new(PeerRegistry::new());
        let backend = Arc::new(if cfg.mock {
            build_mock_backends_with_count(&node_id, Arc::clone(&peers), cfg.mock_devices)
        } else {
            build_live_backends(&node_id, Arc::clone(&peers))
        });
        Self::from_config_with_parts(cfg, node_id, peers, backend)
    }

    pub fn from_config_with_parts(
        cfg: &DaemonConfig,
        node_id: String,
        peers: Arc<PeerRegistry>,
        backend: Arc<CompositeBackend>,
    ) -> Self {
        let audit = Arc::new(match &cfg.audit_path {
            Some(path) => AuditJournal::open_jsonl(path),
            None => AuditJournal::in_memory(),
        });
        let (shutdown_tx, _) = watch::channel(false);
        let (state_events_tx, _) = broadcast::channel(256);
        Self {
            node_info: MgoNodeInfo {
                node_id,
                node_name: cfg.node_name.clone(),
                platform: Platform::current_host(),
                version: env!("CARGO_PKG_VERSION").into(),
                is_mock: cfg.mock,
            },
            backend,
            sessions: Arc::new(SessionManager::new()),
            policy: Arc::new(HighRiskPolicy::default()),
            audit,
            peers,
            verify_cfg: EffectVerifyConfig::default(),
            ws_human_idle_release_ms: resolve_ws_human_idle_release_ms(),
            started_at: Instant::now(),
            active_mirror_streams: Arc::new(AtomicUsize::new(0)),
            active_device_mirror_streams: Arc::new(Mutex::new(HashMap::new())),
            device_descriptors: Arc::new(Mutex::new(HashMap::new())),
            readiness_fleet_cache: Arc::new(tokio::sync::RwLock::new(None)),
            readiness_cache_ttl: Duration::from_millis(DEFAULT_READINESS_CACHE_TTL_MS),
            mobile_readiness_sync: Arc::new(Mutex::new(HashMap::new())),
            mobile_sync_ttl: Duration::from_millis(DEFAULT_MOBILE_SYNC_TTL_MS),
            account_slots: Arc::new(Mutex::new(HashMap::new())),
            last_discovered_device_ids: Arc::new(Mutex::new(HashSet::new())),
            state_events_tx,
            shutdown_tx: Arc::new(shutdown_tx),
            shutdown_completed: Arc::new(AtomicBool::new(false)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_simple(
        &self,
        sid: Option<Uuid>,
        dev: &str,
        actor: &str,
        ev: &str,
        fence: u64,
        summary: impl Into<String>,
        is_mock: bool,
    ) {
        self.audit.record(
            sid, dev, actor, ev, fence, None, None, None, summary, is_mock,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_action(
        &self,
        sid: Option<Uuid>,
        dev: &str,
        actor: &str,
        ev: &str,
        fence: u64,
        op: Option<Uuid>,
        act: &Action,
        summary: impl Into<String>,
        is_mock: bool,
    ) {
        self.audit.record(
            sid,
            dev,
            actor,
            ev,
            fence,
            op,
            Some(act.kind_name().into()),
            Some(act.payload_sha256()),
            summary,
            is_mock,
        );
    }
}

/// Awaits an OS graceful shutdown signal: `Ctrl+C` (`SIGINT`) on all platforms
/// plus `SIGTERM` on Unix systems.
pub async fn wait_for_shutdown_signal() -> Result<&'static str, String> {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .map_err(|e| format!("failed to listen for Ctrl+C: {e}"))?;
        Ok::<&'static str, String>("SIGINT")
    };

    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())
            .map_err(|e| format!("failed to listen for SIGTERM: {e}"))?;
        tokio::select! {
            res = ctrl_c => res,
            _ = terminate.recv() => Ok("SIGTERM"),
        }
    }

    #[cfg(not(unix))]
    {
        ctrl_c.await
    }
}

pub struct RunningDaemon {
    pub addr: SocketAddr,
    pub peer_addr: Option<SocketAddr>,
    pub state: AppState,
    joins: Vec<tokio::task::JoinHandle<()>>,
}

impl RunningDaemon {
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn peer_base_url(&self) -> Option<String> {
        self.peer_addr.map(|a| format!("http://{a}"))
    }

    /// Gracefully drains HTTP/peer listeners, stops LAN discovery beacons and active WS
    /// mirror connections, stops all backend streams, closes all sessions, and flushes audit.
    pub async fn shutdown_with_report(mut self) -> ShutdownReport {
        self.state.signal_shutdown();
        for join in self.joins.drain(..) {
            let _ = join.await;
        }
        self.state.shutdown().await
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown_with_report().await;
    }
}

pub async fn start_daemon(cfg: DaemonConfig) -> Result<RunningDaemon, String> {
    let state = AppState::from_config(&cfg);
    start_daemon_with_state(cfg, state).await
}

pub async fn start_daemon_with_state(
    cfg: DaemonConfig,
    state: AppState,
) -> Result<RunningDaemon, String> {
    if !cfg.bind_addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback bind address {}; mgo-daemon is loopback-only",
            cfg.bind_addr
        ));
    }
    let listener = TcpListener::bind(cfg.bind_addr)
        .await
        .map_err(|e| format!("bind failed: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let mut shutdown_rx = state.subscribe_shutdown();
    let mut joins = Vec::new();

    let router = build_router(state.clone());
    joins.push(tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.wait_for(|v| *v).await;
            })
            .await
        {
            warn!(error = %e, "daemon server exited with error");
        }
    }));

    // Optional dedicated peer mesh listener (`--peer-bind`), serving ONLY peer routes.
    let peer_addr = if let Some(peer_bind) = cfg.peer_bind_addr {
        let peer_listener = TcpListener::bind(peer_bind)
            .await
            .map_err(|e| format!("peer bind {peer_bind} failed: {e}"))?;
        let actual_peer_addr = peer_listener.local_addr().map_err(|e| e.to_string())?;
        let mut peer_shutdown = state.subscribe_shutdown();
        let peer_router = build_peer_router(state.clone());
        joins.push(tokio::spawn(async move {
            if let Err(e) = axum::serve(peer_listener, peer_router)
                .with_graceful_shutdown(async move {
                    let _ = peer_shutdown.wait_for(|v| *v).await;
                })
                .await
            {
                warn!(error = %e, "peer mesh server exited with error");
            }
        }));
        info!(peer_addr = %actual_peer_addr, node_id = %state.node_info.node_id, "mgo-daemon peer listener active");
        Some(actual_peer_addr)
    } else {
        None
    };

    // Opt-in LAN auto-discovery UDP beacon (default on when `--peer-bind` is set, disabled in unit tests unless configured).
    let discovery_cfg = if let Some(explicit) = cfg.lan_discovery.clone() {
        Some(explicit)
    } else if !cfg.disable_lan_discovery
        && let Some(pa) = peer_addr
    {
        let advertise = resolve_advertised_peer_url(pa, detect_lan_ipv4());
        Some(LanDiscoveryConfig::lan_multicast(advertise))
    } else {
        None
    };

    if let Some(dcfg) = discovery_cfg {
        match spawn_lan_discovery(dcfg, state.clone(), state.subscribe_shutdown()) {
            Ok(handle) => joins.push(handle),
            Err(err) => {
                warn!(error = %err, "LAN UDP auto-discovery could not bind; continuing without beacons");
            }
        }
    }

    info!(addr = %addr, mock = cfg.mock, node_id = %state.node_info.node_id, "mgo-daemon listening");
    Ok(RunningDaemon {
        addr,
        peer_addr,
        state,
        joins,
    })
}

/// Determines the host's primary non-loopback LAN IPv4 address using a zero-packet OS UDP
/// routing table lookup (no packets leave the host).
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((Ipv4Addr::new(192, 0, 2, 1), 80)).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Resolves the advertised peer URL for LAN auto-discovery beacons.
/// When `--peer-bind` is wildcard (`0.0.0.0:<port>` or `[::]:<port>`), uses the host's
/// non-loopback LAN IPv4 address instead of unreachable `127.0.0.1`, falling back to
/// `peer_addr` only if offline/loopback-only.
pub fn resolve_advertised_peer_url(
    peer_addr: SocketAddr,
    detected_lan_ip: Option<Ipv4Addr>,
) -> String {
    if peer_addr.ip().is_unspecified() {
        if let Some(lan_ip) = detected_lan_ip.filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        {
            return format!("http://{lan_ip}:{}", peer_addr.port());
        }
        return format!("http://{peer_addr}");
    }
    format!("http://{peer_addr}")
}

fn spawn_lan_discovery(
    cfg: LanDiscoveryConfig,
    state: AppState,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|e| format!("udp socket create failed: {e}"))?;
    sock.set_reuse_address(true)
        .map_err(|e| format!("SO_REUSEADDR failed: {e}"))?;
    #[cfg(unix)]
    let _ = sock.set_reuse_port(true);
    sock.set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;
    sock.bind(&cfg.bind_addr.into())
        .map_err(|e| format!("udp bind {} failed: {e}", cfg.bind_addr))?;

    if let Some(group) = cfg.multicast_group {
        let _ = sock.set_multicast_loop_v4(true);
        let _ = sock.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED);
    }

    let std_udp: std::net::UdpSocket = sock.into();
    let udp = UdpSocket::from_std(std_udp).map_err(|e| format!("tokio udp wrap failed: {e}"))?;

    Ok(tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_millis(cfg.interval_ms.max(50)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut buf = [0u8; 4096];

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                biased;
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let beacon = state.peers.sign_beacon(
                        state.node_info.node_id.clone(),
                        state.node_info.node_name.clone(),
                        state.node_info.platform,
                        cfg.advertise_peer_addr.clone(),
                    );
                    if let Ok(bytes) = serde_json::to_vec(&beacon) {
                        let _ = udp.send_to(&bytes, cfg.target_addr).await;
                    }
                }
                recv = udp.recv_from(&mut buf) => {
                    if let Ok((len, src)) = recv
                        && let Ok(beacon) = serde_json::from_slice::<NodeBeacon>(&buf[..len])
                    {
                        match state.peers.record_discovered_beacon(
                            &state.node_info.node_id,
                            beacon,
                            Some(src.to_string()),
                        ) {
                            Ok(true) => debug!(from = %src, "discovered LAN peer beacon"),
                            Ok(false) => {}
                            Err(err) => debug!(from = %src, error = %err, "ignored invalid LAN beacon"),
                        }
                    }
                }
            }
        }
    }))
}

/// Router exposed on optional `--peer-bind` listener: ONLY peer pairing confirmation and
/// HMAC-authenticated/AEAD-encrypted remote mesh routes (never unauthenticated local control).
pub fn build_peer_router(state: AppState) -> Router {
    Router::new()
        .route("/api/v2/peer/pair/confirm", post(peer_pair_confirm))
        .route("/api/v2/peer/remote/devices", get(peer_remote_devices))
        .route("/api/v2/peer/remote/action", post(peer_remote_action))
        .route(
            "/api/v2/peer/remote/observe/{device_id}",
            get(peer_remote_observe),
        )
        .route("/api/v2/peer/remote/audit", get(peer_remote_audit))
        .route(
            "/ws/v2/peer/remote/mirror/{device_id}",
            get(ws_peer_remote_mirror),
        )
        .with_state(state)
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(MIRROR_UI_HTML) }))
        .route("/api/v2/health", get(health))
        .route("/api/v2/metrics", get(get_metrics))
        .route("/api/v2/devices", get(list_devices))
        .route("/api/v2/readiness", get(get_readiness))
        .route("/api/v2/readiness/accounts", get(get_readiness_accounts))
        .route(
            "/api/v2/readiness/{device_id}/mobile-sync",
            post(post_mobile_readiness_sync)
                .layer(DefaultBodyLimit::max(READINESS_ROUTE_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/v2/readiness/{device_id}/account-binding",
            post(post_account_binding)
                .layer(DefaultBodyLimit::max(READINESS_ROUTE_BODY_LIMIT_BYTES)),
        )
        .route("/api/v2/sessions", post(create_session).get(list_sessions))
        .route(
            "/api/v2/sessions/{id}",
            get(get_session).delete(delete_session),
        )
        .route("/api/v2/sessions/{id}/human/takeover", post(human_takeover))
        .route("/api/v2/sessions/{id}/human/release", post(human_release))
        .route("/api/v2/sessions/{id}/human/input", post(human_input))
        .route("/api/v2/sessions/{id}/human/approve", post(human_approve))
        .route(
            "/api/v2/sessions/{id}/approvals/pending",
            get(list_session_pending_approvals),
        )
        .route("/api/v2/approvals/pending", get(list_pending_approvals))
        .route(
            "/api/v2/approvals/{pending_id}/approve",
            post(approve_pending_approval),
        )
        .route(
            "/api/v2/approvals/pending/{pending_id}",
            delete(dismiss_pending_approval),
        )
        .route("/api/v2/sessions/{id}/ai/acquire", post(ai_acquire))
        .route("/api/v2/sessions/{id}/ai/action", post(ai_action))
        .route("/api/v2/sessions/{id}/observe", get(observe_session))
        .route("/api/v2/audit", get(get_audit))
        .route("/api/v2/peer/discovered", get(peer_discovered))
        .route("/api/v2/peer/pair/init", post(peer_pair_init))
        .route("/api/v2/peer/pair/confirm", post(peer_pair_confirm))
        .route("/api/v2/peer/register", post(peer_register_confirmed))
        .route("/api/v2/peer/authorize", post(peer_authorize))
        .route("/api/v2/peer/peers", get(peer_list))
        .route(
            "/api/v2/peer/peers/{peer_id}/audit",
            get(peer_fetch_remote_audit),
        )
        .route("/api/v2/peer/revoke", post(peer_revoke))
        .route("/api/v2/peer/remote/devices", get(peer_remote_devices))
        .route("/api/v2/peer/remote/action", post(peer_remote_action))
        .route(
            "/api/v2/peer/remote/observe/{device_id}",
            get(peer_remote_observe),
        )
        .route("/api/v2/peer/remote/audit", get(peer_remote_audit))
        .route(
            "/ws/v2/peer/remote/mirror/{device_id}",
            get(ws_peer_remote_mirror),
        )
        .route("/ws/v2/sessions/{id}/mirror", get(ws_mirror))
        .with_state(state)
}

#[derive(Debug, Serialize)]
struct ApiError {
    code: ErrorCode,
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval: Option<ApprovalRequiredInfo>,
}

fn error_code_str(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::HumanControlActive => "HUMAN_CONTROL_ACTIVE",
        ErrorCode::StaleFence => "STALE_FENCE",
        ErrorCode::OperationInFlight => "OPERATION_IN_FLIGHT",
        ErrorCode::LeaseRequired => "LEASE_REQUIRED",
        ErrorCode::ApprovalRequired => "APPROVAL_REQUIRED",
        ErrorCode::DeviceUnauthorized => "DEVICE_UNAUTHORIZED",
        ErrorCode::DeviceUnavailable => "DEVICE_UNAVAILABLE",
        ErrorCode::PeerNotPaired => "PEER_NOT_PAIRED",
        ErrorCode::PeerNotAuthorized => "PEER_NOT_AUTHORIZED",
        ErrorCode::PeerRevoked => "PEER_REVOKED",
        ErrorCode::InvalidInput => "INVALID_INPUT",
        ErrorCode::NotFound => "NOT_FOUND",
        ErrorCode::Internal => "INTERNAL",
    }
}

/// Derives a concise, actionable remediation hint for common device permission / runner failures
/// without echoing free-text user payloads or secrets.
pub fn remediation_hint_for_error(code: ErrorCode, message: &str) -> Option<String> {
    let lower = message.to_ascii_lowercase();
    if lower.contains("xcuitest") || lower.contains("usbmuxd") || lower.contains("ios runner") {
        return Some(
            "Start the Apple XCUITest runner on this iPhone (xcodebuild test-without-building for ios-runner/MgoRunner.xcodeproj on port 8187) or set MGO_IOS_RUNNER_URL."
                .to_string(),
        );
    }
    if lower.contains("inject_events")
        || lower.contains("securityexception")
        || lower.contains("permission monitoring")
        || lower.contains("security settings")
    {
        return Some(
            "Enable 'Disable permission monitoring' (OPPO/OnePlus/Realme ColorOS) or 'USB debugging (Security Settings)' (Xiaomi MIUI/HyperOS, Vivo OriginOS) in Android Developer Options."
                .to_string(),
        );
    }
    if code == ErrorCode::DeviceUnauthorized || lower.contains("unauthorized") {
        if lower.contains("accessibility") || lower.contains("tcc") {
            return Some(
                "Grant Accessibility permission to mgo in macOS System Settings -> Privacy & Security -> Accessibility."
                    .to_string(),
            );
        }
        return Some(
            "Unlock the device and accept the USB debugging / computer trust authorization prompt."
                .to_string(),
        );
    }
    if lower.contains("scrcpy control socket is closed")
        || lower.contains("timed out waiting for scrcpy")
    {
        return Some(
            "Reconnect the USB cable or restart the mirror stream so scrcpy-server re-establishes its control channel."
                .to_string(),
        );
    }
    if lower.contains("iphone mirroring") || lower.contains("quicktime player") {
        return Some(
            "Quit iPhone Mirroring or QuickTime Player so macOS CoreMediaIO can attach exclusively to the USB iPhone."
                .to_string(),
        );
    }
    None
}

fn err_resp(code: ErrorCode, msg: impl Into<String>) -> axum::response::Response {
    let error = msg.into();
    let hint = remediation_hint_for_error(code, &error);
    (
        code_to_status(code),
        Json(ApiError {
            code,
            error,
            hint,
            approval_id: None,
            approval: None,
        }),
    )
        .into_response()
}

fn encrypted_approval_required_resp(
    shared_key: &[u8; 32],
    reason: impl Into<String>,
    approval: Option<ApprovalRequiredInfo>,
) -> axum::response::Response {
    let payload = ApiError {
        code: ErrorCode::ApprovalRequired,
        error: reason.into(),
        hint: None,
        approval_id: approval.as_ref().map(|a| a.approval_id),
        approval,
    };
    encrypted_peer_json_response(
        StatusCode::FORBIDDEN,
        shared_key,
        PEER_ACTION_RESP_AAD,
        &payload,
    )
}

fn code_to_status(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::HumanControlActive | ErrorCode::StaleFence | ErrorCode::OperationInFlight => {
            StatusCode::CONFLICT
        }
        ErrorCode::LeaseRequired
        | ErrorCode::ApprovalRequired
        | ErrorCode::DeviceUnauthorized
        | ErrorCode::PeerNotPaired
        | ErrorCode::PeerNotAuthorized
        | ErrorCode::PeerRevoked => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::DeviceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn outcome_tag(o: &ActionOutcome) -> String {
    match o {
        ActionOutcome::Sent {
            verified_effect, ..
        } => format!("sent:{verified_effect:?}"),
        ActionOutcome::NotSent { code, .. } => format!("not_sent:{code:?}"),
        ActionOutcome::OutcomeUnknown { .. } => "outcome_unknown:sealed".into(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_and_verify(
    st: &AppState,
    device_id: &str,
    action: &Action,
    app_id: Option<&str>,
    approval_token: Option<&ApprovalToken>,
    simulate_unknown: bool,
    ai_guard: Option<(Uuid, Uuid, u64)>,
) -> (ActionOutcome, Option<ApprovalRequiredInfo>) {
    let before = st.backend.latest_rgba(device_id).await.ok();

    // Close the TOCTOU window: re-validate control right AFTER awaiting `latest_rgba`
    // and immediately BEFORE dispatching `execute_action`.
    if let Some((session_id, lease_id, expected_fence)) = ai_guard {
        if let Err(e) = st
            .sessions
            .validate_ai_control(session_id, lease_id, expected_fence)
        {
            return (
                ActionOutcome::NotSent {
                    code: e.code,
                    reason: e.message,
                },
                None,
            );
        }
    } else if let Err(e) = st.sessions.assert_not_human_controlled(device_id) {
        return (
            ActionOutcome::NotSent {
                code: e.code,
                reason: e.message,
            },
            None,
        );
    }

    let started_ms = now_ms();
    match st
        .backend
        .execute_action_with_approval(device_id, action, app_id, approval_token, simulate_unknown)
        .await
    {
        Ok(exec) if exec.unknown_outcome => (
            ActionOutcome::OutcomeUnknown {
                reason: exec.detail,
            },
            None,
        ),
        Ok(exec) => {
            let after = st
                .backend
                .fresh_rgba_after(device_id, started_ms)
                .await
                .ok();
            let evidence = match (before.as_ref(), after.as_ref()) {
                (Some(b), Some(a)) => verify_frame_effect(b, a, started_ms, &st.verify_cfg),
                _ => EffectEvidence {
                    verdict: EffectVerdict::Skipped,
                    before_age_ms: 0,
                    changed_pixels: 0,
                    cluster_pixels: 0,
                    cluster_bbox: None,
                    ignored_top_rows: st.verify_cfg.ignore_top_rows,
                    ignored_bottom_rows: st.verify_cfg.ignore_bottom_rows,
                    reason: format!("effect verification skipped ({})", exec.detail),
                },
            };
            (
                ActionOutcome::Sent {
                    verified_effect: evidence.verdict,
                    evidence,
                },
                None,
            )
        }
        Err(err) => {
            let code = err.error_code();
            let approval_info = err.approval_info().cloned();
            let reason = match &err {
                BackendError::ApprovalRequired { reason, .. } => reason.clone(),
                BackendError::Peer(_, msg) => msg.clone(),
                other => other.to_string(),
            };
            (ActionOutcome::NotSent { code, reason }, approval_info)
        }
    }
}

async fn health(State(st): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "node": st.node_info,
        "active_sessions": st.sessions.list_sessions().len(),
        "active_mirror_streams": st.active_mirror_streams(),
        "paired_peers": st.peers.list_peers().len(),
        "timestamp_ms": now_ms(),
    }))
}

async fn get_metrics(State(st): State<AppState>) -> Json<DaemonMetrics> {
    Json(st.metrics())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DevicesResponse {
    pub node: MgoNodeInfo,
    pub devices: Vec<DeviceDescriptor>,
}

async fn list_devices(State(st): State<AppState>) -> Json<DevicesResponse> {
    let devices = st.backend.discover_all().await;
    st.cache_device_descriptors(&devices);
    st.update_readiness_fleet_cache(&devices).await;
    Json(DevicesResponse {
        node: st.node_info.clone(),
        devices,
    })
}

#[derive(Debug, Default, Deserialize)]
struct ReadinessQuery {
    #[serde(default)]
    refresh: Option<bool>,
}

impl AppState {
    async fn update_readiness_fleet_cache(&self, devices: &[DeviceDescriptor]) {
        let now = Instant::now();
        {
            let mut guard = self.readiness_fleet_cache.write().await;
            *guard = Some((now, devices.to_vec()));
        }
        self.reconcile_mobile_sync_on_discovery(devices);
    }

    fn reconcile_mobile_sync_on_discovery(&self, devices: &[DeviceDescriptor]) {
        let current_ids: HashSet<String> = devices.iter().map(|d| d.id.clone()).collect();
        let disconnected: Vec<String> = {
            let mut prev = self
                .last_discovered_device_ids
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let gone: Vec<String> = prev.difference(&current_ids).cloned().collect();
            *prev = current_ids;
            gone
        };
        let mut syncs = self
            .mobile_readiness_sync
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let ttl = self.mobile_sync_ttl;
        syncs.retain(|id, stored| {
            stored.synced_at.elapsed() <= ttl && !disconnected.iter().any(|gone| gone == id)
        });
    }

    fn evict_expired_mobile_syncs(&self) {
        let ttl = self.mobile_sync_ttl;
        let mut syncs = self
            .mobile_readiness_sync
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        syncs.retain(|_, stored| stored.synced_at.elapsed() <= ttl);
    }

    fn get_mobile_sync_cloned(&self, device_id: &str) -> Option<MobileReadinessReport> {
        let ttl = self.mobile_sync_ttl;
        let mut syncs = self
            .mobile_readiness_sync
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        syncs.retain(|_, stored| stored.synced_at.elapsed() <= ttl);
        syncs.get(device_id).map(|s| s.report.clone())
    }

    fn get_account_slot_cloned(&self, isolation_key: &str) -> Option<DeviceAccountSlot> {
        let now = now_ms();
        self.account_slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(isolation_key)
            .map(|s| s.slot.with_resolved_expiry(now))
    }

    /// Returns live or cached device descriptors for `/api/v2/readiness` without blocking
    /// the daemon on hot polls (<1ms cached, bounded 3s on cold refresh).
    async fn devices_for_readiness(&self, force_refresh: bool) -> Vec<DeviceDescriptor> {
        if !force_refresh && !self.node_info.is_mock {
            let guard = self.readiness_fleet_cache.read().await;
            if let Some((fetched_at, cached)) = guard.as_ref()
                && fetched_at.elapsed() <= self.readiness_cache_ttl
            {
                return cached.clone();
            }
        }
        match tokio::time::timeout(Duration::from_secs(3), self.backend.discover_all()).await {
            Ok(devices) => {
                self.cache_device_descriptors(&devices);
                self.update_readiness_fleet_cache(&devices).await;
                devices
            }
            Err(_) => {
                warn!("readiness discovery timed out after 3s; serving cached fleet descriptors");
                self.readiness_fleet_cache
                    .read()
                    .await
                    .as_ref()
                    .map(|(_, cached)| cached.clone())
                    .unwrap_or_default()
            }
        }
    }

    fn evaluate_device_readiness(
        &self,
        dev: &DeviceDescriptor,
        mobile_sync: Option<&MobileReadinessReport>,
    ) -> DeviceReadinessSummary {
        match (dev.target_kind, dev.platform) {
            (TargetKind::LocalDesktop, _) => {
                let (ax, sr) = if dev.platform == Platform::Macos {
                    if dev.is_mock {
                        let ok = dev.state == ConnectionState::Ready;
                        (Some(ok), Some(ok))
                    } else {
                        (
                            Some(macos_accessibility_trusted()),
                            Some(macos_screen_recording_granted()),
                        )
                    }
                } else {
                    (None, None)
                };
                evaluate_desktop_dynamic_readiness(&DesktopHostProbeInput {
                    device_id: dev.id.clone(),
                    device_name: dev.name.clone(),
                    platform: dev.platform,
                    connection_state: dev.state,
                    accessibility_trusted: ax,
                    screen_recording_granted: sr,
                    detail: dev.detail.clone(),
                    is_mock: dev.is_mock,
                })
            }
            (TargetKind::AttachedPhone, Platform::Android) => {
                let serial = dev.id.strip_prefix("android:").unwrap_or(&dev.id);
                let probe = (!dev.is_mock)
                    .then(|| mgo_backends::android::cached_android_probe(serial))
                    .flatten();
                let detail_denied = dev.detail.as_deref().is_some_and(|d| {
                    let l = d.to_ascii_lowercase();
                    l.contains("inject_events")
                        || l.contains("securityexception")
                        || l.contains("permission monitoring")
                });
                let has_scrcpy = probe.as_ref().map(|p| p.has_scrcpy_jar).unwrap_or_else(|| {
                    dev.capabilities.video_stream
                        || !dev
                            .detail
                            .as_deref()
                            .is_some_and(|d| d.contains("scrcpy-server"))
                });
                let inject_denied =
                    detail_denied || probe.as_ref().is_some_and(|p| p.inject_events_denied);
                let is_ready = dev.state == ConnectionState::Ready;
                let control_verified = is_ready
                    && !inject_denied
                    && if dev.is_mock {
                        dev.capabilities.touch
                    } else {
                        probe
                            .as_ref()
                            .is_some_and(|p| p.stream_active && !p.inject_events_denied)
                    };
                evaluate_android_dynamic_readiness(
                    &AndroidHostProbeInput {
                        device_id: dev.id.clone(),
                        device_name: dev.name.clone(),
                        serial: serial.to_string(),
                        connection_state: dev.state,
                        raw_adb_state: probe.as_ref().map(|p| p.raw_state.clone()).or_else(|| {
                            dev.detail
                                .as_deref()
                                .and_then(|d| d.strip_prefix("adb state: "))
                                .map(str::to_string)
                        }),
                        manufacturer: probe.as_ref().and_then(|p| p.manufacturer.clone()),
                        brand: probe.as_ref().and_then(|p| p.brand.clone()),
                        model: probe
                            .as_ref()
                            .map(|p| p.model.clone())
                            .or_else(|| Some(dev.name.clone())),
                        os_version: probe.as_ref().and_then(|p| p.os_version.clone()),
                        has_scrcpy_server: has_scrcpy,
                        inject_events_denied: inject_denied,
                        awake: is_ready
                            .then(|| probe.as_ref().and_then(|p| p.awake))
                            .flatten(),
                        control_verified,
                        is_mock: dev.is_mock,
                    },
                    mobile_sync,
                )
            }
            (TargetKind::AttachedPhone, Platform::Ios) => {
                let udid = dev.id.strip_prefix("ios:").unwrap_or(&dev.id);
                let probe = (!dev.is_mock)
                    .then(|| mgo_backends::ios::cached_ios_probe(udid))
                    .flatten();
                let isolation_key = ios_account_isolation_key(udid);
                let slot = self.get_account_slot_cloned(&isolation_key);

                // Strict Offline/Unauthorized guard: NEVER let stale cached probes or mobile-sync
                // override an Offline/Unauthorized descriptor into fake-green Ready!
                let is_offline = dev.state == ConnectionState::Offline;
                let is_unauth = dev.state == ConnectionState::Unauthorized;
                let usb_attached = if is_offline {
                    false
                } else {
                    probe.as_ref().map(|p| p.usb_attached).unwrap_or(true)
                };
                let available = if is_offline {
                    false
                } else {
                    probe.as_ref().map(|p| p.available).unwrap_or(true)
                };
                let runner_connected = if is_offline || is_unauth || !dev.capabilities.touch {
                    false
                } else {
                    probe
                        .as_ref()
                        .map(|p| p.runner_connected)
                        .unwrap_or(dev.state == ConnectionState::Ready)
                };
                let supervisor_diagnostic = if is_offline {
                    dev.detail.clone()
                } else {
                    probe
                        .as_ref()
                        .and_then(|p| p.supervisor_diagnostic.clone())
                        .or_else(|| {
                            if !runner_connected {
                                dev.detail.clone()
                            } else {
                                None
                            }
                        })
                };
                evaluate_ios_dynamic_readiness(
                    &IosHostProbeInput {
                        device_id: dev.id.clone(),
                        device_name: dev.name.clone(),
                        udid: udid.to_string(),
                        model_code: probe.as_ref().and_then(|p| p.model_code.clone()),
                        os_version: probe.as_ref().and_then(|p| p.os_version.clone()),
                        usb_attached,
                        available,
                        has_capture_toolchain: probe
                            .as_ref()
                            .map(|p| p.has_capture_toolchain)
                            .unwrap_or(dev.capabilities.video_stream),
                        runner_connected,
                        supervisor_diagnostic,
                        xcdevice_busy_note: probe
                            .as_ref()
                            .and_then(|p| p.xcdevice_busy_note.clone()),
                        conflict_apps: probe
                            .as_ref()
                            .map(|p| p.conflict_apps.clone())
                            .unwrap_or_default(),
                        is_mock: dev.is_mock,
                    },
                    slot.as_ref(),
                    mobile_sync,
                )
            }
            (TargetKind::AttachedPhone, Platform::HarmonyOs | Platform::HarmonyOsDesktop) => {
                let target = dev.id.strip_prefix("harmony:").unwrap_or(&dev.id);
                let probe = (!dev.is_mock)
                    .then(|| mgo_backends::harmonyos::cached_harmony_probe(target))
                    .flatten();
                let is_desktop_2in1 = probe
                    .as_ref()
                    .map(|p| p.is_desktop_2in1)
                    .unwrap_or(dev.platform == Platform::HarmonyOsDesktop);
                evaluate_harmonyos_dynamic_readiness(
                    &HarmonyHostProbeInput {
                        device_id: dev.id.clone(),
                        device_name: dev.name.clone(),
                        target: target.to_string(),
                        is_desktop_2in1,
                        connection_state: dev.state,
                        raw_hdc_state: probe.as_ref().map(|p| p.raw_state.clone()),
                        hdc_available: probe.as_ref().map(|p| p.hdc_available).unwrap_or(true),
                        os_version: None,
                        is_mock: dev.is_mock,
                    },
                    mobile_sync,
                )
            }
            _ => {
                let ready = dev.state == ConnectionState::Ready;
                let is_offline = dev.state == ConnectionState::Offline;
                let step = DynamicReadinessStep {
                    id: "e2e_control_verified".to_string(),
                    title: "设备连接与控制通道就绪".to_string(),
                    why: "确认本机或远程已配对设备的观察与控制通道处于可用状态。".to_string(),
                    instructions: "检查设备在线状态与授权配置后点击刷新".to_string(),
                    status: if ready {
                        StepStatus::Completed
                    } else if dev.state == ConnectionState::Unauthorized {
                        StepStatus::NeedsHuman
                    } else if is_offline {
                        StepStatus::Failed
                    } else {
                        StepStatus::Unknown
                    },
                    required: true,
                    who_acts: if ready {
                        StepActor::Auto
                    } else {
                        StepActor::Human
                    },
                    stage: ReadinessStage::ControlReady,
                    action_hint: (!ready).then_some(StepActionHint::RetryCheck),
                    detail: dev.detail.clone(),
                };
                DeviceReadinessSummary::build(
                    dev.id.clone(),
                    dev.name.clone(),
                    dev.platform,
                    dev.target_kind,
                    None,
                    None,
                    None,
                    mobile_sync.and_then(|m| m.os_version.clone()),
                    dev.is_mock,
                    is_offline,
                    mobile_sync.is_some(),
                    mobile_sync.map(|m| m.reported_at_ms),
                    DeviceAccountSlot::not_required(dev.id.clone()),
                    vec![step],
                    Vec::new(),
                )
            }
        }
    }

    /// Computes the live fleet readiness report across all discovered devices.
    pub async fn compute_fleet_readiness(&self, force_refresh: bool) -> FleetReadinessReport {
        let devices = self.devices_for_readiness(force_refresh).await;
        self.evict_expired_mobile_syncs();
        let summaries: Vec<DeviceReadinessSummary> = devices
            .iter()
            .map(|dev| {
                let sync = self.get_mobile_sync_cloned(&dev.id);
                self.evaluate_device_readiness(dev, sync.as_ref())
            })
            .collect();
        let now = now_ms();
        let extra_slots: Vec<DeviceAccountSlot> = self
            .account_slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .map(|s| s.slot.with_resolved_expiry(now))
            .collect();
        FleetReadinessReport::from_devices(
            self.node_info.node_id.clone(),
            self.node_info.node_name.clone(),
            self.node_info.platform,
            now,
            self.node_info.is_mock,
            summaries,
            extra_slots,
        )
    }
}

async fn get_readiness(
    State(st): State<AppState>,
    Query(q): Query<ReadinessQuery>,
) -> Json<FleetReadinessReport> {
    let report = st.compute_fleet_readiness(q.refresh.unwrap_or(false)).await;
    Json(report)
}

async fn post_mobile_readiness_sync(
    State(st): State<AppState>,
    Path(device_id): Path<String>,
    body: Bytes,
) -> axum::response::Response {
    if let Err(msg) = validate_readiness_device_id(&device_id) {
        return err_resp(ErrorCode::InvalidInput, msg);
    }
    if body.len() > MAX_MOBILE_SYNC_PAYLOAD_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(ApiError {
                code: ErrorCode::InvalidInput,
                error: format!(
                    "mobile-sync payload {} bytes exceeds maximum {MAX_MOBILE_SYNC_PAYLOAD_BYTES} bytes",
                    body.len()
                ),
                hint: None,
                approval_id: None,
                approval: None,
            }),
        )
            .into_response();
    }
    let mut report: MobileReadinessReport = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                ErrorCode::InvalidInput,
                format!("malformed mobile-sync JSON payload: {e}"),
            );
        }
    };
    if report.device_id != device_id {
        return err_resp(
            ErrorCode::InvalidInput,
            format!(
                "mobile-sync payload device_id ({}) does not match path device_id ({device_id})",
                report.device_id
            ),
        );
    }
    if let Err(msg) = report.validate() {
        return err_resp(ErrorCode::InvalidInput, msg);
    }

    let synced_at_ms = now_ms();
    if report.reported_at_ms == 0 {
        report.reported_at_ms = synced_at_ms;
    }

    {
        let mut syncs = st
            .mobile_readiness_sync
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let ttl = st.mobile_sync_ttl;
        syncs.retain(|_, stored| stored.synced_at.elapsed() <= ttl);
        if !syncs.contains_key(&device_id) && syncs.len() >= MAX_READINESS_TRACKED_DEVICES {
            // Evict oldest entry to keep memory strictly bounded.
            if let Some(oldest_key) = syncs
                .iter()
                .min_by_key(|(_, v)| v.synced_at)
                .map(|(k, _)| k.clone())
            {
                syncs.remove(&oldest_key);
            }
        }
        syncs.insert(
            device_id.clone(),
            StoredMobileSync {
                report: report.clone(),
                synced_at: Instant::now(),
            },
        );
    }

    st.audit_simple(
        None,
        &device_id,
        "mobile_app",
        "mobile_readiness_sync",
        0,
        format!("checks={}", report.checks.len()),
        st.node_info.is_mock,
    );

    // Build synchronized host+mobile summary for the calling mobile app without stalling.
    let devices = st.devices_for_readiness(false).await;
    let summary = if let Some(dev) = devices.iter().find(|d| d.id == device_id) {
        st.evaluate_device_readiness(dev, Some(&report))
    } else {
        // Device pushed mobile sync before USB discovery saw it (or over LAN):
        // return an honest fail-closed host checklist alongside the synced mobile checks.
        let synthetic_desc = DeviceDescriptor {
            id: device_id.clone(),
            name: report
                .model
                .clone()
                .unwrap_or_else(|| format!("{:?} ({device_id})", report.platform)),
            platform: report.platform,
            target_kind: TargetKind::AttachedPhone,
            state: ConnectionState::Offline,
            is_mock: st.node_info.is_mock,
            width: 0,
            height: 0,
            node_id: st.node_info.node_id.clone(),
            remote_peer_id: None,
            capabilities: Default::default(),
            detail: Some("waiting for USB / host discovery".to_string()),
            display_corner_radii_px: None,
        };
        st.evaluate_device_readiness(&synthetic_desc, Some(&report))
    };

    Json(MobileSyncResponse {
        synced: true,
        device_id,
        synced_at_ms,
        ttl_ms: st.mobile_sync_ttl.as_millis() as u64,
        device: summary,
    })
    .into_response()
}

async fn get_readiness_accounts(State(st): State<AppState>) -> Json<AccountSlotsResponse> {
    let devices = st.devices_for_readiness(false).await;
    let now = now_ms();
    let bound_map: HashMap<String, DeviceAccountSlot> = st
        .account_slots
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|(k, v)| (k.clone(), v.slot.with_resolved_expiry(now)))
        .collect();

    let mut accounts = Vec::new();
    let mut seen = HashSet::new();

    // Include every currently discovered iOS device's slot (bound or default unbound)
    for dev in &devices {
        if dev.platform == Platform::Ios {
            let udid = dev.id.strip_prefix("ios:").unwrap_or(&dev.id);
            let key = ios_account_isolation_key(udid);
            if seen.insert(key.clone()) {
                let slot = bound_map
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| DeviceAccountSlot::ios_unbound(udid));
                accounts.push(slot);
            }
        }
    }
    // Include any additional bound slots (e.g. for unplugged or pre-configured iPhones)
    let mut extra: Vec<DeviceAccountSlot> = bound_map
        .into_values()
        .filter(|slot| seen.insert(slot.isolation_key.clone()))
        .collect();
    extra.sort_by(|a, b| a.isolation_key.cmp(&b.isolation_key));
    accounts.extend(extra);

    Json(AccountSlotsResponse {
        schema_version: DYNAMIC_READINESS_SCHEMA_VERSION,
        accounts,
    })
}

async fn post_account_binding(
    State(st): State<AppState>,
    Path(device_id): Path<String>,
    body: Bytes,
) -> axum::response::Response {
    if let Err(msg) = validate_readiness_device_id(&device_id) {
        return err_resp(ErrorCode::InvalidInput, msg);
    }
    if body.len() > MAX_ACCOUNT_BINDING_PAYLOAD_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(ApiError {
                code: ErrorCode::InvalidInput,
                error: format!(
                    "account-binding payload {} bytes exceeds maximum {MAX_ACCOUNT_BINDING_PAYLOAD_BYTES} bytes",
                    body.len()
                ),
                hint: None,
                approval_id: None,
                approval: None,
            }),
        )
            .into_response();
    }
    let req: AccountBindingRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                ErrorCode::InvalidInput,
                format!(
                    "invalid metadata-only account-binding request (secrets/passwords/unknown fields are forbidden): {e}"
                ),
            );
        }
    };

    let is_ios = device_id.starts_with("ios:");
    let isolation_key = if is_ios {
        ios_account_isolation_key(&device_id)
    } else {
        device_id.clone()
    };

    let slot = if req.clear {
        let mut map = st.account_slots.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&isolation_key);
        if is_ios {
            DeviceAccountSlot::ios_unbound(&device_id)
        } else {
            DeviceAccountSlot::not_required(isolation_key.clone())
        }
    } else {
        let bound_account_label = match req.bound_account_label.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match validate_account_label(raw) {
                Ok(v) => Some(v),
                Err(msg) => return err_resp(ErrorCode::InvalidInput, msg),
            },
            _ => None,
        };
        let team_id = match req.team_id.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match validate_team_id(raw) {
                Ok(v) => Some(v),
                Err(msg) => return err_resp(ErrorCode::InvalidInput, msg),
            },
            _ => None,
        };
        let status = match req.status {
            Some(explicit) => explicit,
            None if !is_ios => AccountSlotStatus::NotRequired,
            None if bound_account_label.is_some() => AccountSlotStatus::SignedIn,
            None => AccountSlotStatus::Unbound,
        };
        let now = now_ms();
        let slot = DeviceAccountSlot {
            required: is_ios,
            isolation_key: isolation_key.clone(),
            bound_account_label,
            team_id,
            expires_at_ms: req.expires_at_ms,
            status,
        }
        .with_resolved_expiry(now);
        let active_keys: HashSet<String> = st
            .last_discovered_device_ids
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|id| {
                if id.starts_with("ios:") {
                    ios_account_isolation_key(id)
                } else {
                    id.clone()
                }
            })
            .collect();
        let mut map = st.account_slots.lock().unwrap_or_else(|p| p.into_inner());
        if !map.contains_key(&isolation_key) && map.len() >= MAX_READINESS_TRACKED_DEVICES {
            // Bounded stale-slot eviction: prefer oldest stale/unbound/expired non-active slot,
            // then oldest non-active slot, then overall oldest slot so historical devices never
            // permanently wedge the registry.
            let evict_key = map
                .iter()
                .filter(|(k, v)| {
                    !active_keys.contains(*k)
                        && matches!(
                            v.slot.resolve_status_at(now),
                            AccountSlotStatus::Unbound
                                | AccountSlotStatus::NotRequired
                                | AccountSlotStatus::Expired
                        )
                })
                .min_by_key(|(_, v)| v.updated_at)
                .map(|(k, _)| k.clone())
                .or_else(|| {
                    map.iter()
                        .filter(|(k, _)| !active_keys.contains(*k))
                        .min_by_key(|(_, v)| v.updated_at)
                        .map(|(k, _)| k.clone())
                })
                .or_else(|| {
                    map.iter()
                        .min_by_key(|(_, v)| v.updated_at)
                        .map(|(k, _)| k.clone())
                });
            if let Some(key) = evict_key {
                map.remove(&key);
            }
        }
        map.insert(
            isolation_key.clone(),
            StoredAccountSlot {
                slot: slot.clone(),
                updated_at: Instant::now(),
            },
        );
        slot
    };

    // Redacted audit entry: records isolation_key and slot status ONLY (never email/label/secret).
    st.audit_simple(
        None,
        &device_id,
        "human",
        "account_slot_updated",
        0,
        format!("slot={} status={:?}", slot.isolation_key, slot.status),
        st.node_info.is_mock,
    );

    Json(slot).into_response()
}

#[derive(Debug, Deserialize)]
struct CreateSessionRequest {
    device_id: String,
}

async fn create_session(
    State(st): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> axum::response::Response {
    let Some(dev) = st.backend.get_device(&req.device_id).await else {
        return err_resp(
            ErrorCode::NotFound,
            format!("device {} not found", req.device_id),
        );
    };
    st.cache_device_descriptor(&dev);
    if dev.state == ConnectionState::Unauthorized {
        return err_resp(
            ErrorCode::DeviceUnauthorized,
            dev.detail.unwrap_or_else(|| "unauthorized".into()),
        );
    }
    if dev.state != ConnectionState::Ready {
        return err_resp(
            ErrorCode::DeviceUnavailable,
            dev.detail
                .unwrap_or_else(|| format!("state={:?}", dev.state)),
        );
    }
    let v = st.sessions.open_session(dev.id, dev.is_mock);
    st.audit_simple(
        Some(v.session_id),
        &v.device_id,
        "system",
        "session_open",
        v.fence_epoch,
        "opened",
        v.is_mock,
    );
    (StatusCode::CREATED, Json(v)).into_response()
}

async fn list_sessions(State(st): State<AppState>) -> Json<Vec<SessionView>> {
    Json(st.sessions.list_sessions())
}

async fn get_session(State(st): State<AppState>, Path(id): Path<Uuid>) -> axum::response::Response {
    match st.sessions.get_session(id) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn delete_session(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    match st.sessions.close_session(id) {
        Ok(v) => {
            let _ = st.backend.stop_stream(&v.device_id).await;
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "system",
                "session_close",
                v.fence_epoch,
                "closed",
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

#[derive(Debug, Default, Deserialize)]
struct TakeoverRequest {
    #[serde(default)]
    reason: Option<String>,
}

async fn human_takeover(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    body: Option<Json<TakeoverRequest>>,
) -> axum::response::Response {
    let raw_reason = body
        .and_then(|b| b.0.reason)
        .unwrap_or_else(|| "manual_takeover".into());
    // Explicit takeover MUST NEVER collide with the transient WS idle-release sentinel reason.
    let reason = if raw_reason.trim().is_empty() || raw_reason == WS_HUMAN_INPUT_REASON {
        "manual_takeover".to_string()
    } else {
        raw_reason
    };
    match st.sessions.human_takeover(id, &reason) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                "human_takeover",
                v.fence_epoch,
                format!("human_active:{reason}"),
                v.is_mock,
            );
            st.notify_device_state_changed(&v.device_id);
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn human_release(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    match st.sessions.human_release(id) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                "human_release",
                v.fence_epoch,
                "released_to_idle",
                v.is_mock,
            );
            st.notify_device_state_changed(&v.device_id);
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

/// Maximum UTF-8 byte length accepted for human text / clipboard paste input.
pub const MAX_HUMAN_TEXT_BYTES: usize = 4096;

/// Human text input payload accepted alongside [`HumanInputEvent`] over WS and REST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HumanTextWire {
    Text { text: String },
}

/// Wire payload accepted by both `POST /api/v2/sessions/{id}/human/input` and
/// `WS /ws/v2/sessions/{id}/mirror` (backwards-compatible with [`HumanInputEvent`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HumanInputWire {
    Event(HumanInputEvent),
    Text(HumanTextWire),
}

fn validate_human_text(text: &str) -> Result<(), (ErrorCode, String)> {
    if text.is_empty() {
        return Err((ErrorCode::InvalidInput, "text must not be empty".into()));
    }
    if text.len() > MAX_HUMAN_TEXT_BYTES {
        return Err((
            ErrorCode::InvalidInput,
            format!("text exceeds {MAX_HUMAN_TEXT_BYTES} byte limit"),
        ));
    }
    if text.contains('\0') {
        return Err((
            ErrorCode::InvalidInput,
            "text must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

fn check_human_input_capability(
    dev: &DeviceDescriptor,
    payload: &HumanInputWire,
) -> Result<(), (ErrorCode, String)> {
    if dev.state == ConnectionState::Unauthorized {
        return Err((
            ErrorCode::DeviceUnauthorized,
            dev.detail
                .clone()
                .unwrap_or_else(|| "device is unauthorized".into()),
        ));
    }
    if dev.state != ConnectionState::Ready {
        return Err((
            ErrorCode::DeviceUnavailable,
            dev.detail
                .clone()
                .unwrap_or_else(|| format!("device is not ready (state={:?})", dev.state)),
        ));
    }
    let supported = match payload {
        HumanInputWire::Event(
            HumanInputEvent::PointerDown { .. }
            | HumanInputEvent::PointerMove { .. }
            | HumanInputEvent::PointerUp { .. },
        ) => dev.capabilities.touch || dev.capabilities.pointer,
        HumanInputWire::Event(HumanInputEvent::KeyPress { .. }) => {
            dev.capabilities.keyboard || dev.capabilities.touch
        }
        HumanInputWire::Text(_) => dev.capabilities.text_input || dev.capabilities.keyboard,
    };
    if supported {
        return Ok(());
    }
    let msg = if let Some(detail) = dev.detail.as_deref().filter(|d| !d.trim().is_empty()) {
        detail.to_string()
    } else if dev.platform == Platform::Ios {
        format!(
            "iOS XCUITest runner is not active on {} (input capabilities disabled)",
            dev.id
        )
    } else {
        format!(
            "device {} does not currently support this human input capability",
            dev.id
        )
    };
    Err((ErrorCode::DeviceUnavailable, msg))
}

fn spawn_transient_human_idle_release(st: AppState, session_id: Uuid, device_id: String) {
    let idle_release_ms = st.ws_human_idle_release_ms();
    let mut shutdown_rx = st.subscribe_shutdown();
    tokio::spawn(async move {
        let mut wait_ms = idle_release_ms;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                    continue;
                }
            }
            // If a mirror WebSocket is open for this device, its `pointer_down`-aware idle loop
            // owns the auto-release countdown so we never release mid-drag.
            if st.has_active_device_mirror_stream(&device_id) {
                return;
            }
            if let Some(released) = st
                .sessions
                .release_device_ws_human_if_idle(&device_id, idle_release_ms)
            {
                st.audit_simple(
                    Some(session_id),
                    &device_id,
                    "human",
                    "rest_human_idle_release",
                    released.fence_epoch,
                    "released_to_idle",
                    released.is_mock,
                );
                st.notify_device_state_changed(&device_id);
                return;
            }
            match st
                .sessions
                .ws_human_idle_remaining_ms(session_id, idle_release_ms)
            {
                Ok(Some(rem)) if rem > 0 => {
                    wait_ms = rem;
                }
                _ => return,
            }
        }
    });
}

async fn human_input(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(payload): Json<HumanInputWire>,
) -> axum::response::Response {
    let existing = match st.sessions.get_session(id) {
        Ok(v) => v,
        Err(e) => return err_resp(e.code, e.message),
    };
    if let HumanInputWire::Text(HumanTextWire::Text { text }) = &payload
        && let Err((code, msg)) = validate_human_text(text)
    {
        return err_resp(code, msg);
    }
    // Fail fast on known capability/readiness mismatches (0ms in-memory lookup, no I/O)
    // BEFORE preempting so touchless/runner-offline devices never hijack AI control.
    if let Some(dev) = st.cached_device_descriptor(&existing.device_id)
        && let Err((code, msg)) = check_human_input_capability(&dev, &payload)
    {
        let audit_ev = match &payload {
            HumanInputWire::Event(_) => "human_input",
            HumanInputWire::Text(_) => "human_text",
        };
        st.audit_simple(
            Some(existing.session_id),
            &existing.device_id,
            "human",
            audit_ev,
            existing.fence_epoch,
            format!("failed:{}", error_code_str(code)),
            existing.is_mock,
        );
        return err_resp(code, msg);
    }

    // 0ms human preemption BEFORE awaiting backend injection, using the transient
    // `WS_HUMAN_INPUT_REASON` sentinel + idle auto-release timer so AI is fenced immediately
    // during slow backend calls yet NEVER permanently locked out after idle timeout.
    // Explicit `POST /human/takeover` continues to use `"manual_takeover"` and stays latched.
    let (v, was_ai) = match st.sessions.human_input_preempt(id, WS_HUMAN_INPUT_REASON) {
        Ok(res) => res,
        Err(e) => return err_resp(e.code, e.message),
    };
    st.notify_device_state_changed(&v.device_id);
    spawn_transient_human_idle_release(st.clone(), v.session_id, v.device_id.clone());

    match payload {
        HumanInputWire::Event(event) => {
            let ev = if was_ai {
                "human_preempt_input"
            } else {
                "human_input"
            };
            if let Err(e) = st.backend.inject_human_input(&v.device_id, &event).await {
                let code = e.error_code();
                st.audit_simple(
                    Some(v.session_id),
                    &v.device_id,
                    "human",
                    ev,
                    v.fence_epoch,
                    format!("failed:{}", error_code_str(code)),
                    v.is_mock,
                );
                return err_resp(code, e.to_string());
            }
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                ev,
                v.fence_epoch,
                "injected",
                v.is_mock,
            );
            Json(v).into_response()
        }
        HumanInputWire::Text(HumanTextWire::Text { text }) => {
            let ev = if was_ai {
                "human_preempt_text"
            } else {
                "human_text"
            };
            if let Err(e) = st.backend.inject_human_text(&v.device_id, &text).await {
                let code = e.error_code();
                st.audit_simple(
                    Some(v.session_id),
                    &v.device_id,
                    "human",
                    ev,
                    v.fence_epoch,
                    format!("failed:{}", error_code_str(code)),
                    v.is_mock,
                );
                return err_resp(code, e.to_string());
            }
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                ev,
                v.fence_epoch,
                "injected",
                v.is_mock,
            );
            Json(v).into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
struct HumanApproveRequest {
    #[serde(default)]
    action: Option<Action>,
    #[serde(default)]
    action_kind: Option<String>,
    #[serde(default)]
    payload_digest: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default = "default_approver")]
    approver: String,
    #[serde(default)]
    ttl_ms: Option<u64>,
    #[serde(default)]
    pending_id: Option<Uuid>,
}

fn default_approver() -> String {
    "human".into()
}

#[derive(Debug, Default, Deserialize)]
struct ApprovePendingRequest {
    #[serde(default = "default_approver")]
    approver: String,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

/// Loopback-only (`127.0.0.1`) human consent endpoint for approving any active pending
/// high-risk approval (local session OR cross-peer target pending approval) by its `pending_id`.
/// NEVER exposed on `--peer-bind` (`build_peer_router`).
async fn approve_pending_approval(
    State(st): State<AppState>,
    Path(pending_id): Path<Uuid>,
    body: Option<Json<ApprovePendingRequest>>,
) -> axum::response::Response {
    let req = body.map(|b| b.0).unwrap_or_else(|| ApprovePendingRequest {
        approver: default_approver(),
        ttl_ms: None,
    });
    let pending = match st.policy.take_pending_by_id(pending_id) {
        Ok(p) => p,
        Err((code, msg)) => return err_resp(code, msg),
    };
    if RemotePeerBackend::parse_remote_id(&pending.device_id).is_some()
        || st.backend.is_remote_device(&pending.device_id).await
    {
        return err_resp(
            ErrorCode::PeerNotAuthorized,
            "cannot self-approve actions for remote peer device; human approval must be granted on the target node",
        );
    }
    let token = match st.policy.issue_token_for_digest(
        &pending.device_id,
        pending.app_id.as_deref(),
        &pending.action_kind,
        &pending.payload_digest,
        &req.approver,
        req.ttl_ms,
    ) {
        Ok(tok) => tok,
        Err((code, msg)) => return err_resp(code, msg),
    };
    let (session_id, fence_epoch, is_mock) = if pending.session_id.is_nil() {
        (None, 0, st.node_info.is_mock)
    } else if let Ok(v) = st.sessions.get_session(pending.session_id) {
        (Some(v.session_id), v.fence_epoch, v.is_mock)
    } else {
        (Some(pending.session_id), 0, st.node_info.is_mock)
    };
    st.audit.record(
        session_id,
        &pending.device_id,
        &token.approver,
        "human_approve",
        fence_epoch,
        None,
        Some(token.action_kind.clone()),
        Some(token.payload_digest.clone()),
        format!(
            "issued_ttl_ms={}",
            token.expires_at_ms.saturating_sub(token.issued_at_ms)
        ),
        is_mock,
    );
    Json(token).into_response()
}

async fn human_approve(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<HumanApproveRequest>,
) -> axum::response::Response {
    // Support approving remote-peer-originated target pending approvals (whose `session_id`
    // is `Uuid::nil()`) from local target Mirror UI / mgo-desktop when `pending_id` is supplied.
    if id.is_nil() {
        let Some(pending_id) = req.pending_id else {
            return err_resp(
                ErrorCode::InvalidInput,
                "nil-session human/approve requires `pending_id`",
            );
        };
        let pending = match st.policy.take_pending(pending_id, Uuid::nil()) {
            Ok(p) => p,
            Err((code, msg)) => return err_resp(code, msg),
        };
        if RemotePeerBackend::parse_remote_id(&pending.device_id).is_some()
            || st.backend.is_remote_device(&pending.device_id).await
        {
            return err_resp(
                ErrorCode::PeerNotAuthorized,
                "cannot self-approve actions for remote peer device; human approval must be granted on the target node",
            );
        }
        let token = match st.policy.issue_token_for_digest(
            &pending.device_id,
            pending.app_id.as_deref(),
            &pending.action_kind,
            &pending.payload_digest,
            &req.approver,
            req.ttl_ms,
        ) {
            Ok(tok) => tok,
            Err((code, msg)) => return err_resp(code, msg),
        };
        st.audit.record(
            None,
            &pending.device_id,
            &token.approver,
            "human_approve",
            0,
            None,
            Some(token.action_kind.clone()),
            Some(token.payload_digest.clone()),
            format!(
                "issued_ttl_ms={}",
                token.expires_at_ms.saturating_sub(token.issued_at_ms)
            ),
            st.node_info.is_mock,
        );
        return Json(token).into_response();
    }

    let view = match st.sessions.get_session(id) {
        Ok(v) => v,
        Err(e) => return err_resp(e.code, e.message),
    };
    if RemotePeerBackend::parse_remote_id(&view.device_id).is_some()
        || st.backend.is_remote_device(&view.device_id).await
    {
        return err_resp(
            ErrorCode::PeerNotAuthorized,
            "cannot self-approve actions for remote peer device; human approval must be granted on the target node",
        );
    }

    let token = if let Some(pending_id) = req.pending_id {
        let pending = match st.policy.take_pending(pending_id, id) {
            Ok(p) => p,
            Err((code, msg)) => return err_resp(code, msg),
        };
        match st.policy.issue_token_for_digest(
            &view.device_id,
            pending.app_id.as_deref(),
            &pending.action_kind,
            &pending.payload_digest,
            &req.approver,
            req.ttl_ms,
        ) {
            Ok(tok) => tok,
            Err((code, msg)) => return err_resp(code, msg),
        }
    } else if let Some(action) = req.action {
        st.policy.issue_token(
            &view.device_id,
            req.app_id.as_deref(),
            &action,
            &req.approver,
            req.ttl_ms,
        )
    } else if let (Some(kind), Some(digest)) = (req.action_kind, req.payload_digest) {
        match st.policy.issue_token_for_digest(
            &view.device_id,
            req.app_id.as_deref(),
            &kind,
            &digest,
            &req.approver,
            req.ttl_ms,
        ) {
            Ok(tok) => tok,
            Err((code, msg)) => return err_resp(code, msg),
        }
    } else {
        return err_resp(
            ErrorCode::InvalidInput,
            "human/approve requires `action`, `pending_id`, or (`action_kind` + `payload_digest`)",
        );
    };

    st.audit.record(
        Some(view.session_id),
        &view.device_id,
        &token.approver,
        "human_approve",
        view.fence_epoch,
        None,
        Some(token.action_kind.clone()),
        Some(token.payload_digest.clone()),
        format!(
            "issued_ttl_ms={}",
            token.expires_at_ms.saturating_sub(token.issued_at_ms)
        ),
        view.is_mock,
    );
    Json(token).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct PendingApprovalsQuery {
    session_id: Option<Uuid>,
    device_id: Option<String>,
}

async fn list_pending_approvals(
    State(st): State<AppState>,
    Query(q): Query<PendingApprovalsQuery>,
) -> Json<Vec<PendingApproval>> {
    let mut items = st.policy.list_pending(q.session_id);
    if let Some(dev_id) = q.device_id.as_deref() {
        items.retain(|p| p.device_id == dev_id);
    }
    Json(items)
}

async fn list_session_pending_approvals(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    if let Err(e) = st.sessions.get_session(id) {
        return err_resp(e.code, e.message);
    }
    Json(st.policy.list_pending(Some(id))).into_response()
}

async fn dismiss_pending_approval(
    State(st): State<AppState>,
    Path(pending_id): Path<Uuid>,
) -> axum::response::Response {
    if st.policy.dismiss_pending(pending_id) {
        Json(serde_json::json!({ "dismissed": true, "pending_id": pending_id })).into_response()
    } else {
        err_resp(ErrorCode::NotFound, "pending approval not found")
    }
}

#[derive(Debug, Deserialize)]
struct AcquireRequest {
    #[serde(default = "default_actor")]
    actor: String,
}
fn default_actor() -> String {
    "ai-agent".into()
}

async fn ai_acquire(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    body: Option<Json<AcquireRequest>>,
) -> axum::response::Response {
    let actor = body.map(|b| b.0.actor).unwrap_or_else(default_actor);
    match st.sessions.ai_acquire(id, &actor) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                &actor,
                "ai_acquire",
                v.fence_epoch,
                "lease_granted",
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

#[derive(Debug, Deserialize)]
struct AiActionRequest {
    lease_id: Uuid,
    expected_fence_epoch: u64,
    operation_id: Uuid,
    action: Action,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    approval_token: Option<ApprovalToken>,
    #[serde(default)]
    simulate_unknown_outcome: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AiActionResponse {
    pub operation_id: Uuid,
    pub deduplicated: bool,
    pub fence_epoch: u64,
    pub outcome: ActionOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalRequiredInfo>,
}

async fn ai_action(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<AiActionRequest>,
) -> axum::response::Response {
    let view = match st
        .sessions
        .validate_ai_control(id, req.lease_id, req.expected_fence_epoch)
    {
        Ok(v) => v,
        Err(e) => {
            st.audit_action(
                Some(id),
                "session",
                "ai",
                "ai_action_rejected",
                req.expected_fence_epoch,
                Some(req.operation_id),
                &req.action,
                format!("not_sent:{:?}", e.code),
                st.node_info.is_mock,
            );
            return err_resp(e.code, e.message);
        }
    };

    match st.sessions.reserve_operation(id, req.operation_id) {
        Ok(Some(cached)) => {
            st.audit_action(
                Some(id),
                &view.device_id,
                "ai",
                "ai_action_dedup",
                view.fence_epoch,
                Some(req.operation_id),
                &req.action,
                outcome_tag(&cached),
                view.is_mock,
            );
            let (cached_code, cached_hint) = match &cached {
                ActionOutcome::NotSent { code, reason } => {
                    (Some(*code), remediation_hint_for_error(*code, reason))
                }
                _ => (None, None),
            };
            return Json(AiActionResponse {
                operation_id: req.operation_id,
                deduplicated: true,
                fence_epoch: view.fence_epoch,
                outcome: cached,
                code: cached_code,
                hint: cached_hint,
                approval_id: None,
                approval: None,
            })
            .into_response();
        }
        Ok(None) => {}
        Err(e) => return err_resp(e.code, e.message),
    }

    // For `remote:<peer_id>:<target_device_id>` targets, delegate high-risk policy evaluation,
    // pending approval creation, and HMAC-SHA256 ApprovalToken verification to the target node
    // (the sole approval authority). Never reject a target-signed token using the controller's
    // local HMAC secret, and never double-gate with controller-local pending approvals.
    let is_remote_target = RemotePeerBackend::parse_remote_id(&view.device_id).is_some()
        || st.backend.is_remote_device(&view.device_id).await;

    if !is_remote_target
        && let Err((code, reason)) = st.policy.evaluate(
            &view.device_id,
            req.app_id.as_deref(),
            &req.action,
            req.approval_token.as_ref(),
        )
    {
        st.sessions.cancel_in_flight(id, req.operation_id);
        let approval_info = if req.approval_token.is_none() {
            let pending =
                st.policy
                    .record_pending(id, &view.device_id, req.app_id.as_deref(), &req.action);
            Some(ApprovalRequiredInfo {
                approval_id: pending.pending_id,
                target_node_id: Some(st.node_info.node_id.clone()),
                target_device_id: pending.device_id,
                action_kind: pending.action_kind,
                payload_digest: pending.payload_digest,
                expires_at_ms: pending.expires_at_ms,
            })
        } else {
            None
        };
        st.audit_action(
            Some(id),
            &view.device_id,
            "ai",
            "ai_action_blocked_high_risk",
            view.fence_epoch,
            Some(req.operation_id),
            &req.action,
            "not_sent:APPROVAL_REQUIRED",
            view.is_mock,
        );
        return (
            StatusCode::FORBIDDEN,
            Json(AiActionResponse {
                operation_id: req.operation_id,
                deduplicated: false,
                fence_epoch: view.fence_epoch,
                outcome: ActionOutcome::NotSent { code, reason },
                code: Some(code),
                hint: None,
                approval_id: approval_info.as_ref().map(|a| a.approval_id),
                approval: approval_info,
            }),
        )
            .into_response();
    }

    let forwarded_token = if is_remote_target {
        req.approval_token.as_ref()
    } else {
        None
    };
    let (outcome, approval_info) = execute_and_verify(
        &st,
        &view.device_id,
        &req.action,
        req.app_id.as_deref(),
        forwarded_token,
        req.simulate_unknown_outcome,
        Some((id, req.lease_id, req.expected_fence_epoch)),
    )
    .await;
    let final_outcome = match &outcome {
        ActionOutcome::Sent { .. } | ActionOutcome::OutcomeUnknown { .. } => st
            .sessions
            .record_operation(id, req.operation_id, outcome)
            .unwrap_or_else(|e| ActionOutcome::NotSent {
                code: e.code,
                reason: e.message,
            }),
        ActionOutcome::NotSent { .. } => {
            st.sessions.cancel_in_flight(id, req.operation_id);
            outcome
        }
    };

    let (audit_event, audit_summary) = match &final_outcome {
        ActionOutcome::NotSent {
            code: ErrorCode::ApprovalRequired,
            ..
        } => (
            "ai_action_blocked_high_risk",
            "not_sent:APPROVAL_REQUIRED".to_string(),
        ),
        _ => ("ai_action", outcome_tag(&final_outcome)),
    };
    st.audit_action(
        Some(id),
        &view.device_id,
        "ai",
        audit_event,
        view.fence_epoch,
        Some(req.operation_id),
        &req.action,
        audit_summary,
        view.is_mock,
    );
    let (status, err_code, hint) = match &final_outcome {
        ActionOutcome::NotSent { code, reason } => (
            code_to_status(*code),
            Some(*code),
            remediation_hint_for_error(*code, reason),
        ),
        _ => (StatusCode::OK, None, None),
    };
    (
        status,
        Json(AiActionResponse {
            operation_id: req.operation_id,
            deduplicated: false,
            fence_epoch: view.fence_epoch,
            outcome: final_outcome,
            code: err_code,
            hint,
            approval_id: approval_info.as_ref().map(|a| a.approval_id),
            approval: approval_info,
        }),
    )
        .into_response()
}

async fn observe_session(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    let view = match st.sessions.get_session(id) {
        Ok(v) => v,
        Err(e) => return err_resp(e.code, e.message),
    };
    match build_observe_snapshot(&st, &view.device_id, view.is_mock).await {
        Ok(snap) => {
            st.audit_simple(
                Some(id),
                &view.device_id,
                "observer",
                "observe",
                view.fence_epoch,
                format!(
                    "rgba={}x{},nodes={}",
                    snap.width,
                    snap.height,
                    snap.ui_nodes.len()
                ),
                view.is_mock,
            );
            Json(snap).into_response()
        }
        Err(e) => err_resp(e.error_code(), e.to_string()),
    }
}

async fn build_observe_snapshot(
    st: &AppState,
    device_id: &str,
    is_mock: bool,
) -> Result<ObserveSnapshot, mgo_core::BackendError> {
    let frame = st.backend.latest_rgba(device_id).await?;
    let png = encode_rgba_to_png(&frame).map_err(mgo_core::BackendError::Internal)?;
    Ok(ObserveSnapshot {
        device_id: device_id.into(),
        captured_at_ms: frame.captured_at_ms,
        width: frame.width,
        height: frame.height,
        png_base64: Some(base64::engine::general_purpose::STANDARD.encode(png)),
        ui_nodes: st.backend.ui_tree(device_id).await.unwrap_or_default(),
        is_mock,
    })
}

#[derive(Debug, Default, Deserialize)]
struct AuditQuery {
    session_id: Option<Uuid>,
    limit: Option<usize>,
}

async fn get_audit(State(st): State<AppState>, Query(q): Query<AuditQuery>) -> Json<AuditReport> {
    Json(st.audit.query(q.session_id, q.limit))
}

// ---------- Peer Pairing, LAN Discovery & Authenticated Remote Control ----------

async fn peer_discovered(State(st): State<AppState>) -> Json<Vec<DiscoveredPeer>> {
    Json(st.peers.list_discovered(DEFAULT_DISCOVERY_STALE_TTL_MS))
}

#[derive(Debug, Deserialize)]
struct PairInitRequest {
    #[serde(default)]
    peer_id: Option<String>,
    peer_name: String,
    base_url: String,
    #[serde(default = "Platform::current_host")]
    platform: Platform,
}

async fn peer_pair_init(
    State(st): State<AppState>,
    Json(req): Json<PairInitRequest>,
) -> Json<PeerChallenge> {
    let ch = st
        .peers
        .init_pairing(req.peer_id, req.peer_name, req.base_url, req.platform);
    st.audit_simple(
        None,
        &ch.peer_id,
        "owner",
        "peer_pair_init",
        0,
        "challenge_issued",
        st.node_info.is_mock,
    );
    Json(ch)
}

#[derive(Debug, Deserialize)]
struct PairConfirmRequest {
    pairing_id: Uuid,
    code: String,
    #[serde(default)]
    remote_x25519_pubkey_hex: Option<String>,
    #[serde(default)]
    remote_identity_pubkey_hex: Option<String>,
    #[serde(default)]
    remote_peer_id: Option<String>,
    #[serde(default)]
    remote_peer_name: Option<String>,
    #[serde(default)]
    remote_base_url: Option<String>,
    #[serde(default)]
    remote_platform: Option<Platform>,
}

async fn peer_pair_confirm(
    State(st): State<AppState>,
    Json(req): Json<PairConfirmRequest>,
) -> axum::response::Response {
    let opts = PairConfirmOptions {
        remote_x25519_pubkey_hex: req.remote_x25519_pubkey_hex,
        remote_identity_pubkey_hex: req.remote_identity_pubkey_hex,
        remote_peer_id: req.remote_peer_id,
        remote_peer_name: req.remote_peer_name,
        remote_base_url: req.remote_base_url,
        remote_platform: req.remote_platform,
    };
    match st
        .peers
        .confirm_pairing_with_options(req.pairing_id, &req.code, opts)
    {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_pair_confirm",
                0,
                "paired_unauth",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

#[derive(Debug, Deserialize)]
struct PeerRegisterRequest {
    peer_id: String,
    peer_name: String,
    base_url: String,
    platform: Platform,
    shared_key_hex: String,
    #[serde(default)]
    authorized: bool,
}

async fn peer_register_confirmed(
    State(st): State<AppState>,
    Json(req): Json<PeerRegisterRequest>,
) -> axum::response::Response {
    match st.peers.register_confirmed_peer(
        req.peer_id,
        req.peer_name,
        req.base_url,
        req.platform,
        &req.shared_key_hex,
        req.authorized,
    ) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_register",
                0,
                format!("state:{:?}", v.state),
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

#[derive(Debug, Deserialize)]
struct PeerAuthorizeRequest {
    peer_id: String,
    #[serde(default)]
    scopes: Vec<String>,
}

async fn peer_authorize(
    State(st): State<AppState>,
    Json(req): Json<PeerAuthorizeRequest>,
) -> axum::response::Response {
    match st.peers.authorize_peer(&req.peer_id, req.scopes) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_authorize",
                0,
                "authorized",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

async fn peer_list(State(st): State<AppState>) -> Json<Vec<PeerPublicView>> {
    Json(st.peers.list_peers())
}

#[derive(Debug, Deserialize)]
struct PeerRevokeRequest {
    peer_id: String,
}

async fn peer_revoke(
    State(st): State<AppState>,
    Json(req): Json<PeerRevokeRequest>,
) -> axum::response::Response {
    match st.peers.revoke_peer(&req.peer_id) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_revoke",
                0,
                "revoked",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

fn verify_peer_headers(
    st: &AppState,
    headers: &HeaderMap,
    method: &str,
    path: &str,
    body: &[u8],
    required_scope: PeerAccessScope,
) -> Result<(PeerPublicView, [u8; 32]), axum::response::Response> {
    let hdr = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let peer_id = hdr("X-Mgo-Peer-Id")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotPaired, "missing X-Mgo-Peer-Id"))?;
    let ts = hdr("X-Mgo-Timestamp")
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Timestamp"))?;
    let nonce = hdr("X-Mgo-Nonce")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Nonce"))?;
    let sig = hdr("X-Mgo-Signature")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Signature"))?;
    let view = st
        .peers
        .verify_authenticated_request_for_scope(
            peer_id,
            ts,
            nonce,
            method,
            path,
            body,
            sig,
            required_scope,
        )
        .map_err(|(c, m)| err_resp(c, m))?;
    let rec = st
        .peers
        .get_record(&view.peer_id)
        .ok_or_else(|| err_resp(ErrorCode::PeerNotPaired, "peer record disappeared"))?;
    Ok((view, rec.shared_key))
}

/// Seals a JSON response body with ChaCha20-Poly1305 AEAD. Fails closed (`500 Internal`)
/// if serialization or AEAD sealing fails; NEVER falls back to plaintext.
fn encrypted_peer_json_response<T: Serialize>(
    status: StatusCode,
    shared_key: &[u8; 32],
    aad: &[u8],
    payload: &T,
) -> axum::response::Response {
    let plain = match serde_json::to_vec(payload) {
        Ok(b) => b,
        Err(e) => return err_resp(ErrorCode::Internal, format!("serialize peer response: {e}")),
    };
    let seed = random_bytes_32();
    let mut nonce12 = [0u8; 12];
    nonce12.copy_from_slice(&seed[..12]);
    let ciphertext = match seal_peer_envelope(shared_key, &nonce12, aad, &plain) {
        Ok(ct) => ct,
        Err(e) => return err_resp(ErrorCode::Internal, format!("AEAD seal failed: {e}")),
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        "x-mgo-encrypted",
        HeaderValue::from_static("chacha20poly1305"),
    );
    if let Ok(hv) = HeaderValue::from_str(&hex_encode(&nonce12)) {
        headers.insert("x-mgo-aead-nonce", hv);
    }
    (status, headers, Bytes::from(ciphertext)).into_response()
}

/// Strictly blocks transitive cross-peer proxying: peer remote routes may ONLY operate on
/// local/attached devices owned by this daemon, NEVER on `remote:*` / `TargetKind::PairedRemote`.
async fn ensure_local_only_peer_target(
    st: &AppState,
    device_id: &str,
) -> Result<(), axum::response::Response> {
    if device_id.starts_with("remote:") || RemotePeerBackend::parse_remote_id(device_id).is_some() {
        return Err(err_resp(
            ErrorCode::PeerNotAuthorized,
            "transitive cross-peer proxying to remote:* devices is forbidden",
        ));
    }
    let local_devices = st.backend.discover_local_only().await;
    if local_devices
        .iter()
        .any(|d| d.id == device_id && d.target_kind != TargetKind::PairedRemote)
    {
        return Ok(());
    }
    if let Some(dev) = st.backend.get_device(device_id).await
        && dev.target_kind == TargetKind::PairedRemote
    {
        return Err(err_resp(
            ErrorCode::PeerNotAuthorized,
            "transitive cross-peer proxying to PairedRemote devices is forbidden",
        ));
    }
    Err(err_resp(
        ErrorCode::NotFound,
        format!("local device {device_id} not found"),
    ))
}

async fn peer_remote_devices(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(resp) = verify_peer_headers(
        &st,
        &headers,
        "GET",
        "/api/v2/peer/remote/devices",
        b"",
        PeerAccessScope::Discovery,
    ) {
        return resp;
    }
    let devices: Vec<DeviceDescriptor> = st
        .backend
        .discover_local_only()
        .await
        .into_iter()
        .filter(|d| d.target_kind != TargetKind::PairedRemote && !d.id.starts_with("remote:"))
        .collect();
    Json(serde_json::json!({ "devices": devices })).into_response()
}

async fn peer_remote_observe(
    State(st): State<AppState>,
    Path(device_id): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    let path = format!("/api/v2/peer/remote/observe/{device_id}");
    let (_, shared_key) =
        match verify_peer_headers(&st, &headers, "GET", &path, b"", PeerAccessScope::Observe) {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    if let Err(resp) = ensure_local_only_peer_target(&st, &device_id).await {
        return resp;
    }
    match build_observe_snapshot(&st, &device_id, st.node_info.is_mock).await {
        Ok(snap) => {
            encrypted_peer_json_response(StatusCode::OK, &shared_key, PEER_OBSERVE_AAD, &snap)
        }
        Err(e) => err_resp(e.error_code(), e.to_string()),
    }
}

async fn peer_remote_audit(
    State(st): State<AppState>,
    uri: OriginalUri,
    Query(q): Query<AuditQuery>,
    headers: HeaderMap,
) -> axum::response::Response {
    let path = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or(uri.path());
    let (_, shared_key) =
        match verify_peer_headers(&st, &headers, "GET", path, b"", PeerAccessScope::Observe) {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    let report = st.audit.query(q.session_id, q.limit);
    encrypted_peer_json_response(StatusCode::OK, &shared_key, PEER_AUDIT_AAD, &report)
}

async fn peer_fetch_remote_audit(
    State(st): State<AppState>,
    Path(peer_id): Path<String>,
    Query(q): Query<AuditQuery>,
) -> axum::response::Response {
    let client = RemotePeerBackend::new(st.node_info.node_id.clone(), Arc::clone(&st.peers));
    match client.fetch_remote_audit(&peer_id, q.limit).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => err_resp(e.error_code(), e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RemoteActionPayload {
    device_id: String,
    action: Action,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    approval_token: Option<ApprovalToken>,
    #[serde(default)]
    simulate_unknown: bool,
}

async fn peer_remote_action(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let (peer, shared_key) = match verify_peer_headers(
        &st,
        &headers,
        "POST",
        "/api/v2/peer/remote/action",
        &body,
        PeerAccessScope::Control,
    ) {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    // Unconditionally require ChaCha20-Poly1305 AEAD encryption (reject plaintext fail-closed!).
    if headers.get("X-Mgo-Encrypted").and_then(|v| v.to_str().ok()) != Some("chacha20poly1305") {
        return err_resp(
            ErrorCode::PeerNotAuthorized,
            "plaintext remote action rejected: ChaCha20-Poly1305 AEAD required",
        );
    }
    let Some(nonce_hex) = headers
        .get("X-Mgo-Aead-Nonce")
        .and_then(|v| v.to_str().ok())
    else {
        return err_resp(
            ErrorCode::PeerNotAuthorized,
            "missing X-Mgo-Aead-Nonce for encrypted remote action",
        );
    };
    let Ok(nonce_vec) = hex_decode(nonce_hex) else {
        return err_resp(ErrorCode::InvalidInput, "invalid X-Mgo-Aead-Nonce hex");
    };
    let Ok(nonce12): Result<[u8; 12], _> = nonce_vec.try_into() else {
        return err_resp(ErrorCode::InvalidInput, "X-Mgo-Aead-Nonce must be 12 bytes");
    };
    let plaintext = match open_peer_envelope(&shared_key, &nonce12, PEER_ACTION_AAD, &body) {
        Ok(pt) => pt,
        Err(_) => {
            return err_resp(
                ErrorCode::PeerNotAuthorized,
                "AEAD decryption failed for remote action",
            );
        }
    };

    let req: RemoteActionPayload = match serde_json::from_slice(&plaintext) {
        Ok(r) => r,
        Err(_) => {
            return err_resp(ErrorCode::InvalidInput, "invalid remote action JSON");
        }
    };
    if let Err(resp) = ensure_local_only_peer_target(&st, &req.device_id).await {
        return resp;
    }
    let actor = format!("remote:{}", peer.peer_id);
    if let Err(e) = st.sessions.assert_not_human_controlled(&req.device_id) {
        st.audit_action(
            None,
            &req.device_id,
            &actor,
            "remote_action_blocked_human",
            0,
            None,
            &req.action,
            "not_sent:HUMAN_CONTROL_ACTIVE",
            st.node_info.is_mock,
        );
        return err_resp(e.code, e.message);
    }
    if let Err((_code, reason)) = st.policy.evaluate(
        &req.device_id,
        req.app_id.as_deref(),
        &req.action,
        req.approval_token.as_ref(),
    ) {
        let approval_info = if req.approval_token.is_none() {
            let pending = st.policy.record_pending(
                Uuid::nil(),
                &req.device_id,
                req.app_id.as_deref(),
                &req.action,
            );
            Some(ApprovalRequiredInfo {
                approval_id: pending.pending_id,
                target_node_id: Some(st.node_info.node_id.clone()),
                target_device_id: pending.device_id,
                action_kind: pending.action_kind,
                payload_digest: pending.payload_digest,
                expires_at_ms: pending.expires_at_ms,
            })
        } else {
            None
        };
        st.audit_action(
            None,
            &req.device_id,
            &actor,
            "remote_action_blocked_high_risk",
            0,
            None,
            &req.action,
            "not_sent:APPROVAL_REQUIRED",
            st.node_info.is_mock,
        );
        return encrypted_approval_required_resp(&shared_key, reason, approval_info);
    }
    let (outcome, _approval_info) = execute_and_verify(
        &st,
        &req.device_id,
        &req.action,
        req.app_id.as_deref(),
        None,
        req.simulate_unknown,
        None,
    )
    .await;
    st.audit_action(
        None,
        &req.device_id,
        &actor,
        "remote_action",
        0,
        None,
        &req.action,
        outcome_tag(&outcome),
        st.node_info.is_mock,
    );
    match &outcome {
        ActionOutcome::NotSent { code, reason } => err_resp(*code, reason.clone()),
        _ => encrypted_peer_json_response(
            StatusCode::OK,
            &shared_key,
            PEER_ACTION_RESP_AAD,
            &serde_json::json!({ "outcome": outcome }),
        ),
    }
}

/// Authenticated, ChaCha20-Poly1305 AEAD encrypted live mirror WebSocket relay for paired peers.
/// Requires explicit `Authorized` peer state with `observe` scope, blocks transitive `remote:*`
/// targets, and terminates immediately (0ms) on `peer/revoke`.
async fn ws_peer_remote_mirror(
    ws: WebSocketUpgrade,
    State(st): State<AppState>,
    Path(device_id): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    if st.is_shutting_down() {
        return err_resp(ErrorCode::DeviceUnavailable, "daemon shutting down");
    }
    let path = format!("/ws/v2/peer/remote/mirror/{device_id}");
    let (peer, shared_key) =
        match verify_peer_headers(&st, &headers, "GET", &path, b"", PeerAccessScope::Observe) {
            Ok(res) => res,
            Err(resp) => return resp,
        };
    if let Err(resp) = ensure_local_only_peer_target(&st, &device_id).await {
        return resp;
    }
    let peer_id = peer.peer_id;
    st.audit_simple(
        None,
        &device_id,
        &format!("remote:{peer_id}"),
        "remote_mirror_open",
        0,
        "encrypted_ws_relay",
        st.node_info.is_mock,
    );
    ws.on_upgrade(move |socket| {
        handle_peer_remote_mirror_socket(socket, st, peer_id, device_id, shared_key)
    })
}

fn seal_remote_mirror_frame(
    shared_key: &[u8; 32],
    aad: &[u8],
    pkt: &mgo_core::FramePacket,
) -> Result<Vec<u8>, String> {
    let seed = random_bytes_32();
    let mut nonce12 = [0u8; 12];
    nonce12.copy_from_slice(&seed[..12]);
    let plaintext = pkt.to_ws_binary();
    let ciphertext = seal_peer_envelope(shared_key, &nonce12, aad, &plaintext)?;
    let mut framed = Vec::with_capacity(12 + ciphertext.len());
    framed.extend_from_slice(&nonce12);
    framed.extend_from_slice(&ciphertext);
    Ok(framed)
}

async fn handle_peer_remote_mirror_socket(
    socket: WebSocket,
    st: AppState,
    peer_id: String,
    device_id: String,
    shared_key: [u8; 32],
) {
    // Subscribe BEFORE checking revocation/shutdown state so no race window exists.
    let mut rev_rx = st.peers.subscribe_revocations();
    let mut shutdown_rx = st.subscribe_shutdown();
    if st.peers.is_revoked(&peer_id) || *shutdown_rx.borrow() {
        return;
    }

    let Ok(stream) = st.backend.start_stream(&device_id).await else {
        return;
    };
    if *shutdown_rx.borrow() {
        let _ = st.backend.stop_stream(&device_id).await;
        return;
    }
    let (mut ws_tx, mut ws_rx) = socket.split();
    let init = serde_json::json!({
        "type": "init",
        "device_id": device_id,
        "codec": stream.codec,
        "width": stream.width,
        "height": stream.height,
        "encrypted": true,
    });
    if ws_tx
        .send(Message::Text(init.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let aad = RemotePeerBackend::mirror_frame_aad(&peer_id, &device_id).into_bytes();
    if let Some(cfg_pkt) = stream.initial_config {
        let Ok(sealed) = seal_remote_mirror_frame(&shared_key, &aad, &cfg_pkt) else {
            return;
        };
        if ws_tx.send(Message::Binary(sealed.into())).await.is_err() {
            return;
        }
    }
    if let Some(kf_pkt) = stream.initial_keyframe {
        let Ok(sealed) = seal_remote_mirror_frame(&shared_key, &aad, &kf_pkt) else {
            return;
        };
        if ws_tx.send(Message::Binary(sealed.into())).await.is_err() {
            return;
        }
    }

    let mut rx = stream.rx;
    loop {
        if *shutdown_rx.borrow() {
            let _ = ws_tx
                .send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "DAEMON_SHUTDOWN".into(),
                })))
                .await;
            break;
        }
        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                        code: 1001,
                        reason: "DAEMON_SHUTDOWN".into(),
                    }))).await;
                    break;
                }
            }
            rev = rev_rx.recv() => {
                let revoked_now = match rev {
                    Ok(id) => id == peer_id,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => st.peers.is_revoked(&peer_id),
                    Err(_) => true,
                };
                if revoked_now {
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                        code: 4003,
                        reason: "PEER_REVOKED".into(),
                    }))).await;
                    st.audit_simple(
                        None,
                        &device_id,
                        &format!("remote:{peer_id}"),
                        "remote_mirror_revoked",
                        0,
                        "terminated_0ms",
                        st.node_info.is_mock,
                    );
                    break;
                }
            }
            frame = rx.recv() => match frame {
                Ok(pkt) => {
                    if st.peers.is_revoked(&peer_id) {
                        let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                            code: 4003,
                            reason: "PEER_REVOKED".into(),
                        }))).await;
                        break;
                    }
                    let Ok(sealed) = seal_remote_mirror_frame(&shared_key, &aad, &pkt) else {
                        break;
                    };
                    if ws_tx.send(Message::Binary(sealed.into())).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = ws_rx.next() => match incoming {
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            }
        }
    }
}

// ---------- Live Mirror WebSocket ----------

async fn ws_mirror(
    ws: WebSocketUpgrade,
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    if st.is_shutting_down() {
        return err_resp(ErrorCode::DeviceUnavailable, "daemon shutting down");
    }
    match st.sessions.get_session_with_telemetry(id) {
        Ok((v, telemetry)) => {
            ws.on_upgrade(move |socket| handle_mirror_socket(socket, st, v, telemetry))
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

/// Minimum interval between `input_error` WebSocket notifications per mirror connection so
/// rapid `PointerMove` bursts never flood the client WebSocket.
const WS_INPUT_ERROR_RATE_LIMIT: Duration = Duration::from_secs(2);
/// Bounded ordered input queue depth per mirror WebSocket connection.
const WS_INPUT_QUEUE_CAPACITY: usize = 64;

enum WsInputTask {
    Event {
        event: HumanInputEvent,
        fence_epoch: u64,
        is_mock: bool,
        audit_event: &'static str,
    },
    Text {
        text: String,
        fence_epoch: u64,
        is_mock: bool,
        audit_event: &'static str,
    },
}

enum WsWriterEvent {
    HumanInputAccepted {
        owner: ControlOwner,
        fence_epoch: u64,
        is_mock: bool,
        pointer_down: bool,
    },
    InputError(String),
    ClientClosed,
}

fn spawn_ws_input_worker(
    st: AppState,
    session_id: Uuid,
    device_id: String,
    mut input_rx: tokio::sync::mpsc::Receiver<WsInputTask>,
    writer_ev_tx: tokio::sync::mpsc::UnboundedSender<WsWriterEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_error_sent_at: Option<Instant> = None;
        while let Some(task) = input_rx.recv().await {
            let (audit_event, fence_epoch, is_mock, res) = match task {
                WsInputTask::Event {
                    event,
                    fence_epoch,
                    is_mock,
                    audit_event,
                } => {
                    let res = st.backend.inject_human_input(&device_id, &event).await;
                    (audit_event, fence_epoch, is_mock, res)
                }
                WsInputTask::Text {
                    text,
                    fence_epoch,
                    is_mock,
                    audit_event,
                } => {
                    let res = st.backend.inject_human_text(&device_id, &text).await;
                    (audit_event, fence_epoch, is_mock, res)
                }
            };
            match res {
                Ok(()) => {
                    st.audit_simple(
                        Some(session_id),
                        &device_id,
                        "human",
                        audit_event,
                        fence_epoch,
                        "injected",
                        is_mock,
                    );
                }
                Err(err) => {
                    let code = err.error_code();
                    let code_str = error_code_str(code);
                    let raw_msg = err.to_string();
                    st.audit_simple(
                        Some(session_id),
                        &device_id,
                        "human",
                        audit_event,
                        fence_epoch,
                        format!("failed:{code_str}"),
                        is_mock,
                    );
                    let should_notify = last_error_sent_at
                        .is_none_or(|prev| prev.elapsed() >= WS_INPUT_ERROR_RATE_LIMIT);
                    if should_notify {
                        last_error_sent_at = Some(Instant::now());
                        let hint = remediation_hint_for_error(code, &raw_msg).unwrap_or_default();
                        let payload = serde_json::json!({
                            "type": "input_error",
                            "code": code_str,
                            "message": raw_msg,
                            "hint": hint,
                        });
                        let _ = writer_ev_tx.send(WsWriterEvent::InputError(payload.to_string()));
                    }
                }
            }
        }
    })
}

async fn handle_mirror_socket(
    socket: WebSocket,
    st: AppState,
    view: SessionView,
    telemetry: Arc<SessionTelemetry>,
) {
    let mut shutdown_rx = st.subscribe_shutdown();
    if *shutdown_rx.borrow() {
        return;
    }
    let mut state_events_rx = st.subscribe_state_events();
    let view = st.sessions.get_session(view.session_id).unwrap_or(view);
    let _stream_guard =
        ActiveStreamGuard::enter(st.clone(), view.device_id.clone(), view.session_id);
    let stream = match st.backend.start_stream(&view.device_id).await {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(
                device_id = %view.device_id,
                session_id = %view.session_id,
                error = %err,
                "mirror WebSocket failed to start backend video stream"
            );
            return;
        }
    };
    if *shutdown_rx.borrow() {
        let _ = st.backend.stop_stream(&view.device_id).await;
        return;
    }
    let (mut ws_tx, mut ws_rx) = socket.split();
    let init = serde_json::json!({
        "type": "init", "session_id": view.session_id, "device_id": view.device_id,
        "codec": stream.codec, "width": stream.width, "height": stream.height,
        "is_mock": view.is_mock, "owner": view.owner, "fence_epoch": view.fence_epoch,
    });
    if ws_tx
        .send(Message::Text(init.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    if let Some(cfg_pkt) = stream.initial_config {
        let send_started = Instant::now();
        if ws_tx
            .send(Message::Binary(cfg_pkt.to_ws_binary().into()))
            .await
            .is_err()
        {
            telemetry.record_frames_dropped(1);
            return;
        }
        let finished_ms = now_ms();
        telemetry.record_frame_sent(send_started.elapsed().as_millis() as u64, finished_ms);
    }
    if let Some(kf_pkt) = stream.initial_keyframe {
        let send_started = Instant::now();
        if ws_tx
            .send(Message::Binary(kf_pkt.to_ws_binary().into()))
            .await
            .is_err()
        {
            telemetry.record_frames_dropped(1);
            return;
        }
        let finished_ms = now_ms();
        telemetry.record_frame_sent(send_started.elapsed().as_millis() as u64, finished_ms);
    }

    // Decouple incoming human input reading (`ws_reader_task`), ordered backend injection
    // (`input_worker`), and outbound video/control frame writing (`ws_tx` loop) so video
    // backpressure NEVER stalls human clicks/nav buttons and backend input latency NEVER
    // stalls video frame delivery!
    let (input_tx, input_rx) = tokio::sync::mpsc::channel::<WsInputTask>(WS_INPUT_QUEUE_CAPACITY);
    let (writer_ev_tx, mut writer_ev_rx) = tokio::sync::mpsc::unbounded_channel::<WsWriterEvent>();
    let _input_worker = spawn_ws_input_worker(
        st.clone(),
        view.session_id,
        view.device_id.clone(),
        input_rx,
        writer_ev_tx.clone(),
    );

    let reader_st = st.clone();
    let reader_session_id = view.session_id;
    let reader_device_id = view.device_id.clone();
    let reader_ev_tx = writer_ev_tx;
    let ws_reader_task = tokio::spawn(async move {
        let mut reader_pointer_down = false;
        while let Some(incoming) = ws_rx.next().await {
            match incoming {
                Ok(Message::Text(txt)) => {
                    if let Ok(wire) = serde_json::from_str::<HumanInputWire>(&txt) {
                        match wire {
                            HumanInputWire::Event(event) => {
                                let is_pointer_down =
                                    matches!(event, HumanInputEvent::PointerDown { .. });
                                let is_pointer_move =
                                    matches!(event, HumanInputEvent::PointerMove { .. });
                                if let Ok((updated, was_ai)) = reader_st
                                    .sessions
                                    .human_input_preempt(reader_session_id, WS_HUMAN_INPUT_REASON)
                                {
                                    let ev = if was_ai {
                                        "ws_human_preempt_input"
                                    } else {
                                        "ws_human_input"
                                    };
                                    let task = WsInputTask::Event {
                                        event,
                                        fence_epoch: updated.fence_epoch,
                                        is_mock: updated.is_mock,
                                        audit_event: ev,
                                    };
                                    if is_pointer_move {
                                        let _ = input_tx.try_send(task);
                                    } else if input_tx.send(task).await.is_err() {
                                        break;
                                    }
                                    if is_pointer_down {
                                        reader_pointer_down = true;
                                    } else if !is_pointer_move {
                                        reader_pointer_down = false;
                                    }
                                    reader_st.notify_device_state_changed(&reader_device_id);
                                    let _ = reader_ev_tx.send(WsWriterEvent::HumanInputAccepted {
                                        owner: updated.owner,
                                        fence_epoch: updated.fence_epoch,
                                        is_mock: updated.is_mock,
                                        pointer_down: reader_pointer_down,
                                    });
                                }
                            }
                            HumanInputWire::Text(HumanTextWire::Text { text }) => {
                                match validate_human_text(&text) {
                                    Ok(()) => {
                                        if let Ok((updated, was_ai)) =
                                            reader_st.sessions.human_input_preempt(
                                                reader_session_id,
                                                WS_HUMAN_INPUT_REASON,
                                            )
                                        {
                                            let ev = if was_ai {
                                                "ws_human_preempt_text"
                                            } else {
                                                "ws_human_text"
                                            };
                                            let task = WsInputTask::Text {
                                                text,
                                                fence_epoch: updated.fence_epoch,
                                                is_mock: updated.is_mock,
                                                audit_event: ev,
                                            };
                                            if input_tx.send(task).await.is_err() {
                                                break;
                                            }
                                            reader_pointer_down = false;
                                            reader_st
                                                .notify_device_state_changed(&reader_device_id);
                                            let _ = reader_ev_tx.send(
                                                WsWriterEvent::HumanInputAccepted {
                                                    owner: updated.owner,
                                                    fence_epoch: updated.fence_epoch,
                                                    is_mock: updated.is_mock,
                                                    pointer_down: false,
                                                },
                                            );
                                        }
                                    }
                                    Err((code, msg)) => {
                                        let code_str = error_code_str(code);
                                        let (fence_epoch, is_mock) = reader_st
                                            .sessions
                                            .get_session(reader_session_id)
                                            .map(|s| (s.fence_epoch, s.is_mock))
                                            .unwrap_or((view.fence_epoch, view.is_mock));
                                        reader_st.audit_simple(
                                            Some(reader_session_id),
                                            &reader_device_id,
                                            "human",
                                            "ws_human_text",
                                            fence_epoch,
                                            format!("failed:{code_str}"),
                                            is_mock,
                                        );
                                        let hint = remediation_hint_for_error(code, &msg)
                                            .unwrap_or_default();
                                        let payload = serde_json::json!({
                                            "type": "input_error",
                                            "code": code_str,
                                            "message": msg,
                                            "hint": hint,
                                        });
                                        let _ = reader_ev_tx
                                            .send(WsWriterEvent::InputError(payload.to_string()));
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        let _ = reader_ev_tx.send(WsWriterEvent::ClientClosed);
    });

    let mut rx = stream.rx;
    let idle_release_ms = st.ws_human_idle_release_ms();
    let mut pointer_down = false;
    let mut last_sent_state = (view.owner.clone(), view.fence_epoch);
    let mut idle_release_deadline: Option<tokio::time::Instant> = None;
    let idle_sleep = tokio::time::sleep(Duration::from_secs(86_400));
    tokio::pin!(idle_sleep);
    if is_ws_human_owned(&view.owner)
        && let Ok(Some(remaining_ms)) = st
            .sessions
            .ws_human_idle_remaining_ms(view.session_id, idle_release_ms)
    {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(remaining_ms.max(1));
        idle_release_deadline = Some(deadline);
        idle_sleep.as_mut().reset(deadline);
    }
    loop {
        if *shutdown_rx.borrow() {
            let _ = ws_tx
                .send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "DAEMON_SHUTDOWN".into(),
                })))
                .await;
            break;
        }
        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame {
                        code: 1001,
                        reason: "DAEMON_SHUTDOWN".into(),
                    }))).await;
                    break;
                }
            }
            ev = writer_ev_rx.recv() => match ev {
                Some(WsWriterEvent::HumanInputAccepted { owner, fence_epoch, is_mock, pointer_down: pd }) => {
                    pointer_down = pd;
                    if pointer_down {
                        idle_release_deadline = None;
                    } else if is_ws_human_owned(&owner) {
                        let deadline = tokio::time::Instant::now() + Duration::from_millis(idle_release_ms);
                        idle_release_deadline = Some(deadline);
                        idle_sleep.as_mut().reset(deadline);
                    } else {
                        idle_release_deadline = None;
                    }
                    last_sent_state = (owner.clone(), fence_epoch);
                    let msg = serde_json::json!({
                        "type": "state",
                        "owner": owner,
                        "fence_epoch": fence_epoch,
                        "is_mock": is_mock,
                    });
                    if ws_tx.send(Message::Text(msg.to_string().into())).await.is_err() {
                        break;
                    }
                }
                Some(WsWriterEvent::InputError(err_json)) => {
                    if ws_tx.send(Message::Text(err_json.into())).await.is_err() {
                        break;
                    }
                }
                Some(WsWriterEvent::ClientClosed) | None => break,
            },
            _ = &mut idle_sleep, if idle_release_deadline.is_some() && !pointer_down => {
                idle_release_deadline = None;
                match st.sessions.release_ws_human_if_idle(view.session_id, idle_release_ms) {
                    Ok(Some(updated)) => {
                        st.audit_simple(
                            Some(view.session_id),
                            &view.device_id,
                            "human",
                            "ws_human_idle_release",
                            updated.fence_epoch,
                            "released_to_idle",
                            updated.is_mock,
                        );
                        last_sent_state = (updated.owner.clone(), updated.fence_epoch);
                        st.notify_device_state_changed(&view.device_id);
                        let msg = serde_json::json!({
                            "type": "state",
                            "owner": updated.owner,
                            "fence_epoch": updated.fence_epoch,
                            "is_mock": updated.is_mock,
                        });
                        if ws_tx.send(Message::Text(msg.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        if let Ok(Some(remaining_ms)) = st
                            .sessions
                            .ws_human_idle_remaining_ms(view.session_id, idle_release_ms)
                        {
                            let deadline = tokio::time::Instant::now()
                                + Duration::from_millis(remaining_ms.max(1));
                            idle_release_deadline = Some(deadline);
                            idle_sleep.as_mut().reset(deadline);
                        }
                    }
                    Err(_) => break,
                }
            }
            ev = state_events_rx.recv() => {
                let relevant = match ev {
                    Ok(dev_id) => dev_id == view.device_id,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
                };
                if relevant {
                    match st.sessions.get_session(view.session_id) {
                        Ok(curr) => {
                            if !is_ws_human_owned(&curr.owner) {
                                idle_release_deadline = None;
                            } else if !pointer_down
                                && let Ok(Some(remaining_ms)) = st
                                    .sessions
                                    .ws_human_idle_remaining_ms(view.session_id, idle_release_ms)
                            {
                                let deadline = tokio::time::Instant::now()
                                    + Duration::from_millis(remaining_ms.max(1));
                                idle_release_deadline = Some(deadline);
                                idle_sleep.as_mut().reset(deadline);
                            }
                            let state_key = (curr.owner.clone(), curr.fence_epoch);
                            if state_key != last_sent_state {
                                last_sent_state = state_key;
                                let msg = serde_json::json!({
                                    "type": "state",
                                    "owner": curr.owner,
                                    "fence_epoch": curr.fence_epoch,
                                    "is_mock": curr.is_mock,
                                });
                                if ws_tx.send(Message::Text(msg.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            frame = rx.recv() => match frame {
                Ok(pkt) => {
                    let send_started = Instant::now();
                    if ws_tx.send(Message::Binary(pkt.to_ws_binary().into())).await.is_err() {
                        telemetry.record_frames_dropped(1);
                        break;
                    }
                    let finished_ms = now_ms();
                    let latency_ms = if !pkt.is_config && pkt.timestamp_ms > 0 {
                        finished_ms.saturating_sub(pkt.timestamp_ms)
                    } else {
                        send_started.elapsed().as_millis() as u64
                    };
                    telemetry.record_frame_sent(latency_ms, finished_ms);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    telemetry.record_frames_dropped(skipped);
                    continue;
                }
                Err(_) => break,
            },
        }
    }
    ws_reader_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_non_loopback_bind_address() {
        let err = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], 17320)),
            mock: true,
            ..Default::default()
        })
        .await
        .err()
        .unwrap_or_default();
        assert!(err.contains("loopback-only"));
    }

    #[tokio::test]
    async fn observe_succeeds_while_human_holds_control() {
        let state = AppState::from_config(&DaemonConfig {
            mock: true,
            ..Default::default()
        });
        let s = state.sessions.open_session("mock-android-01", true);
        state
            .sessions
            .human_takeover(s.session_id, "owner_active")
            .unwrap();
        let snap = build_observe_snapshot(&state, "mock-android-01", true)
            .await
            .unwrap();
        assert!(
            snap.is_mock && snap.width == 360 && snap.height == 640 && snap.png_base64.is_some()
        );
    }

    #[test]
    fn wildcard_peer_bind_advertises_non_loopback_lan_ip_never_127_0_0_1() {
        let wildcard_v4 = SocketAddr::from(([0, 0, 0, 0], 17321));
        assert_eq!(
            resolve_advertised_peer_url(wildcard_v4, Some(Ipv4Addr::new(192, 168, 1, 42))),
            "http://192.168.1.42:17321"
        );
        // Rejects loopback if passed as detected IP, falling back to bind addr (never 127.0.0.1)
        assert_eq!(
            resolve_advertised_peer_url(wildcard_v4, Some(Ipv4Addr::LOCALHOST)),
            "http://0.0.0.0:17321"
        );
        assert_eq!(
            resolve_advertised_peer_url(wildcard_v4, None),
            "http://0.0.0.0:17321"
        );
        // Explicit non-wildcard bind address is preserved verbatim
        let explicit = SocketAddr::from(([10, 0, 0, 5], 17321));
        assert_eq!(
            resolve_advertised_peer_url(explicit, Some(Ipv4Addr::new(192, 168, 1, 42))),
            "http://10.0.0.5:17321"
        );
    }

    #[test]
    fn human_input_wire_deserializes_events_and_bounded_text() {
        let key_wire: HumanInputWire =
            serde_json::from_str(r#"{"type":"key_press","key":"Enter"}"#).unwrap();
        assert_eq!(
            key_wire,
            HumanInputWire::Event(HumanInputEvent::KeyPress {
                key: "Enter".into()
            })
        );

        let text_wire: HumanInputWire =
            serde_json::from_str(r#"{"type":"text","text":"hello 世界"}"#).unwrap();
        assert_eq!(
            text_wire,
            HumanInputWire::Text(HumanTextWire::Text {
                text: "hello 世界".into()
            })
        );

        assert!(validate_human_text("hello 世界").is_ok());
        assert!(validate_human_text("").is_err());
        assert!(validate_human_text("bad\0nul").is_err());
        assert!(validate_human_text(&"a".repeat(MAX_HUMAN_TEXT_BYTES)).is_ok());
        assert!(validate_human_text(&"a".repeat(MAX_HUMAN_TEXT_BYTES + 1)).is_err());
    }

    #[tokio::test]
    async fn session_pending_approvals_strictly_isolates_sibling_sessions_while_device_query_filters()
     {
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-pending-isolation".into()),
            node_name: "pending-isolation".into(),
            audit_path: None,
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        // Open two sibling sessions (`session_a` and `session_b`) on the SAME device.
        let session_a: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "mock-android-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let session_b: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "mock-android-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // Acquire AI lease on `session_b` and trigger a real APPROVAL_REQUIRED pending entry.
        let acq_b: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/acquire",
                session_b.session_id
            ))
            .json(&serde_json::json!({ "actor": "ai-b" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lease_b = match acq_b.owner {
            mgo_core::ControlOwner::Ai { lease_id, .. } => lease_id,
            other => panic!("expected AI lease on session_b, got {other:?}"),
        };
        let blocked: AiActionResponse = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                session_b.session_id
            ))
            .json(&serde_json::json!({
                "lease_id": lease_b,
                "expected_fence_epoch": acq_b.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Text { text: "confirm_payment 123".into() },
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(
            blocked.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::ApprovalRequired,
                ..
            }
        ));

        // 1. Sibling `session_a` MUST NOT see `session_b`'s pending approval!
        let a_pending: Vec<PendingApproval> = http
            .get(format!(
                "{base}/api/v2/sessions/{}/approvals/pending",
                session_a.session_id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            a_pending.is_empty(),
            "session_a must NEVER see sibling session_b's pending approval"
        );

        // 2. Owning `session_b` DOES see its own pending approval.
        let b_pending: Vec<PendingApproval> = http
            .get(format!(
                "{base}/api/v2/sessions/{}/approvals/pending",
                session_b.session_id
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(b_pending.len(), 1);
        assert_eq!(b_pending[0].session_id, session_b.session_id);
        assert_eq!(b_pending[0].device_id, "mock-android-01");

        // 3. Unknown session ID returns 404 Not Found.
        let missing_status = http
            .get(format!(
                "{base}/api/v2/sessions/{}/approvals/pending",
                Uuid::new_v4()
            ))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(missing_status, reqwest::StatusCode::NOT_FOUND);

        // 4. Explicit local loopback device filter returns `session_b`'s pending entry for
        //    `mock-android-01` and returns empty for other devices (`mock-desktop-01`).
        let dev_pending: Vec<PendingApproval> = http
            .get(format!("{base}/api/v2/approvals/pending"))
            .query(&[("device_id", "mock-android-01")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(dev_pending.len(), 1);
        assert_eq!(dev_pending[0].pending_id, b_pending[0].pending_id);

        let other_dev_pending: Vec<PendingApproval> = http
            .get(format!("{base}/api/v2/approvals/pending"))
            .query(&[("device_id", "mock-desktop-01")])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(other_dev_pending.is_empty());

        daemon.shutdown().await;
    }

    #[tokio::test]
    async fn metrics_endpoint_reports_realtime_telemetry_and_never_leaks_secrets() {
        let dir = std::env::temp_dir().join(format!("mgo-metrics-test-{}", Uuid::new_v4()));
        let audit_path = dir.join("audit.jsonl");
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-metrics-unit".into()),
            node_name: "metrics-unit".into(),
            audit_path: Some(audit_path.clone()),
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        // Register a peer with a known shared secret to ensure /api/v2/metrics never leaks keys.
        let secret_peer_key = "ab".repeat(32);
        daemon
            .state
            .peers
            .register_confirmed_peer(
                "peer-secret-test",
                "peer-secret",
                "http://127.0.0.1:19999",
                Platform::Linux,
                &secret_peer_key,
                true,
            )
            .expect("register peer");

        // Open session, acquire AI lease, and trigger a pending high-risk approval with secret text.
        let sess: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "mock-android-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let acq: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/acquire",
                sess.session_id
            ))
            .json(&serde_json::json!({ "actor": "metrics-ai" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lease_id = match acq.owner {
            mgo_core::ControlOwner::Ai { lease_id, .. } => lease_id,
            other => panic!("expected AI owner, got {other:?}"),
        };

        let secret_payload = "confirm_payment ULTRA_SECRET_CLIPBOARD_TOKEN_98765";
        let blocked_resp = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                sess.session_id
            ))
            .json(&serde_json::json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Text { text: secret_payload.into() },
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(blocked_resp.status(), reqwest::StatusCode::FORBIDDEN);

        // Issue a signed approval token so we can verify its HMAC signature/nonce never appear in metrics.
        let issued_tok: ApprovalToken = http
            .post(format!(
                "{base}/api/v2/sessions/{}/human/approve",
                sess.session_id
            ))
            .json(&serde_json::json!({
                "action": Action::Text { text: secret_payload.into() },
                "approver": "unit-owner",
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // Connect a WS mirror client and wait for a binary frame so frames_sent > 0.
        let ws_url = format!(
            "ws://{}/ws/v2/sessions/{}/mirror",
            daemon.addr, sess.session_id
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect WS");
        let mut saw_binary = false;
        for _ in 0..8 {
            if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(_)))) =
                tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await
            {
                saw_binary = true;
                break;
            }
        }
        assert!(saw_binary, "expected WS binary frame");

        // Query GET /api/v2/metrics and verify both structured DTO and raw redaction invariants.
        let raw_body = http
            .get(format!("{base}/api/v2/metrics"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();

        assert!(!raw_body.contains(secret_payload));
        assert!(!raw_body.contains("ULTRA_SECRET_CLIPBOARD_TOKEN_98765"));
        assert!(!raw_body.contains(&issued_tok.signature));
        assert!(!raw_body.contains(&issued_tok.nonce));
        assert!(!raw_body.contains(&secret_peer_key));
        assert!(!raw_body.contains(&lease_id.to_string()));

        let metrics: DaemonMetrics = serde_json::from_str(&raw_body).expect("parse DaemonMetrics");
        assert!(metrics.is_mock);
        assert_eq!(metrics.active_sessions, 1);
        assert_eq!(metrics.total_ws_mirror_clients, 1);
        assert_eq!(metrics.pending_approvals, 1);
        assert!(metrics.audit.total_entries >= 4);
        assert!(metrics.audit.current_file_bytes > 0);
        assert_eq!(metrics.sessions.len(), 1);
        let sm = &metrics.sessions[0];
        assert_eq!(sm.session_id, sess.session_id);
        assert_eq!(sm.device_id, "mock-android-01");
        assert_eq!(sm.owner_kind, "ai");
        assert_eq!(sm.fence_epoch, acq.fence_epoch);
        assert!(sm.frames_sent >= 1);
        assert!(sm.ws_latency_p50_ms <= sm.ws_latency_p95_ms);
        assert!(sm.last_activity_ms > 0);

        let _ = ws.close(None).await;
        daemon.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ws_human_idle_release_ms_parser_applies_default_and_clamps_bounds() {
        assert_eq!(
            parse_ws_human_idle_release_ms(None),
            DEFAULT_WS_HUMAN_IDLE_RELEASE_MS
        );
        assert_eq!(
            parse_ws_human_idle_release_ms(Some("")),
            DEFAULT_WS_HUMAN_IDLE_RELEASE_MS
        );
        assert_eq!(
            parse_ws_human_idle_release_ms(Some("not-a-number")),
            DEFAULT_WS_HUMAN_IDLE_RELEASE_MS
        );
        assert_eq!(
            parse_ws_human_idle_release_ms(Some("10")),
            MIN_WS_HUMAN_IDLE_RELEASE_MS
        );
        assert_eq!(
            parse_ws_human_idle_release_ms(Some("9999999")),
            MAX_WS_HUMAN_IDLE_RELEASE_MS
        );
        assert_eq!(parse_ws_human_idle_release_ms(Some(" 250 ")), 250);
    }

    #[test]
    fn remediation_hints_cover_ios_runner_android_oem_and_conflicts() {
        let ios_hint = remediation_hint_for_error(
            ErrorCode::DeviceUnavailable,
            "iOS XCUITest runner on 00008101:8187 refused usbmuxd connect (code=3)",
        )
        .expect("ios hint");
        assert!(ios_hint.contains("XCUITest"));

        let android_hint = remediation_hint_for_error(
            ErrorCode::DeviceUnavailable,
            "java.lang.SecurityException: INJECT_EVENTS permission denied",
        )
        .expect("android hint");
        assert!(android_hint.contains("Disable permission monitoring"));

        let unauth_hint = remediation_hint_for_error(
            ErrorCode::DeviceUnauthorized,
            "TCC Accessibility not granted",
        )
        .expect("tcc hint");
        assert!(unauth_hint.contains("Accessibility"));

        let conflict_hint = remediation_hint_for_error(
            ErrorCode::DeviceUnavailable,
            "Detected conflicting app running: iPhone Mirroring",
        )
        .expect("conflict hint");
        assert!(conflict_hint.contains("iPhone Mirroring"));
    }

    struct FailingInputBackend {
        device: DeviceDescriptor,
        inject_delay: Duration,
        error_msg: String,
        tx: broadcast::Sender<mgo_core::FramePacket>,
    }

    impl ControlBackend for FailingInputBackend {
        fn name(&self) -> &'static str {
            "failing-input-test"
        }

        fn discover<'life0, 'async_trait>(
            &'life0 self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Vec<DeviceDescriptor>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let dev = self.device.clone();
            Box::pin(async move { vec![dev] })
        }

        fn start_stream<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::StreamHandle, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let rx = self.tx.subscribe();
            let (w, h) = (self.device.width, self.device.height);
            Box::pin(async move {
                Ok(mgo_core::StreamHandle {
                    rx,
                    width: w,
                    height: h,
                    codec: mgo_core::VideoCodecKind::Png,
                    initial_config: None,
                    initial_keyframe: None,
                })
            })
        }

        fn stop_stream<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), BackendError>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(()) })
        }

        fn latest_rgba<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::RgbaFrame, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Err(BackendError::Unavailable("no frame".into())) })
        }

        fn ui_tree<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Vec<mgo_core::UiNode>, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(Vec::new()) })
        }

        fn inject_human_input<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
            _event: &'life2 HumanInputEvent,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), BackendError>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            let delay = self.inject_delay;
            let msg = self.error_msg.clone();
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Err(BackendError::Unavailable(msg))
            })
        }

        fn execute_action<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
            _action: &'life2 Action,
            _simulate_unknown: bool,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::ActionExecResult, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            let msg = self.error_msg.clone();
            Box::pin(async move { Err(BackendError::Unavailable(msg)) })
        }

        fn latency_stats<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = mgo_core::LatencyStats> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { mgo_core::LatencyStats::default() })
        }
    }

    #[tokio::test]
    async fn ws_and_rest_input_errors_are_audited_rate_limited_and_never_stall_frames() {
        let (frame_tx, _) = broadcast::channel::<mgo_core::FramePacket>(32);
        let device = DeviceDescriptor {
            id: "ios:TEST-FAIL-01".into(),
            name: "Test iPhone".into(),
            platform: Platform::Ios,
            target_kind: TargetKind::AttachedPhone,
            state: ConnectionState::Ready,
            is_mock: false,
            width: 1170,
            height: 2532,
            node_id: "node-err-test".into(),
            remote_peer_id: None,
            capabilities: mgo_core::DeviceCapabilities {
                video_stream: true,
                screenshot_rgba: true,
                ui_tree: false,
                touch: false,
                pointer: false,
                keyboard: false,
                text_input: false,
                launch_app: false,
                clipboard_readback: false,
                human_preemption: true,
            },
            detail: None,
            display_corner_radii_px: Some([142.0; 4]),
        };
        let backend = Arc::new(CompositeBackend::new(vec![Arc::new(FailingInputBackend {
            device: device.clone(),
            inject_delay: Duration::from_millis(200),
            error_msg: "iOS XCUITest runner on TEST-FAIL-01:8187 refused usbmuxd connect (code=3)"
                .into(),
            tx: frame_tx.clone(),
        })]));

        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: false,
            node_id: Some("node-err-test".into()),
            node_name: "err-test".into(),
            audit_path: None,
            ..Default::default()
        };
        let mut state = AppState::from_config(&cfg);
        state.backend = backend;
        let daemon = start_daemon_with_state(cfg, state)
            .await
            .expect("start daemon with failing backend");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let sess: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "ios:TEST-FAIL-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // 1. REST POST /human/input fails with 503 + actionable hint, audits failure,
        //    and does NOT leave session stuck in Human owner!
        let rest_resp = http
            .post(format!(
                "{base}/api/v2/sessions/{}/human/input",
                sess.session_id
            ))
            .json(&serde_json::json!({ "type": "key_press", "key": "Home" }))
            .send()
            .await
            .unwrap();
        assert_eq!(rest_resp.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        let rest_json: serde_json::Value = rest_resp.json().await.unwrap();
        assert_eq!(rest_json["code"], "DEVICE_UNAVAILABLE");
        assert!(
            rest_json["hint"]
                .as_str()
                .is_some_and(|h| h.contains("XCUITest")),
            "expected actionable XCUITest hint, got {rest_json}"
        );
        let after_rest: SessionView = http
            .get(format!("{base}/api/v2/sessions/{}", sess.session_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            after_rest.owner,
            ControlOwner::Idle,
            "failed REST human input must not leave session stuck in Human owner"
        );

        // 2. REST AI action failure also returns actionable remediation hint.
        let acq: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/acquire",
                sess.session_id
            ))
            .json(&serde_json::json!({ "actor": "ai-hint-test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lease_id = match acq.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            other => panic!("expected AI owner, got {other:?}"),
        };
        let act_resp = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                sess.session_id
            ))
            .json(&serde_json::json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Home,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(act_resp.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        let act_json: AiActionResponse = act_resp.json().await.unwrap();
        assert!(
            act_json
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("XCUITest")),
            "expected hint on AiActionResponse, got {act_json:?}"
        );

        // 3. Mirror WS: slow failing input does NOT stall video frames, emits rate-limited
        //    structured `input_error`, and audits `failed:DEVICE_UNAVAILABLE` (never `injected`)!
        let ws_url = format!(
            "ws://{}/ws/v2/sessions/{}/mirror",
            daemon.addr, sess.session_id
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect WS");
        // Consume initial `init` message.
        let _ = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap();

        // Send a burst of 3 failing inputs back-to-back (each backend call takes 200ms).
        for _ in 0..3 {
            ws.send(tokio_tungstenite::tungstenite::Message::Text(
                r#"{"type":"key_press","key":"Back"}"#.into(),
            ))
            .await
            .unwrap();
        }
        // Immediately push a binary video frame while the 200ms input call is still in flight
        // and verify it arrives within <120ms (proving input does NOT stall video delivery!).
        let frame_sent_at = Instant::now();
        let _ = frame_tx.send(mgo_core::FramePacket {
            seq: 1,
            timestamp_ms: now_ms(),
            codec: mgo_core::VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: 1170,
            height: 2532,
            payload: bytes::Bytes::from_static(b"PNGDATA"),
        });

        let mut saw_fast_frame = false;
        let mut input_errors: Vec<serde_json::Value> = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(900);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(rem, ws.next()).await {
                Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(_)))) => {
                    if frame_sent_at.elapsed() < Duration::from_millis(150) {
                        saw_fast_frame = true;
                    }
                }
                Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
                        && v.get("type").and_then(|t| t.as_str()) == Some("input_error")
                    {
                        input_errors.push(v);
                    }
                }
                _ => break,
            }
        }
        assert!(
            saw_fast_frame,
            "video frame must arrive immediately without stalling on 200ms input backend call"
        );
        assert_eq!(
            input_errors.len(),
            1,
            "rate limiting must emit at most 1 input_error per 2s burst, got {input_errors:?}"
        );
        assert_eq!(input_errors[0]["code"], "DEVICE_UNAVAILABLE");
        assert!(
            input_errors[0]["hint"]
                .as_str()
                .is_some_and(|h| h.contains("XCUITest"))
        );

        // Audit log must record real `failed:DEVICE_UNAVAILABLE` and NEVER false `injected`.
        let audit: AuditReport = http
            .get(format!("{base}/api/v2/audit"))
            .query(&[("session_id", sess.session_id.to_string())])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let input_entries: Vec<_> = audit
            .entries
            .iter()
            .filter(|e| {
                matches!(
                    e.event_type.as_str(),
                    "human_input" | "ws_human_input" | "ws_human_preempt_input"
                )
            })
            .collect();
        assert!(!input_entries.is_empty());
        assert!(
            input_entries
                .iter()
                .all(|e| e.outcome_summary == "failed:DEVICE_UNAVAILABLE"),
            "audit must never falsely record 'injected' on failed inputs: {input_entries:?}"
        );

        let _ = ws.close(None).await;
        daemon.shutdown().await;
    }

    struct SlowOrderedInputBackend {
        device: DeviceDescriptor,
        inject_delay: Duration,
        tx: broadcast::Sender<mgo_core::FramePacket>,
        recorded: Arc<std::sync::Mutex<Vec<HumanInputEvent>>>,
    }

    impl mgo_core::ControlBackend for SlowOrderedInputBackend {
        fn name(&self) -> &'static str {
            "slow-ordered-test"
        }

        fn discover<'life0, 'async_trait>(
            &'life0 self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Vec<DeviceDescriptor>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            let dev = self.device.clone();
            Box::pin(async move { vec![dev] })
        }

        fn start_stream<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::StreamHandle, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let rx = self.tx.subscribe();
            let (w, h) = (self.device.width, self.device.height);
            Box::pin(async move {
                Ok(mgo_core::StreamHandle {
                    rx,
                    width: w,
                    height: h,
                    codec: mgo_core::VideoCodecKind::Png,
                    initial_config: None,
                    initial_keyframe: None,
                })
            })
        }

        fn stop_stream<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), BackendError>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(()) })
        }

        fn latest_rgba<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::RgbaFrame, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let (w, h) = (self.device.width, self.device.height);
            Box::pin(async move {
                Ok(mgo_core::RgbaFrame {
                    width: w,
                    height: h,
                    rgba: vec![0u8; (w * h * 4) as usize],
                    captured_at_ms: now_ms(),
                })
            })
        }

        fn ui_tree<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Vec<mgo_core::UiNode>, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok(vec![]) })
        }

        fn inject_human_input<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
            event: &'life2 HumanInputEvent,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(), BackendError>> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            let delay = self.inject_delay;
            let ev = event.clone();
            let rec = Arc::clone(&self.recorded);
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                rec.lock().expect("recorded lock").push(ev);
                Ok(())
            })
        }

        fn execute_action<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
            _action: &'life2 Action,
            _simulate_unknown: bool,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<mgo_core::ActionExecResult, BackendError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move {
                Ok(mgo_core::ActionExecResult {
                    unknown_outcome: false,
                    detail: "ok".into(),
                })
            })
        }

        fn latency_stats<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _device_id: &'life1 str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = mgo_core::LatencyStats> + Send + 'async_trait>,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { mgo_core::LatencyStats::default() })
        }
    }

    #[tokio::test]
    async fn rest_human_input_preempts_at_0ms_and_auto_releases_and_ws_preserves_strict_fifo() {
        let (frame_tx, _) = broadcast::channel::<mgo_core::FramePacket>(32);
        let recorded = Arc::new(std::sync::Mutex::new(Vec::<HumanInputEvent>::new()));
        let device = DeviceDescriptor {
            id: "android:TEST-FIFO-01".into(),
            name: "Test Android".into(),
            platform: Platform::Android,
            target_kind: TargetKind::AttachedPhone,
            state: ConnectionState::Ready,
            is_mock: false,
            width: 576,
            height: 1280,
            node_id: "node-fifo-test".into(),
            remote_peer_id: None,
            capabilities: mgo_core::DeviceCapabilities {
                video_stream: true,
                screenshot_rgba: true,
                ui_tree: true,
                touch: true,
                pointer: true,
                keyboard: true,
                text_input: true,
                launch_app: true,
                clipboard_readback: false,
                human_preemption: true,
            },
            detail: None,
            display_corner_radii_px: Some([54.4; 4]),
        };

        // Part A: 0ms REST preemption during a 250ms slow inject_human_input + automatic idle
        // release back to Idle (while explicit POST /human/takeover remains latched).
        let backend_slow = Arc::new(CompositeBackend::new(vec![Arc::new(
            SlowOrderedInputBackend {
                device: device.clone(),
                inject_delay: Duration::from_millis(250),
                tx: frame_tx.clone(),
                recorded: Arc::clone(&recorded),
            },
        )]));
        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: false,
            node_id: Some("node-fifo-test".into()),
            node_name: "fifo-test".into(),
            audit_path: None,
            ..Default::default()
        };
        let mut state = AppState::from_config(&cfg).with_ws_human_idle_release_ms(180);
        state.backend = backend_slow;
        let daemon = start_daemon_with_state(cfg.clone(), state)
            .await
            .expect("start daemon for preemption test");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let sess: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "android:TEST-FIFO-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let acq: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/acquire",
                sess.session_id
            ))
            .json(&serde_json::json!({ "actor": "ai-preempt-test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let lease_id = match acq.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            other => panic!("expected AI owner, got {other:?}"),
        };

        // Fire slow REST human_input in background (takes 250ms in backend).
        let http_bg = http.clone();
        let input_url = format!("{base}/api/v2/sessions/{}/human/input", sess.session_id);
        let rest_task = tokio::spawn(async move {
            http_bg
                .post(input_url)
                .json(&serde_json::json!({ "type": "pointer_down", "x": 100, "y": 200 }))
                .send()
                .await
                .unwrap()
        });

        // After only 35ms (while backend inject_human_input is STILL in flight), an AI action
        // MUST already be preempted with 409 HUMAN_CONTROL_ACTIVE (0ms preemption!).
        tokio::time::sleep(Duration::from_millis(35)).await;
        let ai_resp = http
            .post(format!(
                "{base}/api/v2/sessions/{}/ai/action",
                sess.session_id
            ))
            .json(&serde_json::json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acq.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": Action::Home,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            ai_resp.status(),
            reqwest::StatusCode::CONFLICT,
            "AI action must be fenced immediately at 0ms while slow REST human_input is in flight"
        );
        let rest_res = rest_task.await.unwrap();
        assert_eq!(rest_res.status(), reqwest::StatusCode::OK);

        // Wait past the 180ms transient idle release timeout and verify ownership auto-decays to Idle!
        tokio::time::sleep(Duration::from_millis(260)).await;
        let after_idle: SessionView = http
            .get(format!("{base}/api/v2/sessions/{}", sess.session_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            after_idle.owner,
            ControlOwner::Idle,
            "transient REST human input must auto-release to Idle instead of permanently locking AI"
        );

        // Contrast with explicit POST /human/takeover: must stay latched past 180ms!
        let took: SessionView = http
            .post(format!(
                "{base}/api/v2/sessions/{}/human/takeover",
                sess.session_id
            ))
            .json(&serde_json::json!({ "reason": "manual_takeover" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(matches!(took.owner, ControlOwner::Human { .. }));
        tokio::time::sleep(Duration::from_millis(260)).await;
        let still_taken: SessionView = http
            .get(format!("{base}/api/v2/sessions/{}", sess.session_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            matches!(still_taken.owner, ControlOwner::Human { .. }),
            "explicit POST /human/takeover must remain permanently latched"
        );
        daemon.shutdown().await;

        // Part B: Bursting > WS_INPUT_QUEUE_CAPACITY (76 alternating Down/Up events) over WS
        // must preserve 100% strict FIFO ordering with zero dropped or reordered events!
        let fifo_recorded = Arc::new(std::sync::Mutex::new(Vec::<HumanInputEvent>::new()));
        let backend_fifo = Arc::new(CompositeBackend::new(vec![Arc::new(
            SlowOrderedInputBackend {
                device: device.clone(),
                inject_delay: Duration::from_millis(2),
                tx: frame_tx.clone(),
                recorded: Arc::clone(&fifo_recorded),
            },
        )]));
        let mut fifo_state = AppState::from_config(&cfg);
        fifo_state.backend = backend_fifo;
        let fifo_daemon = start_daemon_with_state(cfg, fifo_state)
            .await
            .expect("start daemon for FIFO test");
        let fifo_base = fifo_daemon.base_url();
        let fifo_sess: SessionView = http
            .post(format!("{fifo_base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "android:TEST-FIFO-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ws_url = format!(
            "ws://{}/ws/v2/sessions/{}/mirror",
            fifo_daemon.addr, fifo_sess.session_id
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect FIFO WS");
        let _ = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap();

        // Send 38 Down+Up pairs (76 events > WS_INPUT_QUEUE_CAPACITY=64).
        let pairs = 38i32;
        let mut expected = Vec::with_capacity((pairs * 2) as usize);
        for i in 0..pairs {
            let down = HumanInputEvent::PointerDown { x: i, y: i * 10 };
            let up = HumanInputEvent::PointerUp { x: i, y: i * 10 };
            ws.send(tokio_tungstenite::tungstenite::Message::Text(
                serde_json::to_string(&down).unwrap().into(),
            ))
            .await
            .unwrap();
            ws.send(tokio_tungstenite::tungstenite::Message::Text(
                serde_json::to_string(&up).unwrap().into(),
            ))
            .await
            .unwrap();
            expected.push(down);
            expected.push(up);
        }

        // Wait for the ordered worker to drain all 76 events.
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < wait_deadline {
            if fifo_recorded.lock().unwrap().len() >= expected.len() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let actual = fifo_recorded.lock().unwrap().clone();
        assert_eq!(
            actual, expected,
            "WS non-move events beyond WS_INPUT_QUEUE_CAPACITY must preserve strict FIFO ordering"
        );

        let _ = ws.close(None).await;
        fifo_daemon.shutdown().await;
    }

    #[tokio::test]
    async fn ws_human_text_validation_unknown_outcome_and_fast_path_emit_input_error_and_audit() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TextInspectBackend {
            device: DeviceDescriptor,
            tx: broadcast::Sender<mgo_core::FramePacket>,
            fast_text_calls: Arc<AtomicUsize>,
            execute_action_calls: Arc<AtomicUsize>,
            fail_mode: Arc<std::sync::Mutex<&'static str>>,
        }

        impl ControlBackend for TextInspectBackend {
            fn name(&self) -> &'static str {
                "text_inspect_mock"
            }
            fn is_mock(&self) -> bool {
                true
            }
            fn discover<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Vec<DeviceDescriptor>> + Send + 'async_trait>,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                let dev = self.device.clone();
                Box::pin(async move { vec![dev] })
            }
            fn start_stream<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<mgo_core::StreamHandle, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                let rx = self.tx.subscribe();
                let (w, h) = (self.device.width, self.device.height);
                Box::pin(async move {
                    Ok(mgo_core::StreamHandle {
                        rx,
                        width: w,
                        height: h,
                        codec: mgo_core::VideoCodecKind::Png,
                        initial_config: None,
                        initial_keyframe: None,
                    })
                })
            }
            fn stop_stream<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<(), BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move { Ok(()) })
            }
            fn latest_rgba<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<mgo_core::RgbaFrame, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move {
                    Ok(mgo_core::RgbaFrame {
                        width: 4,
                        height: 4,
                        captured_at_ms: now_ms(),
                        rgba: vec![0u8; 4 * 4 * 4],
                    })
                })
            }
            fn ui_tree<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<Vec<mgo_core::UiNode>, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move { Ok(Vec::new()) })
            }
            fn inject_human_input<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
                _event: &'life2 HumanInputEvent,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<(), BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move { Ok(()) })
            }
            fn inject_human_text<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
                _text: &'life2 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<(), BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                self.fast_text_calls.fetch_add(1, Ordering::SeqCst);
                let mode = *self.fail_mode.lock().unwrap();
                Box::pin(async move {
                    match mode {
                        "ok" => Ok(()),
                        "unknown" => Err(BackendError::Unavailable(
                            "text injection outcome unknown: clipboard paste ack timed out".into(),
                        )),
                        _ => Err(BackendError::Unavailable(
                            "XCUITest focus failure (HTTP 422)".into(),
                        )),
                    }
                })
            }
            fn execute_action<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
                _action: &'life2 Action,
                simulate_unknown: bool,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<mgo_core::ActionExecResult, BackendError>,
                        > + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                self.execute_action_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    if simulate_unknown {
                        Ok(mgo_core::ActionExecResult::unknown(
                            "clipboard paste ack timed out",
                        ))
                    } else {
                        Ok(mgo_core::ActionExecResult::ok("ok"))
                    }
                })
            }
            fn latency_stats<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = mgo_core::LatencyStats> + Send + 'async_trait>,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async move { mgo_core::LatencyStats::default() })
            }
        }

        let (frame_tx, _) = broadcast::channel::<mgo_core::FramePacket>(8);
        let fast_calls = Arc::new(AtomicUsize::new(0));
        let exec_calls = Arc::new(AtomicUsize::new(0));
        let fail_mode = Arc::new(std::sync::Mutex::new("ok"));
        let device = DeviceDescriptor {
            id: "android:text-test-1".into(),
            name: "Text Test Phone".into(),
            platform: Platform::Android,
            target_kind: TargetKind::AttachedPhone,
            state: ConnectionState::Ready,
            is_mock: true,
            width: 1080,
            height: 2400,
            node_id: "node-text".into(),
            remote_peer_id: None,
            capabilities: mgo_core::DeviceCapabilities {
                video_stream: true,
                screenshot_rgba: true,
                touch: true,
                keyboard: true,
                text_input: true,
                human_preemption: true,
                ..mgo_core::DeviceCapabilities::default()
            },
            detail: None,
            display_corner_radii_px: None,
        };
        let backend = Arc::new(CompositeBackend::new(vec![Arc::new(TextInspectBackend {
            device,
            tx: frame_tx,
            fast_text_calls: Arc::clone(&fast_calls),
            execute_action_calls: Arc::clone(&exec_calls),
            fail_mode: Arc::clone(&fail_mode),
        })]));
        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            node_id: Some("node-text".into()),
            node_name: "text-test".into(),
            audit_path: None,
            ..Default::default()
        };
        let mut state = AppState::from_config(&cfg);
        state.backend = backend;
        let daemon = start_daemon_with_state(cfg, state)
            .await
            .expect("start text daemon");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = daemon.base_url();
        let sess: SessionView = client
            .post(format!("{base}/api/v2/sessions"))
            .json(&serde_json::json!({ "device_id": "android:text-test-1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let ws_url = format!(
            "ws://{}/ws/v2/sessions/{}/mirror",
            daemon.addr, sess.session_id
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
            .await
            .expect("connect WS");
        let _ = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap();

        // 1. Invalid text (empty) over WS MUST emit `input_error` (`INVALID_INPUT`) + audit,
        //    never silently dropped!
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::json!({ "type": "text", "text": "" })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

        let mut got_invalid = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) =
                tokio::time::timeout(Duration::from_millis(200), ws.next()).await
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
                && v.get("type").and_then(|t| t.as_str()) == Some("input_error")
            {
                got_invalid = Some(v);
                break;
            }
        }
        let invalid_err = got_invalid.expect("empty WS text must emit input_error");
        assert_eq!(invalid_err["code"], "INVALID_INPUT");

        // 2. Valid WS text routes through fast `inject_human_text` (ZERO `execute_action` calls!)
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::json!({ "type": "text", "text": "你好" })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let wait_ok = Instant::now() + Duration::from_secs(2);
        while Instant::now() < wait_ok && fast_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(fast_calls.load(Ordering::SeqCst), 1);
        assert_eq!(exec_calls.load(Ordering::SeqCst), 0);

        // 3. Unknown outcome / backend failure on WS text MUST emit `input_error` (`DEVICE_UNAVAILABLE`)
        //    instead of being swallowed by `.map(|_| ())`!
        *fail_mode.lock().unwrap() = "unknown";
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::json!({ "type": "text", "text": "你好超时" })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
        let mut got_unknown = None;
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline2 {
            if let Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) =
                tokio::time::timeout(Duration::from_millis(200), ws.next()).await
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
                && v.get("type").and_then(|t| t.as_str()) == Some("input_error")
            {
                got_unknown = Some(v);
                break;
            }
        }
        let unknown_err = got_unknown.expect("unknown outcome on WS text must emit input_error");
        assert_eq!(unknown_err["code"], "DEVICE_UNAVAILABLE");
        assert!(
            unknown_err["message"]
                .as_str()
                .unwrap_or("")
                .contains("clipboard paste ack timed out")
        );

        // 4. REST human text also routes through `inject_human_text` and fails closed on unknown
        let rest_resp = client
            .post(format!(
                "{base}/api/v2/sessions/{}/human/input",
                sess.session_id
            ))
            .json(&serde_json::json!({ "type": "text", "text": "rest超时" }))
            .send()
            .await
            .unwrap();
        assert_eq!(rest_resp.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);

        // Audit trail records `failed:INVALID_INPUT` and `failed:DEVICE_UNAVAILABLE`
        let audit_json: serde_json::Value = client
            .get(format!("{base}/api/v2/audit"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let entries = audit_json["entries"].as_array().unwrap();
        assert!(
            entries.iter().any(|e| {
                e["event_type"] == "ws_human_text" && e["outcome_summary"] == "failed:INVALID_INPUT"
            }),
            "expected failed:INVALID_INPUT audit entry, got {entries:?}"
        );
        assert!(
            entries.iter().any(|e| {
                e["event_type"] == "ws_human_text" && e["outcome_summary"] == "injected"
            }),
            "expected injected ws_human_text audit entry, got {entries:?}"
        );
        assert!(
            entries.iter().any(|e| {
                e["event_type"] == "ws_human_text"
                    && e["outcome_summary"] == "failed:DEVICE_UNAVAILABLE"
            }),
            "expected failed:DEVICE_UNAVAILABLE ws_human_text audit entry, got {entries:?}"
        );
        assert!(
            entries.iter().any(|e| {
                e["event_type"] == "human_text"
                    && e["outcome_summary"] == "failed:DEVICE_UNAVAILABLE"
            }),
            "expected failed:DEVICE_UNAVAILABLE rest human_text audit entry, got {entries:?}"
        );

        let _ = ws.close(None).await;
        daemon.shutdown().await;
    }

    #[tokio::test]
    async fn readiness_v2_fleet_multi_iphone_isolation_and_mobile_sync_lifecycle() {
        use mgo_core::{
            AccountSlotsResponse, DeviceCapabilities, FleetReadinessReport, MobileCheckItem,
            MobileReadinessReport, MobileSyncResponse, OverallReadinessStatus,
        };

        struct DynamicFleetBackend {
            devices: std::sync::Mutex<Vec<DeviceDescriptor>>,
        }

        impl ControlBackend for DynamicFleetBackend {
            fn name(&self) -> &'static str {
                "dynamic_fleet_test"
            }

            fn discover<'life0, 'async_trait>(
                &'life0 self,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Vec<DeviceDescriptor>> + Send + 'async_trait>,
            >
            where
                'life0: 'async_trait,
                Self: 'async_trait,
            {
                let devs = self.devices.lock().unwrap().clone();
                Box::pin(async move { devs })
            }

            fn start_stream<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<mgo_core::StreamHandle, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Err(BackendError::Unavailable("not used".into())) })
            }

            fn stop_stream<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<(), BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }

            fn latest_rgba<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<mgo_core::RgbaFrame, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Err(BackendError::Unavailable("not used".into())) })
            }

            fn ui_tree<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<Vec<mgo_core::UiNode>, BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(vec![]) })
            }

            fn inject_human_input<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
                _event: &'life2 HumanInputEvent,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = Result<(), BackendError>>
                        + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(()) })
            }

            fn execute_action<'life0, 'life1, 'life2, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
                _action: &'life2 Action,
                _simulate_unknown: bool,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<mgo_core::ActionExecResult, BackendError>,
                        > + Send
                        + 'async_trait,
                >,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                'life2: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { Ok(mgo_core::ActionExecResult::ok("ok")) })
            }

            fn latency_stats<'life0, 'life1, 'async_trait>(
                &'life0 self,
                _device_id: &'life1 str,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = mgo_core::LatencyStats> + Send + 'async_trait>,
            >
            where
                'life0: 'async_trait,
                'life1: 'async_trait,
                Self: 'async_trait,
            {
                Box::pin(async { mgo_core::LatencyStats::default() })
            }
        }

        let oppo_serial = "TEST_OPPO_READY_01";
        let ios_a_udid = "00008101-001122334455AAAA";
        let ios_b_udid = "40charlegacy000000000000000000000000BBBB";

        mgo_backends::android::record_android_probe_snapshot(
            mgo_backends::android::AndroidProbeSnapshot {
                serial: oppo_serial.into(),
                model: "OPPO PDYM20".into(),
                brand: Some("OPPO".into()),
                manufacturer: Some("OPPO".into()),
                os_version: Some("12".into()),
                state: ConnectionState::Ready,
                raw_state: "device".into(),
                has_scrcpy_jar: true,
                inject_events_denied: false,
                awake: Some(true),
                stream_active: false,
                updated_at_ms: now_ms(),
            },
        );
        mgo_backends::ios::record_ios_probe_snapshot(mgo_backends::ios::IosProbeSnapshot {
            udid: ios_a_udid.into(),
            name: "iPhone 12 Pro".into(),
            model_code: Some("iPhone13,3".into()),
            os_version: Some("18.3.1".into()),
            device_class: Some("iPhone".into()),
            usb_attached: true,
            available: true,
            has_capture_toolchain: true,
            runner_connected: true,
            supervisor_diagnostic: None,
            xcdevice_busy_note: None,
            conflict_apps: vec![],
            updated_at_ms: now_ms(),
        });
        mgo_backends::ios::record_ios_probe_snapshot(mgo_backends::ios::IosProbeSnapshot {
            udid: ios_b_udid.into(),
            name: "iPhone 8 Plus".into(),
            model_code: Some("iPhone10,2".into()),
            os_version: Some("16.7.10".into()),
            device_class: Some("iPhone".into()),
            usb_attached: true,
            available: true,
            has_capture_toolchain: true,
            runner_connected: false,
            supervisor_diagnostic: Some("error: No Accounts".into()),
            xcdevice_busy_note: None,
            conflict_apps: vec![],
            updated_at_ms: now_ms(),
        });

        let initial_devices = vec![
            DeviceDescriptor {
                id: format!("android:{oppo_serial}"),
                name: "OPPO PDYM20".into(),
                platform: Platform::Android,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: false,
                width: 1080,
                height: 2400,
                node_id: "node-readiness-test".into(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: true,
                    touch: true,
                    ..DeviceCapabilities::default()
                },
                detail: None,
                display_corner_radii_px: None,
            },
            DeviceDescriptor {
                id: format!("ios:{ios_a_udid}"),
                name: "iPhone 12 Pro".into(),
                platform: Platform::Ios,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: false,
                width: 1170,
                height: 2532,
                node_id: "node-readiness-test".into(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: true,
                    touch: true,
                    ..DeviceCapabilities::default()
                },
                detail: None,
                display_corner_radii_px: None,
            },
            DeviceDescriptor {
                id: format!("ios:{ios_b_udid}"),
                name: "iPhone 8 Plus".into(),
                platform: Platform::Ios,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: false,
                width: 1080,
                height: 1920,
                node_id: "node-readiness-test".into(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: true,
                    touch: false,
                    ..DeviceCapabilities::default()
                },
                detail: Some("Apple XCUITest runner: error: No Accounts".into()),
                display_corner_radii_px: None,
            },
        ];

        let fleet = Arc::new(DynamicFleetBackend {
            devices: std::sync::Mutex::new(initial_devices),
        });
        let peers = Arc::new(PeerRegistry::new());
        let composite = Arc::new(CompositeBackend::new(vec![
            Arc::clone(&fleet) as Arc<dyn ControlBackend>
        ]));
        let cfg = DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: false,
            node_name: "readiness-test".into(),
            ..DaemonConfig::default()
        };
        let state =
            AppState::from_config_with_parts(&cfg, "node-readiness-test".into(), peers, composite)
                .with_mobile_sync_ttl(Duration::from_millis(250));
        let daemon = start_daemon_with_state(cfg, state).await.unwrap();
        let base = daemon.base_url();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Bind two DIFFERENT Apple IDs on Device A vs Device B (strict per-UDID isolation)
        let bind_a = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_a_udid}/account-binding"
            ))
            .json(&serde_json::json!({
                "bound_account_label": "a@example.com",
                "team_id": "TEAMA11111",
                "status": "signed_in"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bind_a.status(), reqwest::StatusCode::OK);

        let bind_b = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_b_udid}/account-binding"
            ))
            .json(&serde_json::json!({
                "bound_account_label": "b@example.com",
                "team_id": "TEAMB22222",
                "status": "needs_two_factor"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bind_b.status(), reqwest::StatusCode::OK);

        // Password / token fields MUST be rejected (metadata-only!)
        let secret_reject = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_a_udid}/account-binding"
            ))
            .json(&serde_json::json!({
                "bound_account_label": "a@example.com",
                "password": "never-allow-plaintext"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(secret_reject.status(), reqwest::StatusCode::BAD_REQUEST);

        // GET /api/v2/readiness/accounts confirms isolated per-UDID slots
        let accounts: AccountSlotsResponse = client
            .get(format!("{base}/api/v2/readiness/accounts"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let slot_a = accounts
            .accounts
            .iter()
            .find(|s| s.isolation_key == format!("ios:{ios_a_udid}"))
            .expect("slot A");
        let slot_b = accounts
            .accounts
            .iter()
            .find(|s| s.isolation_key == format!("ios:{ios_b_udid}"))
            .expect("slot B");
        assert_eq!(slot_a.bound_account_label.as_deref(), Some("a@example.com"));
        assert_eq!(slot_a.status, AccountSlotStatus::SignedIn);
        assert_eq!(slot_b.bound_account_label.as_deref(), Some("b@example.com"));
        assert_eq!(slot_b.status, AccountSlotStatus::NeedsTwoFactor);

        // 2. GET /api/v2/readiness returns dynamic steps + fast (<150ms) cached second poll
        let report1: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(report1.schema_version, DYNAMIC_READINESS_SCHEMA_VERSION);
        assert_eq!(report1.total_device_count, 3);
        assert!(!report1.all_ready);

        let t0 = Instant::now();
        let _report_cached: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(150),
            "cached GET /api/v2/readiness must complete in <150ms"
        );

        let oppo = report1
            .devices
            .iter()
            .find(|d| d.device_id == format!("android:{oppo_serial}"))
            .unwrap();
        assert!(!oppo.all_ready, "OPPO Unknown OEM step must not fake green");
        assert!(!oppo.mobile_app_installed);

        let iphone_a = report1
            .devices
            .iter()
            .find(|d| d.device_id == format!("ios:{ios_a_udid}"))
            .unwrap();
        let iphone_b = report1
            .devices
            .iter()
            .find(|d| d.device_id == format!("ios:{ios_b_udid}"))
            .unwrap();
        assert!(iphone_a.all_ready);
        assert!(!iphone_b.all_ready);
        assert!(
            iphone_a.host_checks.len() > iphone_b.host_checks.len(),
            "iOS 18 iPhone 12 Pro must have more dynamic checks than iOS 16 iPhone 8 Plus"
        );

        // 3. POST /api/v2/readiness/{device_id}/mobile-sync merges mobile green lights
        let sync_payload = MobileReadinessReport {
            device_id: format!("android:{oppo_serial}"),
            platform: Platform::Android,
            app_version: Some("0.2.0".into()),
            os_version: Some("12".into()),
            manufacturer: Some("OPPO".into()),
            brand: Some("OPPO".into()),
            model: Some("OPPO PDYM20".into()),
            reported_at_ms: now_ms(),
            checks: vec![
                MobileCheckItem {
                    id: "android_oem_security_input".into(),
                    title: "禁止权限监控".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "mobile_accessibility".into(),
                    title: "mgo 无障碍服务".into(),
                    status: StepStatus::Completed,
                    required: false,
                    detail: None,
                },
            ],
        };
        let sync_resp: MobileSyncResponse = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .json(&sync_payload)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(sync_resp.synced);
        assert!(sync_resp.device.mobile_app_installed);
        assert!(sync_resp.device.all_ready);
        assert_eq!(
            sync_resp.device.overall_status,
            OverallReadinessStatus::Ready
        );

        // Reject malformed JSON, mismatched device_id, and oversized payloads (>16 KiB)
        let bad_json = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .body("{not valid json")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_json.status(), reqwest::StatusCode::BAD_REQUEST);

        let mismatch = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .json(&serde_json::json!({
                "device_id": "android:OTHER",
                "platform": "android",
                "checks": []
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(mismatch.status(), reqwest::StatusCode::BAD_REQUEST);

        let oversized = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .body(vec![b' '; MAX_MOBILE_SYNC_PAYLOAD_BYTES + 1])
            .send()
            .await
            .unwrap();
        assert_eq!(oversized.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

        // 4. Disconnect eviction immediately drops mobile sync when a device unplugs
        let re_sync = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .json(&sync_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(re_sync.status(), reqwest::StatusCode::OK);
        let saved_oppo = {
            let mut list = fleet.devices.lock().unwrap();
            let pos = list
                .iter()
                .position(|d| d.id == format!("android:{oppo_serial}"))
                .unwrap();
            list.remove(pos)
        };
        let _after_unplug: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness?refresh=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // Re-plugging OPPO must NOT inherit stale pre-disconnect mobile sync
        fleet.devices.lock().unwrap().push(saved_oppo);
        let after_replug: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness?refresh=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let oppo_after_replug = after_replug
            .devices
            .iter()
            .find(|d| d.device_id == format!("android:{oppo_serial}"))
            .unwrap();
        assert!(
            !oppo_after_replug.mobile_app_installed,
            "disconnect must immediately evict mobile-sync before TTL expires"
        );

        // 5. TTL eviction expires stale mobile sync cleanly
        let re_sync2 = client
            .post(format!(
                "{base}/api/v2/readiness/android:{oppo_serial}/mobile-sync"
            ))
            .json(&sync_payload)
            .send()
            .await
            .unwrap();
        assert_eq!(re_sync2.status(), reqwest::StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let report_after_ttl: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness?refresh=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let oppo_after_ttl = report_after_ttl
            .devices
            .iter()
            .find(|d| d.device_id == format!("android:{oppo_serial}"))
            .unwrap();
        assert!(
            !oppo_after_ttl.mobile_app_installed,
            "expired mobile-sync must be evicted after TTL"
        );
        assert!(!oppo_after_ttl.all_ready);

        // 6. Audit log must NEVER leak account email labels in plaintext
        let audit_text = client
            .get(format!("{base}/api/v2/audit"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!audit_text.contains("a@example.com"));
        assert!(!audit_text.contains("b@example.com"));

        // 7. Strict Offline guard: an Offline iPhone receiving an all-green mobile-sync POST
        //    (even with a warm IOS_PROBE_CACHE reporting runner_connected=true) MUST NEVER report Ready!
        let offline_udid = "00008101-OFFLINE-GUARD-0001";
        mgo_backends::ios::record_ios_probe_snapshot(mgo_backends::ios::IosProbeSnapshot {
            udid: offline_udid.into(),
            name: "Offline iPhone".into(),
            model_code: Some("iPhone13,3".into()),
            os_version: Some("18.3.1".into()),
            device_class: Some("iPhone".into()),
            usb_attached: true,
            available: true,
            has_capture_toolchain: true,
            runner_connected: true,
            supervisor_diagnostic: None,
            xcdevice_busy_note: None,
            conflict_apps: vec![],
            updated_at_ms: now_ms(),
        });
        let offline_sync = MobileReadinessReport {
            device_id: format!("ios:{offline_udid}"),
            platform: Platform::Ios,
            app_version: Some("0.2.0".into()),
            os_version: Some("18.3.1".into()),
            manufacturer: Some("Apple".into()),
            brand: Some("Apple".into()),
            model: Some("iPhone13,3".into()),
            reported_at_ms: now_ms(),
            checks: vec![
                MobileCheckItem {
                    id: "ios_trust_computer".into(),
                    title: "信任此电脑".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "ios_developer_mode".into(),
                    title: "开发者模式".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "ios_trust_profile".into(),
                    title: "信任开发证书".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "ios_ui_automation".into(),
                    title: "UI 自动化".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "ios_local_network".into(),
                    title: "本地网络".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
            ],
        };
        let offline_sync_resp: MobileSyncResponse = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{offline_udid}/mobile-sync"
            ))
            .json(&offline_sync)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(offline_sync_resp.synced);
        assert!(
            !offline_sync_resp.device.all_ready,
            "Offline iPhone must NEVER report all_ready=true even after all-green mobile-sync"
        );
        assert_eq!(
            offline_sync_resp.device.overall_status,
            OverallReadinessStatus::Offline
        );
        let offline_usb = offline_sync_resp
            .device
            .host_checks
            .iter()
            .find(|s| s.id == "usb_connected")
            .unwrap();
        assert_ne!(offline_usb.status, StepStatus::Completed);
        let offline_e2e = offline_sync_resp
            .device
            .host_checks
            .iter()
            .find(|s| s.id == "e2e_control_verified")
            .unwrap();
        assert_ne!(offline_e2e.status, StepStatus::Completed);
        mgo_backends::ios::evict_ios_probe_snapshots([offline_udid]);

        // 8. Account slot expires_at_ms enforcement (Expired & ExpiringSoon) + bounded stale eviction
        let past_ms = now_ms().saturating_sub(60_000);
        let exp_slot: DeviceAccountSlot = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_a_udid}/account-binding"
            ))
            .json(&serde_json::json!({
                "bound_account_label": "a@example.com",
                "team_id": "TEAMA11111",
                "expires_at_ms": past_ms,
                "status": "signed_in"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            exp_slot.status,
            AccountSlotStatus::Expired,
            "past expires_at_ms must immediately resolve to Expired"
        );
        let rep_exp: FleetReadinessReport = client
            .get(format!("{base}/api/v2/readiness?refresh=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let iphone_a_exp = rep_exp
            .devices
            .iter()
            .find(|d| d.device_id == format!("ios:{ios_a_udid}"))
            .unwrap();
        assert!(!iphone_a_exp.all_ready, "Expired slot must block Ready");
        assert_eq!(iphone_a_exp.account_slot.status, AccountSlotStatus::Expired);

        // ExpiringSoon within 48h window
        let soon_ms = now_ms() + 12 * 3_600 * 1_000;
        let soon_slot: DeviceAccountSlot = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_a_udid}/account-binding"
            ))
            .json(&serde_json::json!({
                "bound_account_label": "a@example.com",
                "team_id": "TEAMA11111",
                "expires_at_ms": soon_ms,
                "status": "signed_in"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(soon_slot.status, AccountSlotStatus::ExpiringSoon);

        // Bounded stale eviction: binding >128 historical devices evicts oldest stale entries cleanly
        for i in 0..(MAX_READINESS_TRACKED_DEVICES + 4) {
            let r = client
                .post(format!(
                    "{base}/api/v2/readiness/ios:HIST-UDID-{i:04}/account-binding"
                ))
                .json(&serde_json::json!({
                    "bound_account_label": format!("hist{i}@example.com"),
                    "expires_at_ms": past_ms,
                    "status": "signed_in"
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                reqwest::StatusCode::OK,
                "bounded stale eviction must prevent hard failure at slot {i}"
            );
        }
        let all_slots: AccountSlotsResponse = client
            .get(format!("{base}/api/v2/readiness/accounts"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(all_slots.accounts.len() <= MAX_READINESS_TRACKED_DEVICES + 2);
        assert!(
            all_slots
                .accounts
                .iter()
                .any(|s| s.isolation_key == format!("ios:{ios_a_udid}")),
            "active connected iPhone slot must be preserved while historical expired slots evict"
        );

        // 9. Route-level DefaultBodyLimit rejects >64 KiB body before buffering
        let huge = client
            .post(format!(
                "{base}/api/v2/readiness/ios:{ios_a_udid}/account-binding"
            ))
            .body(vec![b'a'; READINESS_ROUTE_BODY_LIMIT_BYTES + 1024])
            .send()
            .await
            .unwrap();
        assert_eq!(huge.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

        daemon.shutdown().await;
    }
}
