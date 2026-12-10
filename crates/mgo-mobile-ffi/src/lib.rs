//! Shared Rust mobile core library (`mgo-mobile-ffi`) exposing a panic-safe C-ABI
//! (and zero-dependency Android JNI UTF-16 bindings on `target_os = "android"`) that embeds:
//! - Loopback-only `mgo-daemon` (`127.0.0.1:<port>`)
//! - Direction C on-device mobile-self backends (`MobileSelfBackend`)
//! - Ed25519-signed UDP LAN auto-discovery (`NodeBeacon`)
//! - ChaCha20-Poly1305 AEAD encrypted remote peer mesh (`RemotePeerBackend`)
//!
//! Safety & memory invariants:
//! - Every `extern "C"` entrypoint catches Rust unwinds via `std::panic::catch_unwind`.
//! - `MgoMobileHandle` pointers are opaque integer handle IDs backed by a global
//!   thread-safe `Arc` handle registry (`HANDLE_REGISTRY`), making use-after-free and
//!   double-free impossible even when background Swift/Kotlin/ArkTS threads race with
//!   `mgo_mobile_stop`.
//! - Every non-null `char *` returned by this crate must be freed exactly once via
//!   `mgo_mobile_string_free`.

#[cfg(target_os = "android")]
pub mod jni_bridge;

use mgo_backends::{MobileSelfBackend, RemotePeerBackend};
use mgo_core::{
    Action, CompositeBackend, ControlBackend, ControlOwner, DEFAULT_DISCOVERY_STALE_TTL_MS,
    ErrorCode, HumanInputEvent, PeerPublicView, PeerRegistry, Platform, derive_x25519_shared_key,
    generate_x25519_keypair, hex_encode,
};
use mgo_daemon::{
    AppState, DaemonConfig, LanDiscoveryConfig, RunningDaemon, start_daemon_with_state,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use uuid::Uuid;

/// Opaque C-ABI handle token representing a registered mobile core instance.
///
/// The raw pointer value is a non-zero monotonic registry ID (never dereferenced directly),
/// backed by `HANDLE_REGISTRY` so concurrent calls racing with `mgo_mobile_stop` or
/// repeated stops can never cause use-after-free or double-free.
#[repr(C)]
pub struct MgoMobileHandle {
    _private: [u8; 0],
}

struct MobileInstance {
    runtime: Option<tokio::runtime::Runtime>,
    daemon: Mutex<Option<RunningDaemon>>,
    state: AppState,
    base_url: String,
    peer_base_url: Option<String>,
    http: reqwest::Client,
    stopped: AtomicBool,
}

impl Drop for MobileInstance {
    fn drop(&mut self) {
        let daemon = self.daemon.lock().ok().and_then(|mut g| g.take());
        let runtime = self.runtime.take();
        if let Some(rt) = runtime {
            let shutdown = move || {
                if let Some(d) = daemon {
                    rt.block_on(d.shutdown());
                }
                rt.shutdown_timeout(Duration::from_secs(2));
            };
            if tokio::runtime::Handle::try_current().is_ok() {
                let _ = std::thread::spawn(shutdown).join();
            } else {
                shutdown();
            }
        }
    }
}

static NEXT_HANDLE_ID: AtomicUsize = AtomicUsize::new(1);
static HANDLE_REGISTRY: OnceLock<RwLock<HashMap<usize, Arc<MobileInstance>>>> = OnceLock::new();

fn registry() -> &'static RwLock<HashMap<usize, Arc<MobileInstance>>> {
    HANDLE_REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

fn register_instance(instance: MobileInstance) -> *mut MgoMobileHandle {
    let mut map = registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
    while id == 0 || map.contains_key(&id) {
        id = NEXT_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
    }
    map.insert(id, Arc::new(instance));
    id as *mut MgoMobileHandle
}

fn lookup_instance(
    handle: *const MgoMobileHandle,
) -> Result<Arc<MobileInstance>, (ErrorCode, String)> {
    if handle.is_null() {
        return Err((
            ErrorCode::InvalidInput,
            "handle must not be null".to_string(),
        ));
    }
    let id = handle as usize;
    let map = registry()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let inst = map.get(&id).cloned().ok_or_else(|| {
        (
            ErrorCode::DeviceUnavailable,
            "invalid or stopped mgo-mobile-ffi handle".to_string(),
        )
    })?;
    if inst.stopped.load(Ordering::Acquire) {
        return Err((
            ErrorCode::DeviceUnavailable,
            "embedded mgo-daemon is stopped".to_string(),
        ));
    }
    Ok(inst)
}

fn remove_instance(handle: *mut MgoMobileHandle) -> Option<Arc<MobileInstance>> {
    if handle.is_null() {
        return None;
    }
    let id = handle as usize;
    let mut map = registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.remove(&id)
}

#[derive(Debug, Clone, Deserialize)]
pub struct MobileStartConfig {
    #[serde(default = "default_bind_addr")]
    pub bind_addr: String,
    #[serde(default)]
    pub mock: bool,
    #[serde(default = "default_mock_devices")]
    pub mock_devices: usize,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default = "default_node_name")]
    pub node_name: String,
    #[serde(default)]
    pub platform: Option<Platform>,
    #[serde(default)]
    pub peer_bind_addr: Option<String>,
    #[serde(default)]
    pub enable_lan_discovery: Option<bool>,
    #[serde(default)]
    pub lan_bind_addr: Option<String>,
    #[serde(default)]
    pub lan_target_addr: Option<String>,
    #[serde(default)]
    pub lan_advertise_peer_addr: Option<String>,
    #[serde(default)]
    pub android_self_addr: Option<String>,
    #[serde(default)]
    pub ios_self_url: Option<String>,
    #[serde(default)]
    pub harmony_self_addr: Option<String>,
    #[serde(default)]
    pub audit_path: Option<String>,
}

impl Default for MobileStartConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_bind_addr(),
            mock: false,
            mock_devices: default_mock_devices(),
            node_id: None,
            node_name: default_node_name(),
            platform: None,
            peer_bind_addr: None,
            enable_lan_discovery: None,
            lan_bind_addr: None,
            lan_target_addr: None,
            lan_advertise_peer_addr: None,
            android_self_addr: None,
            ios_self_url: None,
            harmony_self_addr: None,
            audit_path: None,
        }
    }
}

fn default_bind_addr() -> String {
    "127.0.0.1:0".to_string()
}

fn default_mock_devices() -> usize {
    2
}

fn default_node_name() -> String {
    "mgo-mobile".to_string()
}

fn default_true() -> bool {
    true
}

fn detect_runtime_platform() -> Platform {
    #[cfg(target_os = "ios")]
    {
        Platform::Ios
    }
    #[cfg(target_os = "android")]
    {
        Platform::Android
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        Platform::current_host()
    }
}

#[derive(Debug, Deserialize)]
struct PairConfirmPayload {
    pairing_id: Uuid,
    code: String,
    #[serde(default)]
    ephemeral_x25519_pubkey_hex: Option<String>,
    #[serde(default)]
    shared_key_hex: Option<String>,
    #[serde(default)]
    peer_id: Option<String>,
    #[serde(default)]
    peer_name: Option<String>,
    #[serde(default)]
    platform: Option<Platform>,
    #[serde(default = "default_true")]
    authorize_local: bool,
}

impl MobileInstance {
    /// Runs an async future on this instance's Tokio runtime safely even if the caller thread
    /// is already inside another Tokio runtime (e.g., async host tests).
    fn block_on<F, T>(&self, fut: F) -> Result<T, (ErrorCode, String)>
    where
        F: std::future::Future<Output = T> + Send,
        T: Send,
    {
        let rt = self.runtime.as_ref().ok_or_else(|| {
            (
                ErrorCode::DeviceUnavailable,
                "embedded Tokio runtime is not running".to_string(),
            )
        })?;
        Ok(run_on_runtime(rt, fut))
    }

    fn shutdown_daemon(&self) {
        self.stopped.store(true, Ordering::Release);
        let daemon = self.daemon.lock().ok().and_then(|mut g| g.take());
        if let (Some(rt), Some(d)) = (self.runtime.as_ref(), daemon) {
            run_on_runtime(rt, d.shutdown());
        }
    }
}

fn run_on_runtime<F, T>(runtime: &tokio::runtime::Runtime, fut: F) -> T
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| runtime.block_on(fut))
                .join()
                .expect("mobile ffi runtime bridge thread")
        })
    } else {
        runtime.block_on(fut)
    }
}

fn into_c_string(s: String) -> *mut c_char {
    let sanitized = if s.as_bytes().contains(&0) {
        s.replace('\0', "")
    } else {
        s
    };
    match CString::new(sanitized) {
        Ok(cstr) => cstr.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

fn json_c_string(val: Value) -> *mut c_char {
    into_c_string(val.to_string())
}

fn error_json_c_string(code: ErrorCode, msg: impl Into<String>) -> *mut c_char {
    json_c_string(json!({
        "ok": false,
        "code": code,
        "error": msg.into(),
    }))
}

/// Validates a non-null C string pointer and converts it to a borrowed UTF-8 `&str`.
///
/// # Safety
/// Caller must ensure `ptr` is either null or points to a valid NUL-terminated C string
/// alive for `'a`.
unsafe fn read_required_c_str<'a>(
    ptr: *const c_char,
    field_name: &str,
) -> Result<&'a str, (ErrorCode, String)> {
    if ptr.is_null() {
        return Err((
            ErrorCode::InvalidInput,
            format!("{field_name} must not be null"),
        ));
    }
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str().map_err(|_| {
        (
            ErrorCode::InvalidInput,
            format!("{field_name} is not valid UTF-8"),
        )
    })
}

/// Validates an optional C string pointer; returns `Ok(None)` when `ptr` is null.
///
/// # Safety
/// Caller must ensure `ptr` is either null or points to a valid NUL-terminated C string
/// alive for `'a`.
unsafe fn read_optional_c_str<'a>(
    ptr: *const c_char,
    field_name: &str,
) -> Result<Option<&'a str>, (ErrorCode, String)> {
    if ptr.is_null() {
        return Ok(None);
    }
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str().map(Some).map_err(|_| {
        (
            ErrorCode::InvalidInput,
            format!("{field_name} is not valid UTF-8"),
        )
    })
}

fn parse_http_url(raw: &str, label: &str) -> Result<String, (ErrorCode, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err((
            ErrorCode::InvalidInput,
            format!("{label} must not be empty"),
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| (ErrorCode::InvalidInput, format!("invalid {label}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err((
            ErrorCode::InvalidInput,
            format!("{label} must use http:// or https://"),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err((
            ErrorCode::InvalidInput,
            format!("{label} must not contain userinfo credentials"),
        ));
    }
    if parsed.host_str().is_none() {
        return Err((ErrorCode::InvalidInput, format!("{label} missing host")));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

fn build_daemon_config(cfg: &MobileStartConfig) -> Result<DaemonConfig, String> {
    let bind_addr: SocketAddr = cfg
        .bind_addr
        .parse()
        .map_err(|e| format!("invalid bind_addr: {e}"))?;
    if !bind_addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback bind_addr {bind_addr}; mgo-mobile-ffi daemon is loopback-only"
        ));
    }

    let lan_discovery = match (&cfg.lan_bind_addr, &cfg.lan_target_addr) {
        (Some(lb), Some(lt)) => {
            let bind: SocketAddr = lb
                .parse()
                .map_err(|e| format!("invalid lan_bind_addr: {e}"))?;
            let target: SocketAddr = lt
                .parse()
                .map_err(|e| format!("invalid lan_target_addr: {e}"))?;
            let advertise = cfg
                .lan_advertise_peer_addr
                .clone()
                .unwrap_or_else(|| "http://127.0.0.1:0".to_string());
            Some(LanDiscoveryConfig::loopback_unicast(
                bind, target, advertise,
            ))
        }
        (None, None) => None,
        _ => {
            return Err(
                "lan_bind_addr and lan_target_addr must both be set when configuring explicit UDP discovery".to_string(),
            );
        }
    };

    let mut peer_bind_addr: Option<SocketAddr> = match &cfg.peer_bind_addr {
        Some(raw) if !raw.trim().is_empty() => Some(
            raw.parse()
                .map_err(|e| format!("invalid peer_bind_addr: {e}"))?,
        ),
        _ => None,
    };

    // When LAN discovery is explicitly enabled without an explicit peer_bind_addr or
    // loopback UDP config, bind an ephemeral peer mesh listener on 0.0.0.0:0 so
    // mgo-daemon actually starts the Ed25519 UDP multicast discovery listener & beacon.
    if cfg.enable_lan_discovery == Some(true) && peer_bind_addr.is_none() && lan_discovery.is_none()
    {
        peer_bind_addr = Some(SocketAddr::from(([0, 0, 0, 0], 0)));
    }

    let disable_lan_discovery = match cfg.enable_lan_discovery {
        Some(enabled) => !enabled,
        None => peer_bind_addr.is_none() && lan_discovery.is_none(),
    };

    Ok(DaemonConfig {
        bind_addr,
        mock: cfg.mock,
        mock_devices: cfg.mock_devices,
        node_id: cfg.node_id.clone(),
        node_name: cfg.node_name.clone(),
        audit_path: cfg
            .audit_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from),
        peer_bind_addr,
        lan_discovery,
        disable_lan_discovery,
    })
}

fn start_inner(config_json: Option<&str>) -> Result<MobileInstance, String> {
    let cfg: MobileStartConfig = match config_json {
        None => MobileStartConfig::default(),
        Some(raw) if raw.trim().is_empty() => MobileStartConfig::default(),
        Some(raw) => serde_json::from_str(raw).map_err(|e| format!("invalid config_json: {e}"))?,
    };

    let daemon_cfg = build_daemon_config(&cfg)?;

    let has_explicit_mobile_self = cfg.android_self_addr.is_some()
        || cfg.ios_self_url.is_some()
        || cfg.harmony_self_addr.is_some();

    let mut state = if !cfg.mock && has_explicit_mobile_self {
        let android_addr: Option<SocketAddr> = match &cfg.android_self_addr {
            Some(s) => {
                let addr: SocketAddr = s
                    .parse()
                    .map_err(|e| format!("invalid android_self_addr: {e}"))?;
                if !addr.ip().is_loopback() {
                    return Err("android_self_addr must be loopback".to_string());
                }
                Some(addr)
            }
            None => None,
        };
        let harmony_addr: Option<SocketAddr> = match &cfg.harmony_self_addr {
            Some(s) => {
                let addr: SocketAddr = s
                    .parse()
                    .map_err(|e| format!("invalid harmony_self_addr: {e}"))?;
                if !addr.ip().is_loopback() {
                    return Err("harmony_self_addr must be loopback".to_string());
                }
                Some(addr)
            }
            None => None,
        };
        let node_id = daemon_cfg
            .node_id
            .clone()
            .unwrap_or_else(|| format!("mobile-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let peers = Arc::new(PeerRegistry::new());
        let backends: Vec<Arc<dyn ControlBackend>> = vec![
            Arc::new(MobileSelfBackend::with_endpoints(
                node_id.clone(),
                android_addr,
                cfg.ios_self_url.clone(),
                harmony_addr,
            )),
            Arc::new(RemotePeerBackend::new(node_id.clone(), Arc::clone(&peers))),
        ];
        AppState::from_config_with_parts(
            &daemon_cfg,
            node_id,
            peers,
            Arc::new(CompositeBackend::new(backends)),
        )
    } else {
        AppState::from_config(&daemon_cfg)
    };

    state.node_info.platform = cfg.platform.unwrap_or_else(detect_runtime_platform);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("mgo-mobile-rt")
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime init failed: {e}"))?;

    let daemon = run_on_runtime(&runtime, start_daemon_with_state(daemon_cfg, state))?;
    let state_clone = daemon.state.clone();
    let base_url = daemon.base_url();
    let peer_base_url = daemon.peer_base_url();
    let http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("reqwest client init failed: {e}"))?;

    Ok(MobileInstance {
        runtime: Some(runtime),
        daemon: Mutex::new(Some(daemon)),
        state: state_clone,
        base_url,
        peer_base_url,
        http,
        stopped: AtomicBool::new(false),
    })
}

fn discover_peers_inner(inst: &MobileInstance) -> Result<Value, (ErrorCode, String)> {
    let state = inst.state.clone();
    let (discovered, paired, devices) = inst.block_on(async move {
        let discovered = state.peers.list_discovered(DEFAULT_DISCOVERY_STALE_TTL_MS);
        let paired = state.peers.list_peers();
        let devices = state.backend.discover_all().await;
        (discovered, paired, devices)
    })?;
    Ok(json!({
        "ok": true,
        "base_url": inst.base_url,
        "peer_base_url": inst.peer_base_url,
        "node": inst.state.node_info,
        "discovered_peers": discovered,
        "paired_peers": paired,
        "devices": devices,
    }))
}

fn parse_pair_confirm_code(raw_code: &str) -> Result<PairConfirmPayload, (ErrorCode, String)> {
    let trimmed = raw_code.trim();
    if trimmed.is_empty() {
        return Err((
            ErrorCode::InvalidInput,
            "pairing code must not be empty".to_string(),
        ));
    }
    if trimmed.starts_with('{') {
        let payload: PairConfirmPayload = serde_json::from_str(trimmed).map_err(|e| {
            (
                ErrorCode::InvalidInput,
                format!("invalid pairing confirmation JSON: {e}"),
            )
        })?;
        validate_six_digit_code(&payload.code)?;
        return Ok(payload);
    }
    if let Some((id_part, code_part)) = trimmed.split_once(':') {
        let pairing_id = Uuid::parse_str(id_part.trim()).map_err(|_| {
            (
                ErrorCode::InvalidInput,
                "invalid pairing_id UUID before ':'".to_string(),
            )
        })?;
        let code = code_part.trim().to_string();
        validate_six_digit_code(&code)?;
        return Ok(PairConfirmPayload {
            pairing_id,
            code,
            ephemeral_x25519_pubkey_hex: None,
            shared_key_hex: None,
            peer_id: None,
            peer_name: None,
            platform: None,
            authorize_local: true,
        });
    }
    validate_six_digit_code(trimmed)?;
    Err((
        ErrorCode::InvalidInput,
        "pairing_id is required alongside 6-digit code; pass '<pairing_id>:<code>' or JSON with pairing_id and code".to_string(),
    ))
}

fn validate_six_digit_code(code: &str) -> Result<(), (ErrorCode, String)> {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err((
            ErrorCode::InvalidInput,
            "pairing code must be exactly 6 ASCII digits".to_string(),
        ));
    }
    Ok(())
}

fn pair_confirm_inner(
    inst: &MobileInstance,
    peer_url_raw: &str,
    code_raw: &str,
) -> Result<Value, (ErrorCode, String)> {
    let peer_url = parse_http_url(peer_url_raw, "peer_url")?;
    let payload = parse_pair_confirm_code(code_raw)?;
    let state = inst.state.clone();
    let local_base_url = inst
        .peer_base_url
        .clone()
        .unwrap_or_else(|| inst.base_url.clone());
    let http = inst.http.clone();

    let use_x25519 = payload.shared_key_hex.is_none();
    let (local_x25519_secret, local_x25519_pubkey_hex) = generate_x25519_keypair();
    let local_identity_pubkey_hex = state.peers.identity_pubkey_hex();

    let mut confirm_body = json!({
        "pairing_id": payload.pairing_id,
        "code": payload.code,
        "remote_identity_pubkey_hex": local_identity_pubkey_hex,
        "remote_peer_id": state.node_info.node_id,
        "remote_peer_name": state.node_info.node_name,
        "remote_base_url": local_base_url,
        "remote_platform": state.node_info.platform,
    });
    if use_x25519 {
        confirm_body["remote_x25519_pubkey_hex"] = json!(local_x25519_pubkey_hex);
    }

    let endpoint = format!("{peer_url}/api/v2/peer/pair/confirm");
    let (status, resp_text) = inst.block_on(async move {
        let resp = http
            .post(&endpoint)
            .json(&confirm_body)
            .send()
            .await
            .map_err(|e| {
                (
                    ErrorCode::DeviceUnavailable,
                    format!("peer pair confirm request failed: {e}"),
                )
            })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            (
                ErrorCode::Internal,
                format!("failed to read peer pair confirm response: {e}"),
            )
        })?;
        Ok::<_, (ErrorCode, String)>((status, text))
    })??;

    if !status.is_success() {
        let parsed_err = serde_json::from_str::<Value>(&resp_text).ok();
        let code = parsed_err
            .as_ref()
            .and_then(|v| v.get("code"))
            .and_then(|v| serde_json::from_value::<ErrorCode>(v.clone()).ok())
            .unwrap_or(ErrorCode::PeerNotPaired);
        let msg = parsed_err
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("remote peer rejected pairing confirm (HTTP {status})"));
        return Err((code, msg));
    }

    let remote_view: PeerPublicView = serde_json::from_str(&resp_text).map_err(|e| {
        (
            ErrorCode::Internal,
            format!("invalid remote PeerPublicView response: {e}"),
        )
    })?;

    let derived_key_hex = if let Some(remote_ephemeral) = payload.ephemeral_x25519_pubkey_hex {
        let key = derive_x25519_shared_key(
            &local_x25519_secret,
            &remote_ephemeral,
            payload.pairing_id,
            &payload.code,
        )?;
        Some(hex_encode(&key))
    } else {
        payload.shared_key_hex
    };

    let local_peer = if let Some(key_hex) = derived_key_hex {
        let peer_id = payload
            .peer_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("peer-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let peer_name = payload
            .peer_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| peer_id.clone());
        let platform = payload.platform.unwrap_or(Platform::Linux);
        let registered = state.peers.register_confirmed_peer(
            peer_id,
            peer_name,
            peer_url,
            platform,
            &key_hex,
            payload.authorize_local,
        )?;
        Some(registered)
    } else {
        None
    };

    Ok(json!({
        "ok": true,
        "remote_peer": remote_view,
        "local_registered": local_peer.is_some(),
        "local_peer": local_peer,
    }))
}

fn send_action_inner(
    inst: &MobileInstance,
    session_id_raw: &str,
    action_json_raw: &str,
) -> Result<Value, (ErrorCode, String)> {
    let sid = Uuid::parse_str(session_id_raw.trim()).map_err(|_| {
        (
            ErrorCode::InvalidInput,
            "session_id must be a valid UUID".to_string(),
        )
    })?;
    let parsed: Value = serde_json::from_str(action_json_raw).map_err(|e| {
        (
            ErrorCode::InvalidInput,
            format!("action_json is not valid JSON: {e}"),
        )
    })?;
    let obj = parsed.as_object().ok_or_else(|| {
        (
            ErrorCode::InvalidInput,
            "action_json must be a JSON object".to_string(),
        )
    })?;

    let base_url = inst.base_url.clone();
    let http = inst.http.clone();

    let (endpoint, body) = if obj.contains_key("type") {
        let event: HumanInputEvent = serde_json::from_value(parsed).map_err(|e| {
            (
                ErrorCode::InvalidInput,
                format!("invalid HumanInputEvent JSON: {e}"),
            )
        })?;
        (
            format!("{base_url}/api/v2/sessions/{sid}/human/input"),
            serde_json::to_value(event).map_err(|e| (ErrorCode::Internal, e.to_string()))?,
        )
    } else if obj.contains_key("lease_id") && obj.contains_key("action") {
        (
            format!("{base_url}/api/v2/sessions/{sid}/ai/action"),
            parsed,
        )
    } else if obj.contains_key("kind") {
        let action: Action = serde_json::from_value(parsed)
            .map_err(|e| (ErrorCode::InvalidInput, format!("invalid Action JSON: {e}")))?;
        let view = inst
            .state
            .sessions
            .get_session(sid)
            .map_err(|e| (e.code, e.message))?;
        let lease_id = match view.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            ControlOwner::Human { .. } => {
                return Err((
                    ErrorCode::HumanControlActive,
                    "human holds active control; AI action blocked in 0ms".to_string(),
                ));
            }
            ControlOwner::Idle => {
                return Err((
                    ErrorCode::LeaseRequired,
                    "session has no active AI lease; acquire lease before sending AI action"
                        .to_string(),
                ));
            }
        };
        (
            format!("{base_url}/api/v2/sessions/{sid}/ai/action"),
            json!({
                "lease_id": lease_id,
                "expected_fence_epoch": view.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": action,
            }),
        )
    } else {
        return Err((
            ErrorCode::InvalidInput,
            "action_json must be an Action, HumanInputEvent, or AiActionRequest object".to_string(),
        ));
    };

    let (status, resp_text) = inst.block_on(async move {
        let resp = http.post(&endpoint).json(&body).send().await.map_err(|e| {
            (
                ErrorCode::DeviceUnavailable,
                format!("local daemon action dispatch failed: {e}"),
            )
        })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            (
                ErrorCode::Internal,
                format!("failed to read daemon response: {e}"),
            )
        })?;
        Ok::<_, (ErrorCode, String)>((status, text))
    })??;

    let resp_json: Value =
        serde_json::from_str(&resp_text).unwrap_or_else(|_| json!({ "raw": resp_text }));
    if status.is_success() {
        Ok(json!({
            "ok": true,
            "status": status.as_u16(),
            "response": resp_json,
        }))
    } else {
        let code = resp_json
            .get("code")
            .or_else(|| resp_json.get("outcome").and_then(|o| o.get("code")))
            .and_then(|v| serde_json::from_value::<ErrorCode>(v.clone()).ok())
            .unwrap_or(ErrorCode::Internal);
        let error = resp_json
            .get("error")
            .or_else(|| resp_json.get("outcome").and_then(|o| o.get("reason")))
            .and_then(|v| v.as_str())
            .unwrap_or("daemon rejected action")
            .to_string();
        Ok(json!({
            "ok": false,
            "status": status.as_u16(),
            "code": code,
            "error": error,
            "response": resp_json,
        }))
    }
}

fn human_takeover_inner(
    inst: &MobileInstance,
    session_id_raw: &str,
) -> Result<Value, (ErrorCode, String)> {
    let sid = Uuid::parse_str(session_id_raw.trim()).map_err(|_| {
        (
            ErrorCode::InvalidInput,
            "session_id must be a valid UUID".to_string(),
        )
    })?;
    let endpoint = format!("{}/api/v2/sessions/{sid}/human/takeover", inst.base_url);
    let http = inst.http.clone();

    let (status, resp_text) = inst.block_on(async move {
        let resp = http
            .post(&endpoint)
            .json(&json!({ "reason": "mobile_ffi_human_takeover" }))
            .send()
            .await
            .map_err(|e| {
                (
                    ErrorCode::DeviceUnavailable,
                    format!("local daemon human takeover request failed: {e}"),
                )
            })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            (
                ErrorCode::Internal,
                format!("failed to read takeover response: {e}"),
            )
        })?;
        Ok::<_, (ErrorCode, String)>((status, text))
    })??;

    let resp_json: Value =
        serde_json::from_str(&resp_text).unwrap_or_else(|_| json!({ "raw": resp_text }));
    if status.is_success() {
        Ok(json!({
            "ok": true,
            "status": status.as_u16(),
            "session": resp_json,
        }))
    } else {
        let code = resp_json
            .get("code")
            .and_then(|v| serde_json::from_value::<ErrorCode>(v.clone()).ok())
            .unwrap_or(ErrorCode::Internal);
        let error = resp_json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("human takeover failed")
            .to_string();
        Ok(json!({
            "ok": false,
            "status": status.as_u16(),
            "code": code,
            "error": error,
        }))
    }
}

/// Starts the embedded loopback `mgo-daemon` and returns an opaque handle ID.
/// Returns NULL on invalid config, non-loopback bind address, or runtime failure.
///
/// # Safety
/// `config_json` must be either NULL or a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_start(config_json: *const c_char) -> *mut MgoMobileHandle {
    match catch_unwind(AssertUnwindSafe(|| {
        let cfg_str = match unsafe { read_optional_c_str(config_json, "config_json") } {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err.1, "mgo_mobile_start rejected invalid config_json");
                return ptr::null_mut();
            }
        };
        match start_inner(cfg_str) {
            Ok(instance) => register_instance(instance),
            Err(err) => {
                tracing::warn!(error = %err, "mgo_mobile_start failed");
                ptr::null_mut()
            }
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => ptr::null_mut(),
    }
}

/// Gracefully stops the embedded daemon and removes `handle` from the global registry.
/// Passing NULL or an already-stopped handle is a safe no-op (zero UAF / double-free).
///
/// # Safety
/// Safe for any pointer value because `MgoMobileHandle` is an opaque registry token
/// that is never directly dereferenced.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_stop(handle: *mut MgoMobileHandle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(inst) = remove_instance(handle) {
            inst.shutdown_daemon();
            drop(inst);
        }
    }));
}

/// Returns the local loopback base URL (e.g. `http://127.0.0.1:54321`) as a newly
/// allocated UTF-8 C string, or NULL if `handle` is NULL, invalid, or stopped.
///
/// # Safety
/// Safe for any pointer value because `MgoMobileHandle` is looked up in `HANDLE_REGISTRY`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_base_url(handle: *const MgoMobileHandle) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| match lookup_instance(handle) {
        Ok(inst) => into_c_string(inst.base_url.clone()),
        Err(_) => ptr::null_mut(),
    })) {
        Ok(ptr) => ptr,
        Err(_) => ptr::null_mut(),
    }
}

/// Returns a JSON snapshot of discovered LAN peers, paired peers, and available devices.
///
/// # Safety
/// Safe for any `handle` value (looked up in `HANDLE_REGISTRY`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_discover_peers_json(
    handle: *const MgoMobileHandle,
) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| {
        let inst = match lookup_instance(handle) {
            Ok(i) => i,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        match discover_peers_inner(&inst) {
            Ok(val) => json_c_string(val),
            Err((code, msg)) => error_json_c_string(code, msg),
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => error_json_c_string(ErrorCode::Internal, "panic caught across FFI boundary"),
    }
}

/// Confirms a mutual-consent 6-digit pairing handshake against a remote peer URL.
///
/// # Safety
/// `peer_url` and `code` must be NULL or valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_pair_confirm_json(
    handle: *const MgoMobileHandle,
    peer_url: *const c_char,
    code: *const c_char,
) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| {
        let inst = match lookup_instance(handle) {
            Ok(i) => i,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        let peer_url_str = match unsafe { read_required_c_str(peer_url, "peer_url") } {
            Ok(s) => s,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        let code_str = match unsafe { read_required_c_str(code, "code") } {
            Ok(s) => s,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        match pair_confirm_inner(&inst, peer_url_str, code_str) {
            Ok(val) => json_c_string(val),
            Err((c, m)) => error_json_c_string(c, m),
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => error_json_c_string(ErrorCode::Internal, "panic caught across FFI boundary"),
    }
}

/// Dispatches an action or human input event through the embedded daemon's lease,
/// fencing, idempotency, high-risk approval, and audit pipeline.
///
/// # Safety
/// `session_id` and `action_json` must be NULL or valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_send_action_json(
    handle: *const MgoMobileHandle,
    session_id: *const c_char,
    action_json: *const c_char,
) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| {
        let inst = match lookup_instance(handle) {
            Ok(i) => i,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        let sid_str = match unsafe { read_required_c_str(session_id, "session_id") } {
            Ok(s) => s,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        let action_str = match unsafe { read_required_c_str(action_json, "action_json") } {
            Ok(s) => s,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        match send_action_inner(&inst, sid_str, action_str) {
            Ok(val) => json_c_string(val),
            Err((c, m)) => error_json_c_string(c, m),
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => error_json_c_string(ErrorCode::Internal, "panic caught across FFI boundary"),
    }
}

/// Immediately triggers 0ms human takeover on the given session.
///
/// # Safety
/// `session_id` must be NULL or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_human_takeover_json(
    handle: *const MgoMobileHandle,
    session_id: *const c_char,
) -> *mut c_char {
    match catch_unwind(AssertUnwindSafe(|| {
        let inst = match lookup_instance(handle) {
            Ok(i) => i,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        let sid_str = match unsafe { read_required_c_str(session_id, "session_id") } {
            Ok(s) => s,
            Err((c, m)) => return error_json_c_string(c, m),
        };
        match human_takeover_inner(&inst, sid_str) {
            Ok(val) => json_c_string(val),
            Err((c, m)) => error_json_c_string(c, m),
        }
    })) {
        Ok(ptr) => ptr,
        Err(_) => error_json_c_string(ErrorCode::Internal, "panic caught across FFI boundary"),
    }
}

/// Releases a UTF-8 C string returned by any `mgo_mobile_*` function.
/// Passing NULL is a safe no-op.
///
/// # Safety
/// `ptr` must be either NULL or a pointer previously returned by this crate that has
/// not yet been freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mgo_mobile_string_free(ptr: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if ptr.is_null() {
            return;
        }
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pair_confirm_code_supports_shorthand_and_json_and_rejects_bad_codes() {
        let id = Uuid::new_v4();
        let shorthand = format!("{id}:042819");
        let parsed = parse_pair_confirm_code(&shorthand).unwrap();
        assert_eq!(parsed.pairing_id, id);
        assert_eq!(parsed.code, "042819");

        let json_payload = json!({
            "pairing_id": id,
            "code": "987654",
            "authorize_local": false
        })
        .to_string();
        let parsed_json = parse_pair_confirm_code(&json_payload).unwrap();
        assert_eq!(parsed_json.pairing_id, id);
        assert_eq!(parsed_json.code, "987654");
        assert!(!parsed_json.authorize_local);

        assert!(parse_pair_confirm_code("").is_err());
        assert!(parse_pair_confirm_code("12345").is_err());
        assert!(parse_pair_confirm_code("abcdef").is_err());
        assert!(parse_pair_confirm_code("123456").is_err());
        assert!(parse_pair_confirm_code("not-a-uuid:123456").is_err());
    }

    #[test]
    fn parse_http_url_rejects_non_http_and_userinfo() {
        assert_eq!(
            parse_http_url("http://192.168.1.42:17321/", "peer_url").unwrap(),
            "http://192.168.1.42:17321"
        );
        assert!(parse_http_url("ftp://192.168.1.42:21", "peer_url").is_err());
        assert!(parse_http_url("http://user:pass@127.0.0.1:17321", "peer_url").is_err());
        assert!(parse_http_url("", "peer_url").is_err());
    }

    #[test]
    fn into_c_string_sanitizes_embedded_nuls_without_panicking() {
        let ptr = into_c_string("hello\0world".to_string());
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_string();
        unsafe { mgo_mobile_string_free(ptr) };
        assert_eq!(s, "helloworld");
    }

    #[test]
    fn enable_lan_discovery_without_peer_bind_defaults_ephemeral_lan_peer_listener() {
        let cfg = MobileStartConfig {
            enable_lan_discovery: Some(true),
            peer_bind_addr: None,
            ..Default::default()
        };
        let dcfg = build_daemon_config(&cfg).unwrap();
        assert_eq!(
            dcfg.peer_bind_addr,
            Some(SocketAddr::from(([0, 0, 0, 0], 0)))
        );
        assert!(!dcfg.disable_lan_discovery);

        let disabled = MobileStartConfig {
            enable_lan_discovery: Some(false),
            peer_bind_addr: None,
            ..Default::default()
        };
        let dcfg_off = build_daemon_config(&disabled).unwrap();
        assert_eq!(dcfg_off.peer_bind_addr, None);
        assert!(dcfg_off.disable_lan_discovery);
    }
}
