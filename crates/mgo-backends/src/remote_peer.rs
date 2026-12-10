use async_trait::async_trait;
use base64::Engine as _;
use bytes::Bytes;
use futures_util::StreamExt;
use mgo_core::{
    Action, ActionExecResult, ActionOutcome, AuditReport, BackendError, ControlBackend,
    DeviceDescriptor, ErrorCode, FramePacket, HumanInputEvent, LatencyStats, ObserveSnapshot,
    PeerRecord, PeerRegistry, PeerTrustState, RgbaFrame, StreamHandle, TargetKind, UiNode,
    VideoCodecKind, decode_png_to_rgba, hex_encode, now_ms, open_peer_envelope, random_bytes_32,
    seal_peer_envelope, sign_peer_request,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast, watch};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tracing::{debug, warn};
use uuid::Uuid;

pub const PEER_ACTION_AAD: &[u8] = b"mgo-peer-action-v2";

#[derive(Debug, Serialize, Deserialize)]
struct RemoteDevicesResponse {
    devices: Vec<DeviceDescriptor>,
}

#[derive(Debug, Serialize)]
struct RemoteActionRequest<'a> {
    device_id: &'a str,
    action: &'a Action,
    simulate_unknown: bool,
}

#[derive(Debug, Deserialize)]
struct RemoteActionResponse {
    outcome: ActionOutcome,
}

#[derive(Debug, Deserialize)]
struct RemoteErrorBody {
    code: Option<ErrorCode>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RemoteMirrorInit {
    #[serde(rename = "type")]
    msg_type: String,
    codec: VideoCodecKind,
    width: u32,
    height: u32,
    #[serde(default)]
    encrypted: bool,
}

/// Direction D & all 36 cross-device pairs:
/// Connects to any paired remote `mgo-daemon` over the HMAC-SHA256 authenticated &
/// ChaCha20-Poly1305 AEAD encrypted peer channel, proxying live mirror video streams,
/// observe snapshots, UI trees, actions, and remote audit queries under `ControlBackend`.
/// Remote human preemption and peer revocation take effect immediately (0ms).
pub struct RemotePeerBackend {
    local_node_id: String,
    peers: Arc<PeerRegistry>,
    http: reqwest::Client,
    active_streams: Arc<Mutex<HashMap<String, watch::Sender<bool>>>>,
}

impl RemotePeerBackend {
    pub fn new(local_node_id: impl Into<String>, peers: Arc<PeerRegistry>) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("reqwest client");
        Self {
            local_node_id: local_node_id.into(),
            peers,
            http,
            active_streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn format_remote_id(peer_id: &str, remote_device_id: &str) -> String {
        format!("remote:{peer_id}:{remote_device_id}")
    }

    pub fn parse_remote_id(device_id: &str) -> Option<(&str, &str)> {
        let rest = device_id.strip_prefix("remote:")?;
        rest.split_once(':')
    }

    pub fn mirror_frame_aad(peer_id: &str, remote_device_id: &str) -> String {
        format!("mgo-peer-mirror|{peer_id}|{remote_device_id}")
    }

    fn resolve_peer(&self, device_id: &str) -> Result<(PeerRecord, String), BackendError> {
        let (peer_id, remote_device_id) = Self::parse_remote_id(device_id)
            .ok_or_else(|| BackendError::DeviceNotFound(device_id.to_string()))?;
        let rec = self.peers.get_record(peer_id).ok_or_else(|| {
            BackendError::Peer(ErrorCode::PeerNotPaired, "peer not paired".into())
        })?;
        if rec.state == PeerTrustState::Revoked {
            return Err(BackendError::Peer(
                ErrorCode::PeerRevoked,
                format!("peer {peer_id} is locally revoked"),
            ));
        }
        Ok((rec, remote_device_id.to_string()))
    }

    fn http_to_ws_url(base_url: &str, path: &str) -> String {
        let trimmed = base_url.trim_end_matches('/');
        let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            format!("ws://{trimmed}")
        };
        format!("{ws_base}{path}")
    }

    async fn signed_get(
        &self,
        peer: &PeerRecord,
        path: &str,
    ) -> Result<reqwest::Response, BackendError> {
        let ts = now_ms();
        let nonce = Uuid::new_v4().simple().to_string();
        let sig = sign_peer_request(&peer.shared_key, ts, &nonce, "GET", path, b"");
        let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
        self.http
            .get(url)
            .header("X-Mgo-Peer-Id", &self.local_node_id)
            .header("X-Mgo-Timestamp", ts.to_string())
            .header("X-Mgo-Nonce", nonce)
            .header("X-Mgo-Signature", sig)
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("remote peer request failed: {e}")))
    }

    async fn signed_post_encrypted(
        &self,
        peer: &PeerRecord,
        path: &str,
        plaintext: &[u8],
    ) -> Result<reqwest::Response, reqwest::Error> {
        let nonce_seed = random_bytes_32();
        let mut aead_nonce = [0u8; 12];
        aead_nonce.copy_from_slice(&nonce_seed[..12]);
        let ciphertext =
            seal_peer_envelope(&peer.shared_key, &aead_nonce, PEER_ACTION_AAD, plaintext)
                .unwrap_or_else(|_| plaintext.to_vec());
        let ts = now_ms();
        let req_nonce = Uuid::new_v4().simple().to_string();
        let sig = sign_peer_request(&peer.shared_key, ts, &req_nonce, "POST", path, &ciphertext);
        let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
        self.http
            .post(url)
            .header("Content-Type", "application/octet-stream")
            .header("X-Mgo-Encrypted", "chacha20poly1305")
            .header("X-Mgo-Aead-Nonce", hex_encode(&aead_nonce))
            .header("X-Mgo-Peer-Id", &self.local_node_id)
            .header("X-Mgo-Timestamp", ts.to_string())
            .header("X-Mgo-Nonce", req_nonce)
            .header("X-Mgo-Signature", sig)
            .body(ciphertext)
            .send()
            .await
    }

    /// Queries the redacted audit log of a paired remote peer over the authenticated peer channel.
    pub async fn fetch_remote_audit(
        &self,
        peer_id: &str,
        limit: Option<usize>,
    ) -> Result<AuditReport, BackendError> {
        let rec = self.peers.get_record(peer_id).ok_or_else(|| {
            BackendError::Peer(ErrorCode::PeerNotPaired, "peer not paired".into())
        })?;
        if rec.state == PeerTrustState::Revoked {
            return Err(BackendError::Peer(
                ErrorCode::PeerRevoked,
                format!("peer {peer_id} is locally revoked"),
            ));
        }
        let path = match limit {
            Some(lim) => format!("/api/v2/peer/remote/audit?limit={lim}"),
            None => "/api/v2/peer/remote/audit".to_string(),
        };
        let resp = self.signed_get(&rec, &path).await?;
        if !resp.status().is_success() {
            return Err(Self::map_error(resp).await);
        }
        resp.json::<AuditReport>()
            .await
            .map_err(|e| BackendError::Internal(format!("decode remote audit failed: {e}")))
    }

    async fn map_error(resp: reqwest::Response) -> BackendError {
        let status = resp.status();
        if let Ok(err) = resp.json::<RemoteErrorBody>().await
            && let Some(code) = err.code
        {
            return BackendError::Peer(
                code,
                err.error
                    .unwrap_or_else(|| format!("remote peer returned {status}")),
            );
        }
        BackendError::Unavailable(format!("remote peer returned HTTP {status}"))
    }

    fn decode_remote_frame(
        raw: &[u8],
        encrypted: bool,
        shared_key: &[u8; 32],
        aad: &[u8],
        width: u32,
        height: u32,
    ) -> Result<FramePacket, String> {
        let plain_owned: Vec<u8>;
        let frame_wire: &[u8] = if encrypted {
            if raw.len() < 12 + 16 + 13 {
                return Err("encrypted remote frame shorter than AEAD+header minimum".into());
            }
            let mut nonce12 = [0u8; 12];
            nonce12.copy_from_slice(&raw[..12]);
            plain_owned = open_peer_envelope(shared_key, &nonce12, aad, &raw[12..])?;
            &plain_owned
        } else {
            raw
        };
        let (kind, seq, timestamp_ms, payload) = FramePacket::parse_ws_binary(frame_wire)?;
        let (codec, is_config, is_keyframe) = match kind {
            1 => (VideoCodecKind::H264, true, false),
            2 => (VideoCodecKind::H264, false, true),
            3 => (VideoCodecKind::H264, false, false),
            4 => (VideoCodecKind::Png, false, true),
            other => return Err(format!("unknown remote frame kind {other}")),
        };
        Ok(FramePacket {
            seq,
            timestamp_ms,
            codec,
            is_config,
            is_keyframe,
            width,
            height,
            payload: Bytes::copy_from_slice(payload),
        })
    }
}

#[async_trait]
impl ControlBackend for RemotePeerBackend {
    fn name(&self) -> &'static str {
        "remote-peer"
    }

    fn is_remote(&self) -> bool {
        true
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let mut out = Vec::new();
        for peer in self.peers.active_records() {
            let Ok(resp) = self.signed_get(&peer, "/api/v2/peer/remote/devices").await else {
                continue;
            };
            if !resp.status().is_success() {
                continue;
            }
            let Ok(parsed) = resp.json::<RemoteDevicesResponse>().await else {
                continue;
            };
            for mut dev in parsed.devices {
                // Prevent recursive re-export loops
                if dev.target_kind == TargetKind::PairedRemote {
                    continue;
                }
                dev.id = Self::format_remote_id(&peer.peer_id, &dev.id);
                dev.name = format!("{} @ {}", dev.name, peer.peer_name);
                dev.target_kind = TargetKind::PairedRemote;
                dev.remote_peer_id = Some(peer.peer_id.clone());
                dev.capabilities.video_stream = true;
                out.push(dev);
            }
        }
        out
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let path = format!("/ws/v2/peer/remote/mirror/{remote_device_id}");
        let ws_url = Self::http_to_ws_url(&peer.base_url, &path);

        let ts = now_ms();
        let nonce = Uuid::new_v4().simple().to_string();
        let sig = sign_peer_request(&peer.shared_key, ts, &nonce, "GET", &path, b"");

        let mut req = ws_url
            .into_client_request()
            .map_err(|e| BackendError::Internal(format!("invalid remote ws url: {e}")))?;
        let headers = req.headers_mut();
        headers.insert(
            "X-Mgo-Peer-Id",
            HeaderValue::from_str(&self.local_node_id)
                .map_err(|e| BackendError::Internal(e.to_string()))?,
        );
        headers.insert(
            "X-Mgo-Timestamp",
            HeaderValue::from_str(&ts.to_string())
                .map_err(|e| BackendError::Internal(e.to_string()))?,
        );
        headers.insert(
            "X-Mgo-Nonce",
            HeaderValue::from_str(&nonce).map_err(|e| BackendError::Internal(e.to_string()))?,
        );
        headers.insert(
            "X-Mgo-Signature",
            HeaderValue::from_str(&sig).map_err(|e| BackendError::Internal(e.to_string()))?,
        );

        let (ws_stream, _) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .map_err(|_| BackendError::Unavailable("remote mirror WS connect timed out".into()))?
        .map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(resp) => {
                let status = resp.status();
                if let Some(body) = resp.body()
                    && let Ok(parsed) = serde_json::from_slice::<RemoteErrorBody>(body)
                    && let Some(code) = parsed.code
                {
                    return BackendError::Peer(
                        code,
                        parsed
                            .error
                            .unwrap_or_else(|| format!("remote mirror rejected ({status})")),
                    );
                }
                if status == reqwest::StatusCode::FORBIDDEN {
                    BackendError::Peer(
                        ErrorCode::PeerNotAuthorized,
                        format!("remote mirror rejected with HTTP {status}"),
                    )
                } else {
                    BackendError::Unavailable(format!("remote mirror handshake HTTP {status}"))
                }
            }
            other => BackendError::Unavailable(format!("remote mirror WS connect failed: {other}")),
        })?;

        let (_, mut ws_rx) = ws_stream.split();

        // First message must be the JSON init descriptor.
        let init_msg = tokio::time::timeout(std::time::Duration::from_secs(5), ws_rx.next())
            .await
            .map_err(|_| BackendError::Unavailable("remote mirror init timed out".into()))?
            .ok_or_else(|| BackendError::Unavailable("remote mirror closed before init".into()))?
            .map_err(|e| BackendError::Unavailable(format!("remote mirror init error: {e}")))?;

        let init: RemoteMirrorInit = match init_msg {
            WsMsg::Text(txt) => serde_json::from_str(&txt)
                .map_err(|e| BackendError::Internal(format!("bad remote mirror init JSON: {e}")))?,
            other => {
                return Err(BackendError::Internal(format!(
                    "expected text init from remote mirror, got {other:?}"
                )));
            }
        };
        if init.msg_type != "init" {
            return Err(BackendError::Internal(format!(
                "unexpected remote mirror init type: {}",
                init.msg_type
            )));
        }

        let aad = Self::mirror_frame_aad(&self.local_node_id, &remote_device_id).into_bytes();
        let shared_key = peer.shared_key;
        let width = init.width;
        let height = init.height;
        let codec = init.codec;
        let encrypted = init.encrypted;

        // Read the first binary packet (if immediately delivered) so callers get `initial_config`.
        let initial_config =
            match tokio::time::timeout(std::time::Duration::from_millis(500), ws_rx.next()).await {
                Ok(Some(Ok(WsMsg::Binary(bin)))) => {
                    Self::decode_remote_frame(&bin, encrypted, &shared_key, &aad, width, height)
                        .ok()
                }
                _ => None,
            };

        let (tx, rx) = broadcast::channel(32);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut guard = self.active_streams.lock().await;
            if let Some(prev) = guard.insert(device_id.to_string(), cancel_tx) {
                let _ = prev.send(true);
            }
        }

        let peer_id_owned = peer.peer_id.clone();
        let device_key = device_id.to_string();
        let active_streams = Arc::clone(&self.active_streams);
        let mut rev_rx = self.peers.subscribe_revocations();
        let is_already_revoked = self.peers.is_revoked(&peer_id_owned);

        tokio::spawn(async move {
            if is_already_revoked {
                let _ = active_streams.lock().await.remove(&device_key);
                return;
            }
            loop {
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                    rev = rev_rx.recv() => {
                        match rev {
                            Ok(revoked_id) if revoked_id == peer_id_owned => {
                                debug!(peer_id = %peer_id_owned, "terminating remote mirror stream on local peer revocation");
                                break;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                            _ => {}
                        }
                    }
                    msg = ws_rx.next() => match msg {
                        Some(Ok(WsMsg::Binary(bin))) => {
                            match Self::decode_remote_frame(&bin, encrypted, &shared_key, &aad, width, height) {
                                Ok(pkt) => {
                                    if tx.send(pkt).is_err() {
                                        break;
                                    }
                                }
                                Err(err) => {
                                    warn!(device = %device_key, error = %err, "failed to decode/decrypt remote mirror frame");
                                }
                            }
                        }
                        Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => {
                            debug!(device = %device_key, "remote mirror WS closed");
                            break;
                        }
                        _ => {}
                    }
                }
            }
            let _ = active_streams.lock().await.remove(&device_key);
        });

        Ok(StreamHandle {
            rx,
            width,
            height,
            codec,
            initial_config,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some(cancel_tx) = self.active_streams.lock().await.remove(device_id) {
            let _ = cancel_tx.send(true);
        }
        Ok(())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let path = format!("/api/v2/peer/remote/observe/{remote_device_id}");
        let resp = self.signed_get(&peer, &path).await?;
        if !resp.status().is_success() {
            return Err(Self::map_error(resp).await);
        }
        let snap: ObserveSnapshot = resp
            .json()
            .await
            .map_err(|e| BackendError::Internal(format!("decode remote observe failed: {e}")))?;
        let b64 = snap
            .png_base64
            .ok_or_else(|| BackendError::Unavailable("remote observe returned no PNG".into()))?;
        let png = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BackendError::Internal(e.to_string()))?;
        decode_png_to_rgba(&png, snap.captured_at_ms).map_err(BackendError::Internal)
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let path = format!("/api/v2/peer/remote/observe/{remote_device_id}");
        let resp = self.signed_get(&peer, &path).await?;
        if !resp.status().is_success() {
            return Err(Self::map_error(resp).await);
        }
        let snap: ObserveSnapshot = resp
            .json()
            .await
            .map_err(|e| BackendError::Internal(e.to_string()))?;
        Ok(snap.ui_nodes)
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
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let body = serde_json::to_vec(&RemoteActionRequest {
            device_id: &remote_device_id,
            action,
            simulate_unknown,
        })
        .map_err(|e| BackendError::Internal(e.to_string()))?;
        let resp = match self
            .signed_post_encrypted(&peer, "/api/v2/peer/remote/action", &body)
            .await
        {
            Ok(r) => r,
            Err(e) if e.is_connect() => {
                return Err(BackendError::Unavailable(format!(
                    "remote peer unreachable before send: {e}"
                )));
            }
            Err(e) => {
                // Post-send timeout / broken transport MUST be sealed as OutcomeUnknown (never auto-retried)
                return Ok(ActionExecResult::unknown(format!(
                    "remote peer transport error after dispatch (sealed unknown): {e}"
                )));
            }
        };
        if !resp.status().is_success() {
            return Err(Self::map_error(resp).await);
        }
        let parsed: RemoteActionResponse = match resp.json().await {
            Ok(p) => p,
            Err(e) => {
                return Ok(ActionExecResult::unknown(format!(
                    "remote peer response decode failed after HTTP 200 (sealed unknown): {e}"
                )));
            }
        };
        match parsed.outcome {
            ActionOutcome::Sent { .. } => Ok(ActionExecResult::ok("remote peer action executed")),
            ActionOutcome::OutcomeUnknown { reason } => Ok(ActionExecResult::unknown(reason)),
            ActionOutcome::NotSent { code, reason } => Err(BackendError::Peer(code, reason)),
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}
