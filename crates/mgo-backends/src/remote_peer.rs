use async_trait::async_trait;
use base64::Engine as _;
use bytes::Bytes;
use futures_util::StreamExt;
use mgo_core::{
    Action, ActionExecResult, ActionOutcome, ApprovalRequiredInfo, ApprovalToken, AuditReport,
    BackendError, ControlBackend, DeviceDescriptor, ErrorCode, FramePacket, HumanInputEvent,
    LatencyStats, ObserveSnapshot, PeerRecord, PeerRegistry, PeerTrustState, RgbaFrame,
    StreamHandle, TargetKind, UiNode, VideoCodecKind, decode_png_to_rgba, hex_decode, hex_encode,
    now_ms, open_peer_envelope, random_bytes_32, seal_peer_envelope, sign_peer_request,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{Mutex, broadcast, watch};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as WsCloseFrame;
use tracing::{debug, warn};
use uuid::Uuid;

pub const PEER_ACTION_AAD: &[u8] = b"mgo-peer-action-v2";
pub const PEER_ACTION_RESP_AAD: &[u8] = b"mgo-peer-action-resp-v2";
pub const PEER_OBSERVE_AAD: &[u8] = b"mgo-peer-observe-v2";
pub const PEER_AUDIT_AAD: &[u8] = b"mgo-peer-audit-v2";

const RECONNECT_BACKOFF_MS: &[u64] = &[500, 1_000, 2_000, 4_000];
const MAX_CONSECUTIVE_RECONNECT_ATTEMPTS: usize = 5;
const RECEIVER_POLL_INTERVAL_MS: u64 = 50;
const ACTIVE_STREAM_RECEIVER_CHECK_MS: u64 = 250;
const WS_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const WS_INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Strict upper bound on remote peer HTTP error response bodies (16 KiB) to prevent OOM / DoS.
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;

type RemoteMirrorWsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type ActiveStreamMap = Arc<Mutex<HashMap<String, (u64, watch::Sender<bool>)>>>;

struct ConnectedRemoteMirror {
    ws_stream: RemoteMirrorWsStream,
    init: RemoteMirrorInit,
    shared_key: [u8; 32],
}

enum MirrorConnectError {
    /// Auth / revocation / AEAD / downgrade rejection: terminate immediately with ZERO retries.
    Fatal(BackendError),
    /// Network / timeout / server restart error: eligible for bounded exponential-backoff retry.
    Transient(BackendError),
}

impl MirrorConnectError {
    fn into_backend_error(self) -> BackendError {
        match self {
            Self::Fatal(e) | Self::Transient(e) => e,
        }
    }
}

pub(crate) fn reconnect_backoff_delay(attempt_index: usize) -> std::time::Duration {
    let idx = attempt_index.min(RECONNECT_BACKOFF_MS.len() - 1);
    std::time::Duration::from_millis(RECONNECT_BACKOFF_MS[idx])
}

#[derive(Debug, Serialize, Deserialize)]
struct RemoteDevicesResponse {
    devices: Vec<DeviceDescriptor>,
}

#[derive(Debug, Serialize)]
struct RemoteActionRequest<'a> {
    device_id: &'a str,
    action: &'a Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approval_token: Option<&'a ApprovalToken>,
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
    #[serde(default)]
    approval_id: Option<Uuid>,
    #[serde(default)]
    approval: Option<ApprovalRequiredInfo>,
    #[serde(default)]
    outcome: Option<ActionOutcome>,
}

#[derive(Debug, Deserialize)]
struct RemoteMirrorInit {
    #[serde(rename = "type")]
    msg_type: String,
    codec: VideoCodecKind,
    width: u32,
    height: u32,
    encrypted: bool,
}

enum PostEncryptedError {
    Seal(String),
    Transport(reqwest::Error),
}

/// Direction D & all 36 cross-device pairs:
/// Connects to any paired remote `mgo-daemon` over the HMAC-SHA256 authenticated &
/// unconditionally ChaCha20-Poly1305 AEAD encrypted peer channel, proxying live mirror
/// video streams, observe snapshots, UI trees, actions, and remote audit queries under
/// `ControlBackend`. Remote human preemption and peer revocation take effect immediately (0ms).
pub struct RemotePeerBackend {
    local_node_id: String,
    peers: Arc<PeerRegistry>,
    http: reqwest::Client,
    active_streams: ActiveStreamMap,
    next_stream_id: AtomicU64,
}

impl RemotePeerBackend {
    pub fn new(local_node_id: impl Into<String>, peers: Arc<PeerRegistry>) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("reqwest client");
        Self {
            local_node_id: local_node_id.into(),
            peers,
            http,
            active_streams: Arc::new(Mutex::new(HashMap::new())),
            next_stream_id: AtomicU64::new(1),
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
            .header("X-Mgo-Require-Encrypted", "chacha20poly1305")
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
    ) -> Result<reqwest::Response, PostEncryptedError> {
        let nonce_seed = random_bytes_32();
        let mut aead_nonce = [0u8; 12];
        aead_nonce.copy_from_slice(&nonce_seed[..12]);
        // Fail closed: NEVER fall back to plaintext if AEAD sealing fails.
        let ciphertext =
            seal_peer_envelope(&peer.shared_key, &aead_nonce, PEER_ACTION_AAD, plaintext)
                .map_err(PostEncryptedError::Seal)?;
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
            .map_err(PostEncryptedError::Transport)
    }

    /// Unconditionally decrypts a ChaCha20-Poly1305 AEAD peer HTTP response body.
    /// Rejects any plaintext or tampered response fail-closed.
    async fn open_encrypted_response(
        resp: reqwest::Response,
        shared_key: &[u8; 32],
        aad: &[u8],
    ) -> Result<Vec<u8>, BackendError> {
        let enc = resp
            .headers()
            .get("X-Mgo-Encrypted")
            .and_then(|v| v.to_str().ok());
        if enc != Some("chacha20poly1305") {
            return Err(BackendError::Peer(
                ErrorCode::PeerNotAuthorized,
                "remote peer returned unencrypted response (ChaCha20-Poly1305 AEAD required)"
                    .into(),
            ));
        }
        let nonce_hex = resp
            .headers()
            .get("X-Mgo-Aead-Nonce")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                BackendError::Peer(
                    ErrorCode::PeerNotAuthorized,
                    "remote peer AEAD response missing X-Mgo-Aead-Nonce".into(),
                )
            })?
            .to_string();
        let nonce_vec = hex_decode(&nonce_hex).map_err(|_| {
            BackendError::Peer(
                ErrorCode::PeerNotAuthorized,
                "invalid remote peer X-Mgo-Aead-Nonce hex".into(),
            )
        })?;
        let nonce12: [u8; 12] = nonce_vec.try_into().map_err(|_| {
            BackendError::Peer(
                ErrorCode::PeerNotAuthorized,
                "remote peer X-Mgo-Aead-Nonce must be 12 bytes".into(),
            )
        })?;
        let body = resp
            .bytes()
            .await
            .map_err(|e| BackendError::Unavailable(format!("remote peer read body failed: {e}")))?;
        open_peer_envelope(shared_key, &nonce12, aad, &body).map_err(|_| {
            BackendError::Peer(
                ErrorCode::PeerNotAuthorized,
                "remote peer AEAD response authentication failed".into(),
            )
        })
    }

    /// Queries the redacted audit log of a paired remote peer over the authenticated & AEAD-encrypted peer channel.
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
        let plain = Self::open_encrypted_response(resp, &rec.shared_key, PEER_AUDIT_AAD).await?;
        serde_json::from_slice::<AuditReport>(&plain)
            .map_err(|e| BackendError::Internal(format!("decode remote audit failed: {e}")))
    }

    /// Strictly bounded chunked read for remote HTTP error responses (capped at `MAX_ERROR_BODY_BYTES`).
    /// Fails closed (`None`) if `Content-Length` or accumulated chunks exceed the limit or read errors.
    async fn read_bounded_error_body(mut resp: reqwest::Response) -> Option<Vec<u8>> {
        if let Some(len) = resp.content_length()
            && len > MAX_ERROR_BODY_BYTES as u64
        {
            return None;
        }
        let mut buf = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if buf.len().saturating_add(chunk.len()) > MAX_ERROR_BODY_BYTES {
                        return None;
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok(None) => return Some(buf),
                Err(_) => return None,
            }
        }
    }

    /// Strict allowlist of remote `ErrorCode` variants permitted on non-action endpoints
    /// (`observe`, `ui_tree`, `audit`, `mirror WS`, `discover`).
    /// NEVER propagates controller-local lease/fence errors (`StaleFence`, `LeaseRequired`,
    /// `OperationInFlight`), `HumanControlActive`, or `ApprovalRequired`.
    fn map_allowed_non_action_error_code(
        status: reqwest::StatusCode,
        code: ErrorCode,
        msg: String,
    ) -> BackendError {
        match code {
            ErrorCode::PeerRevoked | ErrorCode::PeerNotAuthorized | ErrorCode::PeerNotPaired => {
                BackendError::Peer(code, msg)
            }
            ErrorCode::DeviceUnauthorized => BackendError::Unauthorized(msg),
            ErrorCode::NotFound => BackendError::DeviceNotFound(msg),
            ErrorCode::DeviceUnavailable => BackendError::Unavailable(msg),
            disallowed => BackendError::Unavailable(format!(
                "remote peer returned disallowed non-action error code {disallowed:?} (HTTP {status})"
            )),
        }
    }

    /// Strict allowlist of non-approval remote `ErrorCode` variants permitted on action RPCs.
    /// NEVER propagates controller-local lease/fence errors (`StaleFence`, `LeaseRequired`,
    /// `OperationInFlight`) or unverified `ApprovalRequired`.
    fn map_allowed_action_error_code(
        status: reqwest::StatusCode,
        code: ErrorCode,
        msg: String,
    ) -> BackendError {
        match code {
            ErrorCode::PeerRevoked
            | ErrorCode::PeerNotAuthorized
            | ErrorCode::PeerNotPaired
            | ErrorCode::HumanControlActive => BackendError::Peer(code, msg),
            ErrorCode::DeviceUnauthorized => BackendError::Unauthorized(msg),
            ErrorCode::NotFound => BackendError::DeviceNotFound(msg),
            ErrorCode::DeviceUnavailable => BackendError::Unavailable(msg),
            ErrorCode::InvalidInput => BackendError::InvalidInput(msg),
            disallowed => BackendError::Unavailable(format!(
                "remote peer returned disallowed action error code {disallowed:?} (HTTP {status})"
            )),
        }
    }

    fn extract_remote_error_code(
        status: reqwest::StatusCode,
        err: RemoteErrorBody,
    ) -> Option<(
        ErrorCode,
        String,
        Option<Uuid>,
        Option<ApprovalRequiredInfo>,
    )> {
        if let Some(code) = err.code {
            let msg = err
                .error
                .unwrap_or_else(|| format!("remote peer returned {status}"));
            return Some((code, msg, err.approval_id, err.approval));
        }
        if let Some(ActionOutcome::NotSent { code, reason }) = err.outcome {
            return Some((code, reason, err.approval_id, err.approval));
        }
        None
    }

    /// Maps non-2xx responses for non-action endpoints (`observe`, `ui_tree`, `audit`) using
    /// a strictly bounded error body read and strict non-action error code allowlist.
    async fn map_error(resp: reqwest::Response) -> BackendError {
        let status = resp.status();
        let Some(body) = Self::read_bounded_error_body(resp).await else {
            return BackendError::Unavailable(format!(
                "remote peer returned HTTP {status} (error body exceeded {MAX_ERROR_BODY_BYTES} bytes or unreadable)"
            ));
        };
        if let Ok(err) = serde_json::from_slice::<RemoteErrorBody>(&body)
            && let Some((code, msg, _, _)) = Self::extract_remote_error_code(status, err)
        {
            return Self::map_allowed_non_action_error_code(status, code, msg);
        }
        BackendError::Unavailable(format!("remote peer returned HTTP {status}"))
    }

    /// Maps non-2xx responses for `POST /api/v2/peer/remote/action`:
    /// - Enforces bounded `MAX_ERROR_BODY_BYTES` reads for both plaintext and AEAD errors.
    /// - Rejects plaintext (unencrypted) `APPROVAL_REQUIRED` fail-closed.
    /// - Decrypts AEAD-encrypted `APPROVAL_REQUIRED` responses with `peer.shared_key` + `PEER_ACTION_RESP_AAD`
    ///   and strictly validates `ApprovalRequiredInfo` bindings (`target_node_id`, `target_device_id`,
    ///   `action_kind`, `payload_digest`, and `approval_id` consistency) fail-closed.
    /// - Enforces a strict allowlist of remote `ErrorCode` variants (never propagating controller-local
    ///   `StaleFence`, `LeaseRequired`, or `OperationInFlight`).
    async fn map_action_error(
        resp: reqwest::Response,
        peer: &PeerRecord,
        remote_device_id: &str,
        action: &Action,
    ) -> BackendError {
        let status = resp.status();
        let enc_hdr = resp
            .headers()
            .get("X-Mgo-Encrypted")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let nonce_hdr = resp
            .headers()
            .get("X-Mgo-Aead-Nonce")
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);

        let is_aead = enc_hdr.is_some() || nonce_hdr.is_some();
        let Some(raw_body) = Self::read_bounded_error_body(resp).await else {
            return BackendError::Unavailable(format!(
                "remote peer action returned HTTP {status} (error body exceeded {MAX_ERROR_BODY_BYTES} bytes or unreadable)"
            ));
        };

        if is_aead {
            if enc_hdr.as_deref() != Some("chacha20poly1305") {
                return BackendError::Unavailable(
                    "remote peer action returned unsupported AEAD error cipher".into(),
                );
            }
            let Some(nonce_hex) = nonce_hdr.as_deref() else {
                return BackendError::Unavailable(
                    "remote peer AEAD error response missing X-Mgo-Aead-Nonce".into(),
                );
            };
            let Ok(nonce_vec) = hex_decode(nonce_hex) else {
                return BackendError::Unavailable(
                    "invalid remote peer AEAD error X-Mgo-Aead-Nonce hex".into(),
                );
            };
            let Ok(nonce12): Result<[u8; 12], _> = nonce_vec.try_into() else {
                return BackendError::Unavailable(
                    "remote peer AEAD error X-Mgo-Aead-Nonce must be 12 bytes".into(),
                );
            };
            let Ok(plain) =
                open_peer_envelope(&peer.shared_key, &nonce12, PEER_ACTION_RESP_AAD, &raw_body)
            else {
                return BackendError::Unavailable(
                    "remote peer AEAD error response authentication failed".into(),
                );
            };
            let Ok(err) = serde_json::from_slice::<RemoteErrorBody>(&plain) else {
                return BackendError::Unavailable(format!(
                    "remote peer returned undecodable AEAD error body (HTTP {status})"
                ));
            };
            let Some((code, msg, approval_id, approval)) =
                Self::extract_remote_error_code(status, err)
            else {
                return BackendError::Unavailable(format!(
                    "remote peer returned AEAD error without code (HTTP {status})"
                ));
            };
            if code == ErrorCode::ApprovalRequired {
                if status != reqwest::StatusCode::FORBIDDEN {
                    return BackendError::Unavailable(format!(
                        "remote peer returned APPROVAL_REQUIRED with non-403 status {status}"
                    ));
                }
                match approval {
                    Some(info) => {
                        let expected_kind = action.kind_name();
                        let expected_digest = action.payload_sha256();
                        let id_matches = approval_id.is_none_or(|id| id == info.approval_id);
                        if !id_matches
                            || info.target_node_id.as_deref() != Some(peer.peer_id.as_str())
                            || info.target_device_id != remote_device_id
                            || info.action_kind != expected_kind
                            || info.payload_digest != expected_digest
                        {
                            return BackendError::Unavailable(
                                "remote peer ApprovalRequiredInfo failed strict action/target binding validation"
                                    .into(),
                            );
                        }
                        return BackendError::ApprovalRequired {
                            reason: msg,
                            approval: Some(Box::new(info)),
                        };
                    }
                    None => {
                        if approval_id.is_some() {
                            return BackendError::Unavailable(
                                "remote peer returned unbound approval_id without ApprovalRequiredInfo"
                                    .into(),
                            );
                        }
                        return BackendError::ApprovalRequired {
                            reason: msg,
                            approval: None,
                        };
                    }
                }
            }
            return Self::map_allowed_action_error_code(status, code, msg);
        }

        // Plaintext error body (e.g. pre-auth PEER_REVOKED / PEER_NOT_AUTHORIZED or 409 HUMAN_CONTROL_ACTIVE).
        // Plaintext APPROVAL_REQUIRED is ALWAYS rejected fail-closed (must be AEAD-encrypted!).
        if let Ok(err) = serde_json::from_slice::<RemoteErrorBody>(&raw_body)
            && let Some((code, msg, _, _)) = Self::extract_remote_error_code(status, err)
        {
            if code == ErrorCode::ApprovalRequired {
                return BackendError::Unavailable(
                    "rejected unencrypted remote APPROVAL_REQUIRED response (ChaCha20-Poly1305 AEAD required)"
                        .into(),
                );
            }
            return Self::map_allowed_action_error_code(status, code, msg);
        }
        BackendError::Unavailable(format!("remote peer returned HTTP {status}"))
    }

    /// Unconditionally decrypts a ChaCha20-Poly1305 AEAD encrypted remote mirror frame.
    /// Plaintext or tampered binary frames are always rejected fail-closed.
    fn decode_encrypted_remote_frame(
        raw: &[u8],
        shared_key: &[u8; 32],
        aad: &[u8],
        width: u32,
        height: u32,
    ) -> Result<FramePacket, String> {
        if raw.len() < 12 + 16 + 13 {
            return Err("encrypted remote frame shorter than AEAD+header minimum".into());
        }
        let mut nonce12 = [0u8; 12];
        nonce12.copy_from_slice(&raw[..12]);
        let plaintext = open_peer_envelope(shared_key, &nonce12, aad, &raw[12..])?;
        let (kind, seq, timestamp_ms, payload) = FramePacket::parse_ws_binary(&plaintext)?;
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

    fn is_fatal_ws_close(frame: Option<&WsCloseFrame>) -> bool {
        let Some(cf) = frame else {
            return false;
        };
        let code: u16 = cf.code.into();
        let reason = cf.reason.as_str();
        code == 4001
            || code == 4003
            || reason.contains("PEER_REVOKED")
            || reason.contains("PairedUnauth")
            || reason.contains("PEER_NOT_AUTHORIZED")
    }

    fn is_fatal_peer_error_code(code: ErrorCode) -> bool {
        matches!(
            code,
            ErrorCode::PeerRevoked | ErrorCode::PeerNotAuthorized | ErrorCode::PeerNotPaired
        )
    }

    /// Performs a fresh HMAC-SHA256 authenticated WS connect + mandatory AEAD `init` handshake
    /// (`encrypted: true`). Every attempt generates a fresh timestamp and replay-protected nonce.
    async fn connect_remote_mirror_ws(
        local_node_id: &str,
        peer: &PeerRecord,
        remote_device_id: &str,
    ) -> Result<ConnectedRemoteMirror, MirrorConnectError> {
        if peer.state == PeerTrustState::Revoked {
            return Err(MirrorConnectError::Fatal(BackendError::Peer(
                ErrorCode::PeerRevoked,
                format!("peer {} is locally revoked", peer.peer_id),
            )));
        }
        let path = format!("/ws/v2/peer/remote/mirror/{remote_device_id}");
        let ws_url = Self::http_to_ws_url(&peer.base_url, &path);

        let ts = now_ms();
        let nonce = Uuid::new_v4().simple().to_string();
        let sig = sign_peer_request(&peer.shared_key, ts, &nonce, "GET", &path, b"");

        let mut req = ws_url.into_client_request().map_err(|e| {
            MirrorConnectError::Fatal(BackendError::Internal(format!(
                "invalid remote ws url: {e}"
            )))
        })?;
        let headers = req.headers_mut();
        headers.insert(
            "x-mgo-peer-id",
            HeaderValue::from_str(local_node_id)
                .map_err(|e| MirrorConnectError::Fatal(BackendError::Internal(e.to_string())))?,
        );
        headers.insert(
            "x-mgo-timestamp",
            HeaderValue::from_str(&ts.to_string())
                .map_err(|e| MirrorConnectError::Fatal(BackendError::Internal(e.to_string())))?,
        );
        headers.insert(
            "x-mgo-nonce",
            HeaderValue::from_str(&nonce)
                .map_err(|e| MirrorConnectError::Fatal(BackendError::Internal(e.to_string())))?,
        );
        headers.insert(
            "x-mgo-signature",
            HeaderValue::from_str(&sig)
                .map_err(|e| MirrorConnectError::Fatal(BackendError::Internal(e.to_string())))?,
        );

        let (mut ws_stream, _) =
            tokio::time::timeout(WS_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(req))
                .await
                .map_err(|_| {
                    MirrorConnectError::Transient(BackendError::Unavailable(
                        "remote mirror WS connect timed out".into(),
                    ))
                })?
                .map_err(|e| match e {
                    tokio_tungstenite::tungstenite::Error::Http(resp) => {
                        let status = resp.status();
                        let status_u16 = status.as_u16();
                        if let Some(body) = resp.body()
                            && body.len() <= MAX_ERROR_BODY_BYTES
                        {
                            if let Ok(parsed) = serde_json::from_slice::<RemoteErrorBody>(body)
                                && let Some(code) = parsed.code
                            {
                                let msg = parsed.error.unwrap_or_else(|| {
                                    format!("remote mirror rejected ({status})")
                                });
                                let err =
                                    Self::map_allowed_non_action_error_code(status, code, msg);
                                return if Self::is_fatal_peer_error_code(err.error_code())
                                    || status_u16 == 401
                                    || status_u16 == 403
                                {
                                    MirrorConnectError::Fatal(err)
                                } else {
                                    MirrorConnectError::Transient(err)
                                };
                            }
                            let body_text = String::from_utf8_lossy(body);
                            if body_text.contains("PEER_REVOKED") {
                                return MirrorConnectError::Fatal(BackendError::Peer(
                                    ErrorCode::PeerRevoked,
                                    format!("remote mirror rejected with PEER_REVOKED ({status})"),
                                ));
                            }
                            if body_text.contains("PairedUnauth")
                                || body_text.contains("PEER_NOT_AUTHORIZED")
                            {
                                return MirrorConnectError::Fatal(BackendError::Peer(
                                    ErrorCode::PeerNotAuthorized,
                                    format!("remote mirror rejected ({status})"),
                                ));
                            }
                        }
                        if status_u16 == 401 || status_u16 == 403 {
                            MirrorConnectError::Fatal(BackendError::Peer(
                                ErrorCode::PeerNotAuthorized,
                                format!("remote mirror rejected with HTTP {status}"),
                            ))
                        } else {
                            MirrorConnectError::Transient(BackendError::Unavailable(format!(
                                "remote mirror handshake HTTP {status}"
                            )))
                        }
                    }
                    other => MirrorConnectError::Transient(BackendError::Unavailable(format!(
                        "remote mirror WS connect failed: {other}"
                    ))),
                })?;

        // First message must be the JSON init descriptor with `encrypted: true` (no MITM downgrade!).
        let init_msg = tokio::time::timeout(WS_INIT_TIMEOUT, ws_stream.next())
            .await
            .map_err(|_| {
                MirrorConnectError::Transient(BackendError::Unavailable(
                    "remote mirror init timed out".into(),
                ))
            })?
            .ok_or_else(|| {
                MirrorConnectError::Transient(BackendError::Unavailable(
                    "remote mirror closed before init".into(),
                ))
            })?
            .map_err(|e| {
                MirrorConnectError::Transient(BackendError::Unavailable(format!(
                    "remote mirror init error: {e}"
                )))
            })?;

        let init: RemoteMirrorInit = match init_msg {
            WsMsg::Text(txt) => serde_json::from_str(&txt).map_err(|e| {
                MirrorConnectError::Fatal(BackendError::Internal(format!(
                    "bad remote mirror init JSON: {e}"
                )))
            })?,
            WsMsg::Close(cf) => {
                if Self::is_fatal_ws_close(cf.as_ref()) {
                    let is_revoked = cf
                        .as_ref()
                        .is_some_and(|f| f.reason.as_str().contains("PEER_REVOKED"));
                    return Err(MirrorConnectError::Fatal(BackendError::Peer(
                        if is_revoked {
                            ErrorCode::PeerRevoked
                        } else {
                            ErrorCode::PeerNotAuthorized
                        },
                        "remote mirror closed with auth/revocation before init".into(),
                    )));
                }
                return Err(MirrorConnectError::Transient(BackendError::Unavailable(
                    "remote mirror closed before init".into(),
                )));
            }
            other => {
                return Err(MirrorConnectError::Fatal(BackendError::Internal(format!(
                    "expected text init from remote mirror, got {other:?}"
                ))));
            }
        };
        if init.msg_type != "init" {
            return Err(MirrorConnectError::Fatal(BackendError::Internal(format!(
                "unexpected remote mirror init type: {}",
                init.msg_type
            ))));
        }
        if !init.encrypted {
            return Err(MirrorConnectError::Fatal(BackendError::Peer(
                ErrorCode::PeerNotAuthorized,
                "remote mirror refused unencrypted stream (AEAD required)".into(),
            )));
        }

        Ok(ConnectedRemoteMirror {
            ws_stream,
            init,
            shared_key: peer.shared_key,
        })
    }

    /// Cancel-safe backoff sleep: wakes immediately on shutdown signal, channel drop,
    /// local peer revocation, or receiver drop (with zero 0ms busy-spinning).
    async fn wait_backoff(
        delay: std::time::Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        rev_rx: &mut broadcast::Receiver<String>,
        peers: &PeerRegistry,
        peer_id: &str,
        tx: &broadcast::Sender<FramePacket>,
    ) -> bool {
        if *cancel_rx.borrow() || peers.is_revoked(peer_id) || tx.receiver_count() == 0 {
            return false;
        }
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        let mut rx_check =
            tokio::time::interval(std::time::Duration::from_millis(RECEIVER_POLL_INTERVAL_MS));
        rx_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        rx_check.tick().await;
        loop {
            tokio::select! {
                biased;
                res = cancel_rx.changed() => {
                    if res.is_err() || *cancel_rx.borrow() {
                        return false;
                    }
                }
                rev = rev_rx.recv() => {
                    match rev {
                        Ok(id) if id == peer_id => return false,
                        Err(broadcast::error::RecvError::Lagged(_)) if peers.is_revoked(peer_id) => {
                            return false;
                        }
                        Err(broadcast::error::RecvError::Closed) => return false,
                        _ => {}
                    }
                }
                _ = &mut sleep => {
                    return !*cancel_rx.borrow()
                        && !peers.is_revoked(peer_id)
                        && tx.receiver_count() > 0;
                }
                _ = rx_check.tick() => {
                    if tx.receiver_count() == 0 || peers.is_revoked(peer_id) {
                        return false;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn connect_remote_mirror_cancellable(
        local_node_id: &str,
        peer: &PeerRecord,
        remote_device_id: &str,
        cancel_rx: &mut watch::Receiver<bool>,
        rev_rx: &mut broadcast::Receiver<String>,
        peers: &PeerRegistry,
        peer_id: &str,
        tx: &broadcast::Sender<FramePacket>,
    ) -> Option<Result<ConnectedRemoteMirror, MirrorConnectError>> {
        if *cancel_rx.borrow() || peers.is_revoked(peer_id) || tx.receiver_count() == 0 {
            return None;
        }
        let connect_fut = Self::connect_remote_mirror_ws(local_node_id, peer, remote_device_id);
        tokio::pin!(connect_fut);
        let mut rx_check =
            tokio::time::interval(std::time::Duration::from_millis(RECEIVER_POLL_INTERVAL_MS));
        rx_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        rx_check.tick().await;
        loop {
            tokio::select! {
                biased;
                res = cancel_rx.changed() => {
                    if res.is_err() || *cancel_rx.borrow() {
                        return None;
                    }
                }
                rev = rev_rx.recv() => {
                    match rev {
                        Ok(id) if id == peer_id => return None,
                        Err(broadcast::error::RecvError::Lagged(_)) if peers.is_revoked(peer_id) => {
                            return None;
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                        _ => {}
                    }
                }
                _ = rx_check.tick() => {
                    if tx.receiver_count() == 0 || peers.is_revoked(peer_id) {
                        return None;
                    }
                }
                res = &mut connect_fut => return Some(res),
            }
        }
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
                if dev.target_kind == TargetKind::PairedRemote || dev.id.starts_with("remote:") {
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
        let ConnectedRemoteMirror {
            mut ws_stream,
            init,
            shared_key,
        } = Self::connect_remote_mirror_ws(&self.local_node_id, &peer, &remote_device_id)
            .await
            .map_err(MirrorConnectError::into_backend_error)?;

        let aad = Self::mirror_frame_aad(&self.local_node_id, &remote_device_id).into_bytes();
        let width = init.width;
        let height = init.height;
        let codec = init.codec;

        // Read the first binary packet (if immediately delivered); fail closed on AEAD error!
        let initial_config = match tokio::time::timeout(
            std::time::Duration::from_millis(500),
            ws_stream.next(),
        )
        .await
        {
            Ok(Some(Ok(WsMsg::Binary(bin)))) => {
                let pkt =
                    Self::decode_encrypted_remote_frame(&bin, &shared_key, &aad, width, height)
                        .map_err(|e| {
                            BackendError::Peer(
                                ErrorCode::PeerNotAuthorized,
                                format!(
                                    "remote mirror initial frame failed AEAD verification: {e}"
                                ),
                            )
                        })?;
                Some(pkt)
            }
            Ok(Some(Ok(WsMsg::Close(cf)))) => {
                if Self::is_fatal_ws_close(cf.as_ref()) {
                    return Err(BackendError::Peer(
                        ErrorCode::PeerRevoked,
                        "remote mirror closed with revocation before delivering first encrypted frame"
                            .into(),
                    ));
                }
                return Err(BackendError::Unavailable(
                    "remote mirror closed before delivering first encrypted frame".into(),
                ));
            }
            Ok(Some(Err(_))) | Ok(None) => {
                return Err(BackendError::Unavailable(
                    "remote mirror closed before delivering first encrypted frame".into(),
                ));
            }
            _ => None,
        };

        let (tx, rx) = broadcast::channel(32);
        let stream_id = self.next_stream_id.fetch_add(1, Ordering::SeqCst);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut guard = self.active_streams.lock().await;
            if let Some((_, prev)) = guard.insert(device_id.to_string(), (stream_id, cancel_tx)) {
                let _ = prev.send(true);
            }
        }

        let local_node_id = self.local_node_id.clone();
        let peer_id_owned = peer.peer_id.clone();
        let device_key = device_id.to_string();
        let active_streams = Arc::clone(&self.active_streams);
        let peers = Arc::clone(&self.peers);
        let mut rev_rx = peers.subscribe_revocations();
        let is_already_revoked = peers.is_revoked(&peer_id_owned);

        tokio::spawn(async move {
            let mut ws_stream = ws_stream;
            let mut shared_key = shared_key;
            let mut cur_width = width;
            let mut cur_height = height;
            let mut consecutive_failures: usize = 0;

            if !is_already_revoked {
                'stream: loop {
                    let mut rx_idle_check = tokio::time::interval(
                        std::time::Duration::from_millis(ACTIVE_STREAM_RECEIVER_CHECK_MS),
                    );
                    rx_idle_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    rx_idle_check.tick().await;

                    let should_reconnect = loop {
                        tokio::select! {
                            biased;
                            res = cancel_rx.changed() => {
                                if res.is_err() || *cancel_rx.borrow() {
                                    break 'stream;
                                }
                            }
                            rev = rev_rx.recv() => {
                                match rev {
                                    Ok(revoked_id) if revoked_id == peer_id_owned => {
                                        debug!(peer_id = %peer_id_owned, "terminating remote mirror stream on local peer revocation");
                                        break 'stream;
                                    }
                                    Err(broadcast::error::RecvError::Lagged(_)) if peers.is_revoked(&peer_id_owned) => {
                                        debug!(peer_id = %peer_id_owned, "terminating remote mirror stream after lagged revocation check");
                                        break 'stream;
                                    }
                                    Err(broadcast::error::RecvError::Closed) => break 'stream,
                                    _ => {}
                                }
                            }
                            _ = rx_idle_check.tick() => {
                                if tx.receiver_count() == 0 || peers.is_revoked(&peer_id_owned) {
                                    break 'stream;
                                }
                            }
                            msg = ws_stream.next() => match msg {
                                Some(Ok(WsMsg::Binary(bin))) => {
                                    match Self::decode_encrypted_remote_frame(&bin, &shared_key, &aad, cur_width, cur_height) {
                                        Ok(pkt) => {
                                            consecutive_failures = 0;
                                            if tx.send(pkt).is_err() {
                                                break 'stream;
                                            }
                                        }
                                        Err(err) => {
                                            // Fail closed immediately on any AEAD verification failure (ZERO retries).
                                            warn!(device = %device_key, error = %err, "closing remote mirror stream after AEAD frame verification failure");
                                            break 'stream;
                                        }
                                    }
                                }
                                Some(Ok(WsMsg::Close(cf))) => {
                                    if Self::is_fatal_ws_close(cf.as_ref()) {
                                        warn!(device = %device_key, close = ?cf, "remote mirror closed with fatal revocation/auth code; stopping with zero retries");
                                        break 'stream;
                                    }
                                    debug!(device = %device_key, close = ?cf, "remote mirror WS closed transiently; attempting AEAD reconnect");
                                    break true;
                                }
                                Some(Err(err)) => {
                                    debug!(device = %device_key, error = %err, "remote mirror WS dropped transiently; attempting AEAD reconnect");
                                    break true;
                                }
                                None => {
                                    debug!(device = %device_key, "remote mirror WS EOF; attempting AEAD reconnect");
                                    break true;
                                }
                                _ => {}
                            }
                        }
                    };

                    if !should_reconnect {
                        break 'stream;
                    }

                    // Bounded exponential-backoff reconnect loop (500ms -> 1s -> 2s -> 4s, max 5 attempts).
                    loop {
                        if *cancel_rx.borrow()
                            || peers.is_revoked(&peer_id_owned)
                            || tx.receiver_count() == 0
                        {
                            break 'stream;
                        }
                        if consecutive_failures >= MAX_CONSECUTIVE_RECONNECT_ATTEMPTS {
                            warn!(
                                device = %device_key,
                                attempts = consecutive_failures,
                                "remote mirror exhausted max consecutive reconnect attempts; closing stream"
                            );
                            break 'stream;
                        }
                        let delay = reconnect_backoff_delay(consecutive_failures);
                        consecutive_failures += 1;
                        debug!(
                            device = %device_key,
                            attempt = consecutive_failures,
                            max_attempts = MAX_CONSECUTIVE_RECONNECT_ATTEMPTS,
                            delay_ms = delay.as_millis() as u64,
                            "backing off before remote mirror AEAD reconnect"
                        );
                        if !Self::wait_backoff(
                            delay,
                            &mut cancel_rx,
                            &mut rev_rx,
                            &peers,
                            &peer_id_owned,
                            &tx,
                        )
                        .await
                        {
                            break 'stream;
                        }

                        let Some(peer_rec) = peers.get_record(&peer_id_owned) else {
                            warn!(device = %device_key, peer_id = %peer_id_owned, "peer no longer paired; closing stream");
                            break 'stream;
                        };
                        if peer_rec.state == PeerTrustState::Revoked {
                            warn!(device = %device_key, peer_id = %peer_id_owned, "peer revoked before reconnect; closing stream");
                            break 'stream;
                        }

                        let Some(connect_res) = Self::connect_remote_mirror_cancellable(
                            &local_node_id,
                            &peer_rec,
                            &remote_device_id,
                            &mut cancel_rx,
                            &mut rev_rx,
                            &peers,
                            &peer_id_owned,
                            &tx,
                        )
                        .await
                        else {
                            break 'stream;
                        };

                        match connect_res {
                            Ok(connected) => {
                                debug!(
                                    device = %device_key,
                                    attempt = consecutive_failures,
                                    width = connected.init.width,
                                    height = connected.init.height,
                                    "remote mirror AEAD stream reconnected"
                                );
                                ws_stream = connected.ws_stream;
                                shared_key = connected.shared_key;
                                cur_width = connected.init.width;
                                cur_height = connected.init.height;
                                break;
                            }
                            Err(MirrorConnectError::Fatal(err)) => {
                                warn!(
                                    device = %device_key,
                                    error = %err,
                                    "fatal auth/revocation/AEAD error during reconnect; stopping with zero further retries"
                                );
                                break 'stream;
                            }
                            Err(MirrorConnectError::Transient(err)) => {
                                debug!(
                                    device = %device_key,
                                    attempt = consecutive_failures,
                                    error = %err,
                                    "transient remote mirror reconnect failure"
                                );
                            }
                        }
                    }
                }
            }

            let mut guard = active_streams.lock().await;
            if guard
                .get(&device_key)
                .is_some_and(|(id, _)| *id == stream_id)
            {
                guard.remove(&device_key);
            }
        });

        Ok(StreamHandle {
            rx,
            width,
            height,
            codec,
            initial_config,
            initial_keyframe: None,
        })
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        if let Some((_, cancel_tx)) = self.active_streams.lock().await.remove(device_id) {
            let _ = cancel_tx.send(true);
        }
        Ok(())
    }

    async fn stop_all_streams(&self) -> usize {
        let streams: Vec<_> = {
            self.active_streams
                .lock()
                .await
                .drain()
                .map(|(_, (_, cancel_tx))| cancel_tx)
                .collect()
        };
        let count = streams.len();
        for cancel_tx in streams {
            let _ = cancel_tx.send(true);
        }
        count
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let path = format!("/api/v2/peer/remote/observe/{remote_device_id}");
        let resp = self.signed_get(&peer, &path).await?;
        if !resp.status().is_success() {
            return Err(Self::map_error(resp).await);
        }
        let plain = Self::open_encrypted_response(resp, &peer.shared_key, PEER_OBSERVE_AAD).await?;
        let snap: ObserveSnapshot = serde_json::from_slice(&plain)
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
        let plain = Self::open_encrypted_response(resp, &peer.shared_key, PEER_OBSERVE_AAD).await?;
        let snap: ObserveSnapshot =
            serde_json::from_slice(&plain).map_err(|e| BackendError::Internal(e.to_string()))?;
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
        self.execute_action_with_approval(device_id, action, None, None, simulate_unknown)
            .await
    }

    async fn execute_action_with_approval(
        &self,
        device_id: &str,
        action: &Action,
        app_id: Option<&str>,
        approval_token: Option<&ApprovalToken>,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let body = serde_json::to_vec(&RemoteActionRequest {
            device_id: &remote_device_id,
            action,
            app_id,
            approval_token,
            simulate_unknown,
        })
        .map_err(|e| BackendError::Internal(e.to_string()))?;
        let resp = match self
            .signed_post_encrypted(&peer, "/api/v2/peer/remote/action", &body)
            .await
        {
            Ok(r) => r,
            Err(PostEncryptedError::Seal(e)) => {
                return Err(BackendError::Internal(format!(
                    "remote peer AEAD seal failed before send: {e}"
                )));
            }
            Err(PostEncryptedError::Transport(e)) if e.is_connect() => {
                return Err(BackendError::Unavailable(format!(
                    "remote peer unreachable before send: {e}"
                )));
            }
            Err(PostEncryptedError::Transport(e)) => {
                // Post-send timeout / broken transport MUST be sealed as OutcomeUnknown (never auto-retried)
                return Ok(ActionExecResult::unknown(format!(
                    "remote peer transport error after dispatch (sealed unknown): {e}"
                )));
            }
        };
        if !resp.status().is_success() {
            return Err(Self::map_action_error(resp, &peer, &remote_device_id, action).await);
        }
        let plain =
            Self::open_encrypted_response(resp, &peer.shared_key, PEER_ACTION_RESP_AAD).await?;
        let parsed: RemoteActionResponse = match serde_json::from_slice(&plain) {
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
            ActionOutcome::NotSent { code, reason } => Err(Self::map_allowed_action_error_code(
                reqwest::StatusCode::OK,
                code,
                reason,
            )),
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::SinkExt;
    use mgo_core::Platform;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn test_peer_backend(base_url: String) -> (RemotePeerBackend, String) {
        let peers = Arc::new(PeerRegistry::new());
        let key_hex = hex_encode(&[9u8; 32]);
        peers
            .register_confirmed_peer(
                "peer-test",
                "Test Peer",
                base_url,
                Platform::Linux,
                &key_hex,
                true,
            )
            .unwrap();
        let backend = RemotePeerBackend::new("node-local", peers);
        (
            backend,
            RemotePeerBackend::format_remote_id("peer-test", "dev-1"),
        )
    }

    #[tokio::test]
    async fn ws_mirror_rejects_unencrypted_init_downgrade() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let downgrade_init = serde_json::json!({
                "type": "init",
                "device_id": "dev-1",
                "codec": "png",
                "width": 32,
                "height": 32,
                "encrypted": false
            });
            let _ = ws
                .send(WsMsg::Text(downgrade_init.to_string().into()))
                .await;
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let err = backend
            .start_stream(&dev_id)
            .await
            .err()
            .expect("must reject encrypted:false init");
        assert_eq!(err.error_code(), ErrorCode::PeerNotAuthorized);
        server.abort();
    }

    #[tokio::test]
    async fn ws_mirror_rejects_plaintext_binary_frame_even_after_encrypted_init() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let init = serde_json::json!({
                "type": "init",
                "device_id": "dev-1",
                "codec": "png",
                "width": 32,
                "height": 32,
                "encrypted": true
            });
            let _ = ws.send(WsMsg::Text(init.to_string().into())).await;
            // Send an unencrypted raw FramePacket instead of AEAD ciphertext
            let raw_pkt = FramePacket {
                seq: 1,
                timestamp_ms: now_ms(),
                codec: VideoCodecKind::Png,
                is_config: false,
                is_keyframe: true,
                width: 32,
                height: 32,
                payload: Bytes::from_static(b"\x89PNG012345678901234567890123456789"),
            };
            let _ = ws.send(WsMsg::Binary(raw_pkt.to_ws_binary().into())).await;
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let err = backend
            .start_stream(&dev_id)
            .await
            .err()
            .expect("must reject plaintext binary frame");
        assert_eq!(err.error_code(), ErrorCode::PeerNotAuthorized);
        server.abort();
    }

    #[tokio::test]
    async fn observe_rejects_unencrypted_plaintext_http_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let body = r#"{"device_id":"dev-1","captured_at_ms":1,"width":1,"height":1,"png_base64":null,"ui_nodes":[],"is_mock":true}"#;
            let raw = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(raw.as_bytes()).await;
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let err = backend
            .latest_rgba(&dev_id)
            .await
            .expect_err("must reject unencrypted plaintext observe response");
        assert_eq!(err.error_code(), ErrorCode::PeerNotAuthorized);
        server.abort();
    }

    fn seal_test_frame(seq: u32, payload: &'static [u8]) -> Vec<u8> {
        let shared_key = [9u8; 32];
        let aad = RemotePeerBackend::mirror_frame_aad("node-local", "dev-1").into_bytes();
        let pkt = FramePacket {
            seq,
            timestamp_ms: now_ms(),
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: 32,
            height: 32,
            payload: Bytes::from_static(payload),
        };
        let seed = random_bytes_32();
        let mut nonce12 = [0u8; 12];
        nonce12.copy_from_slice(&seed[..12]);
        let ct = seal_peer_envelope(&shared_key, &nonce12, &aad, &pkt.to_ws_binary()).unwrap();
        let mut framed = Vec::with_capacity(12 + ct.len());
        framed.extend_from_slice(&nonce12);
        framed.extend_from_slice(&ct);
        framed
    }

    #[test]
    fn reconnect_backoff_schedule_is_bounded_exponential() {
        assert_eq!(
            reconnect_backoff_delay(0),
            std::time::Duration::from_millis(500)
        );
        assert_eq!(
            reconnect_backoff_delay(1),
            std::time::Duration::from_millis(1_000)
        );
        assert_eq!(
            reconnect_backoff_delay(2),
            std::time::Duration::from_millis(2_000)
        );
        assert_eq!(
            reconnect_backoff_delay(3),
            std::time::Duration::from_millis(4_000)
        );
        assert_eq!(
            reconnect_backoff_delay(4),
            std::time::Duration::from_millis(4_000)
        );
        assert_eq!(
            reconnect_backoff_delay(99),
            std::time::Duration::from_millis(4_000)
        );
    }

    #[tokio::test]
    async fn ws_mirror_reconnects_with_fresh_nonce_after_transient_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_nonces = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_nonces_srv = Arc::clone(&seen_nonces);
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);

        let server = tokio::spawn(async move {
            let init = serde_json::json!({
                "type": "init",
                "device_id": "dev-1",
                "codec": "png",
                "width": 32,
                "height": 32,
                "encrypted": true
            })
            .to_string();

            // Connection 1: send init + frame 1 + frame 2, then abruptly drop TCP
            // Connection 2: send init + frame 3 + frame 4, then hold open
            for conn_idx in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                attempts_srv.fetch_add(1, Ordering::SeqCst);
                let nonces_ref = Arc::clone(&seen_nonces_srv);
                let mut ws = tokio_tungstenite::accept_hdr_async(
                    stream,
                    move |req: &Request, resp: Response| {
                        let nonce = req
                            .headers()
                            .get("x-mgo-nonce")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        let ts: u64 = req
                            .headers()
                            .get("x-mgo-timestamp")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("0")
                            .parse()
                            .unwrap_or(0);
                        let sig = req
                            .headers()
                            .get("x-mgo-signature")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        let expected = sign_peer_request(
                            &[9u8; 32],
                            ts,
                            &nonce,
                            "GET",
                            "/ws/v2/peer/remote/mirror/dev-1",
                            b"",
                        );
                        assert_eq!(sig, expected, "reconnect must carry valid HMAC signature");
                        nonces_ref.lock().unwrap().push(nonce);
                        Ok(resp)
                    },
                )
                .await
                .unwrap();

                ws.send(WsMsg::Text(init.clone().into())).await.unwrap();
                if conn_idx == 0 {
                    ws.send(WsMsg::Binary(seal_test_frame(1, b"\x89PNG-frame-1").into()))
                        .await
                        .unwrap();
                    ws.send(WsMsg::Binary(seal_test_frame(2, b"\x89PNG-frame-2").into()))
                        .await
                        .unwrap();
                    // Abrupt TCP drop without CloseFrame
                    drop(ws);
                } else {
                    ws.send(WsMsg::Binary(seal_test_frame(3, b"\x89PNG-frame-3").into()))
                        .await
                        .unwrap();
                    ws.send(WsMsg::Binary(seal_test_frame(4, b"\x89PNG-frame-4").into()))
                        .await
                        .unwrap();
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let mut handle = backend.start_stream(&dev_id).await.unwrap();
        assert_eq!(handle.initial_config.as_ref().unwrap().seq, 1);

        let f2 = tokio::time::timeout(std::time::Duration::from_secs(2), handle.rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f2.seq, 2);

        // Next frame arrives transparently after the ~500ms AEAD reconnect on the SAME StreamHandle!
        let f3 = tokio::time::timeout(std::time::Duration::from_secs(3), handle.rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f3.seq, 3);
        assert_eq!(f3.payload.as_ref(), b"\x89PNG-frame-3");

        let f4 = tokio::time::timeout(std::time::Duration::from_secs(2), handle.rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f4.seq, 4);

        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        {
            let nonces = seen_nonces.lock().unwrap();
            assert_eq!(nonces.len(), 2);
            assert_ne!(
                nonces[0], nonces[1],
                "each reconnect MUST generate a fresh X-Mgo-Nonce"
            );
        }

        backend.stop_stream(&dev_id).await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn ws_mirror_stops_with_zero_retries_on_401_and_downgrade_on_reconnect() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Case A: Reconnect receives HTTP 401 Unauthorized -> MUST stop immediately with 0 further retries
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);
        let server = tokio::spawn(async move {
            let init = serde_json::json!({
                "type": "init", "device_id": "dev-1", "codec": "png",
                "width": 32, "height": 32, "encrypted": true
            })
            .to_string();
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let n = attempts_srv.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let _ = ws.send(WsMsg::Text(init.clone().into())).await;
                    let _ = ws
                        .send(WsMsg::Binary(seal_test_frame(1, b"\x89PNG-init").into()))
                        .await;
                    // Abrupt drop to trigger reconnect
                    drop(ws);
                } else {
                    // Reject reconnect with HTTP 401
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let body = r#"{"code":"PEER_NOT_AUTHORIZED","error":"PairedUnauth"}"#;
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            }
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let mut handle = backend.start_stream(&dev_id).await.unwrap();
        let closed = tokio::time::timeout(std::time::Duration::from_secs(2), handle.rx.recv())
            .await
            .expect("stream must close after HTTP 401");
        assert!(matches!(closed, Err(broadcast::error::RecvError::Closed)));
        // Wait past the 1s second backoff window to prove ZERO further retries occurred
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "HTTP 401 must terminate immediately without further retries"
        );
        server.abort();

        // Case B: Reconnect receives MITM `encrypted: false` downgrade -> MUST stop immediately with 0 further retries
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let attempts2 = Arc::new(AtomicUsize::new(0));
        let attempts2_srv = Arc::clone(&attempts2);
        let server2 = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener2.accept().await else {
                    break;
                };
                let n = attempts2_srv.fetch_add(1, Ordering::SeqCst) + 1;
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let init = serde_json::json!({
                    "type": "init", "device_id": "dev-1", "codec": "png",
                    "width": 32, "height": 32, "encrypted": n == 1
                })
                .to_string();
                let _ = ws.send(WsMsg::Text(init.into())).await;
                if n == 1 {
                    let _ = ws
                        .send(WsMsg::Binary(seal_test_frame(1, b"\x89PNG-init").into()))
                        .await;
                    drop(ws);
                }
            }
        });

        let (backend2, dev_id2) = test_peer_backend(format!("http://{addr2}"));
        let mut handle2 = backend2.start_stream(&dev_id2).await.unwrap();
        let closed2 = tokio::time::timeout(std::time::Duration::from_secs(2), handle2.rx.recv())
            .await
            .expect("stream must close on encrypted:false downgrade");
        assert!(matches!(closed2, Err(broadcast::error::RecvError::Closed)));
        tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
        assert_eq!(
            attempts2.load(Ordering::SeqCst),
            2,
            "encrypted:false MITM downgrade must terminate immediately with zero further retries"
        );
        server2.abort();
    }

    #[tokio::test]
    async fn ws_mirror_cancels_backoff_immediately_on_receiver_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);
        let server = tokio::spawn(async move {
            let init = serde_json::json!({
                "type": "init", "device_id": "dev-1", "codec": "png",
                "width": 32, "height": 32, "encrypted": true
            })
            .to_string();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                attempts_srv.fetch_add(1, Ordering::SeqCst);
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = ws.send(WsMsg::Text(init.clone().into())).await;
                let _ = ws
                    .send(WsMsg::Binary(seal_test_frame(1, b"\x89PNG-init").into()))
                    .await;
                // Drop immediately so client enters the 500ms backoff sleep
                drop(ws);
            }
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let handle = backend.start_stream(&dev_id).await.unwrap();
        // Drop receiver right as client enters 500ms backoff sleep
        drop(handle);

        // Wait past the 500ms backoff window; task should have cancelled itself cleanly with 0 reconnects
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "dropping StreamHandle during backoff must cancel reconnect without extra attempts"
        );
        assert!(
            backend.active_streams.lock().await.is_empty(),
            "background reconnect task must clean up active_streams entry without leaking"
        );
        server.abort();
    }

    #[tokio::test]
    async fn ws_mirror_stops_with_zero_retries_on_midstream_aead_tamper() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_srv = Arc::clone(&attempts);
        let server = tokio::spawn(async move {
            let init = serde_json::json!({
                "type": "init", "device_id": "dev-1", "codec": "png",
                "width": 32, "height": 32, "encrypted": true
            })
            .to_string();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                attempts_srv.fetch_add(1, Ordering::SeqCst);
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = ws.send(WsMsg::Text(init.clone().into())).await;
                let _ = ws
                    .send(WsMsg::Binary(seal_test_frame(1, b"\x89PNG-init").into()))
                    .await;
                // Corrupt ciphertext byte on frame 2 -> AEAD authentication failure
                let mut tampered = seal_test_frame(2, b"\x89PNG-tampered");
                let last = tampered.len() - 1;
                tampered[last] ^= 0xff;
                let _ = ws.send(WsMsg::Binary(tampered.into())).await;
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });

        let (backend, dev_id) = test_peer_backend(format!("http://{addr}"));
        let mut handle = backend.start_stream(&dev_id).await.unwrap();
        let closed = tokio::time::timeout(std::time::Duration::from_secs(1), handle.rx.recv())
            .await
            .expect("tampered AEAD frame must close stream immediately");
        assert!(matches!(closed, Err(broadcast::error::RecvError::Closed)));
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "AEAD auth failure must terminate immediately with ZERO retries"
        );
        server.abort();
    }

    async fn spawn_raw_http_once(raw_response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(&raw_response).await;
            let _ = stream.shutdown().await;
        });
        (format!("http://{addr}"), handle)
    }

    fn build_aead_http_response(status_line: &str, json_body: &serde_json::Value) -> Vec<u8> {
        let shared_key = [9u8; 32];
        let seed = random_bytes_32();
        let mut nonce12 = [0u8; 12];
        nonce12.copy_from_slice(&seed[..12]);
        let plain = serde_json::to_vec(json_body).unwrap();
        let ct = seal_peer_envelope(&shared_key, &nonce12, PEER_ACTION_RESP_AAD, &plain).unwrap();
        let header = format!(
            "HTTP/1.1 {status_line}\r\n\
             Content-Type: application/octet-stream\r\n\
             X-Mgo-Encrypted: chacha20poly1305\r\n\
             X-Mgo-Aead-Nonce: {}\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            hex_encode(&nonce12),
            ct.len()
        );
        let mut raw = header.into_bytes();
        raw.extend_from_slice(&ct);
        raw
    }

    #[tokio::test]
    async fn oversized_error_body_is_rejected_without_unbounded_read() {
        // Case A: Content-Length > 16 KiB on non-action endpoint (`latest_rgba`)
        let pad = "x".repeat(MAX_ERROR_BODY_BYTES + 4096);
        let big_json = format!(r#"{{"code":"PEER_REVOKED","error":"{pad}"}}"#);
        let raw_cl = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{big_json}",
            big_json.len()
        )
        .into_bytes();
        let (url_a, srv_a) = spawn_raw_http_once(raw_cl).await;
        let (backend_a, dev_a) = test_peer_backend(url_a);
        let err_a = backend_a
            .latest_rgba(&dev_a)
            .await
            .expect_err("oversized Content-Length error body must fail closed");
        assert!(
            matches!(err_a, BackendError::Unavailable(_)),
            "expected Unavailable for oversized error body, got {err_a:?}"
        );
        srv_a.abort();

        // Case B: Streaming chunked body > 16 KiB (NO Content-Length header) on action endpoint
        let chunk_data = "A".repeat(4096);
        let mut chunked_raw = String::from(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        );
        for _ in 0..8 {
            chunked_raw.push_str(&format!("{:x}\r\n{chunk_data}\r\n", chunk_data.len()));
        }
        chunked_raw.push_str("0\r\n\r\n");
        let (url_b, srv_b) = spawn_raw_http_once(chunked_raw.into_bytes()).await;
        let (backend_b, dev_b) = test_peer_backend(url_b);
        let err_b = backend_b
            .execute_action_with_approval(&dev_b, &Action::Tap { x: 1, y: 1 }, None, None, false)
            .await
            .expect_err("oversized chunked error body must fail closed");
        assert!(
            matches!(err_b, BackendError::Unavailable(_)),
            "expected Unavailable for oversized chunked error body, got {err_b:?}"
        );
        srv_b.abort();
    }

    #[tokio::test]
    async fn spoofed_controller_local_and_non_action_error_codes_are_not_propagated() {
        // Controller-local lease/fence codes MUST NEVER propagate from remote action RPCs
        // (whether plaintext HTTP error, AEAD HTTP error, or HTTP 200 AEAD NotSent).
        for spoofed_code in ["STALE_FENCE", "LEASE_REQUIRED", "OPERATION_IN_FLIGHT"] {
            // 1. Plaintext HTTP 409/403 error on action RPC
            let body = format!(r#"{{"code":"{spoofed_code}","error":"spoofed"}}"#);
            let raw = format!(
                "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes();
            let (url, srv) = spawn_raw_http_once(raw).await;
            let (backend, dev_id) = test_peer_backend(url);
            let err = backend
                .execute_action_with_approval(
                    &dev_id,
                    &Action::Tap { x: 5, y: 5 },
                    None,
                    None,
                    false,
                )
                .await
                .expect_err("spoofed controller-local error must fail closed");
            assert!(
                matches!(err, BackendError::Unavailable(_)),
                "plaintext {spoofed_code} must map to Unavailable, got {err:?}"
            );
            srv.abort();

            // 2. AEAD-encrypted HTTP 409 error on action RPC
            let aead_raw = build_aead_http_response(
                "409 Conflict",
                &serde_json::json!({ "code": spoofed_code, "error": "spoofed_aead" }),
            );
            let (url2, srv2) = spawn_raw_http_once(aead_raw).await;
            let (backend2, dev_id2) = test_peer_backend(url2);
            let err2 = backend2
                .execute_action_with_approval(
                    &dev_id2,
                    &Action::Tap { x: 5, y: 5 },
                    None,
                    None,
                    false,
                )
                .await
                .expect_err("AEAD spoofed controller-local error must fail closed");
            assert!(
                matches!(err2, BackendError::Unavailable(_)),
                "AEAD {spoofed_code} must map to Unavailable, got {err2:?}"
            );
            srv2.abort();

            // 3. HTTP 200 AEAD ActionOutcome::NotSent with spoofed code
            let ok_notsent = build_aead_http_response(
                "200 OK",
                &serde_json::json!({
                    "outcome": {
                        "status": "not_sent",
                        "code": spoofed_code,
                        "reason": "spoofed_200_notsent"
                    }
                }),
            );
            let (url3, srv3) = spawn_raw_http_once(ok_notsent).await;
            let (backend3, dev_id3) = test_peer_backend(url3);
            let err3 = backend3
                .execute_action_with_approval(
                    &dev_id3,
                    &Action::Tap { x: 5, y: 5 },
                    None,
                    None,
                    false,
                )
                .await
                .expect_err("HTTP 200 NotSent with spoofed code must fail closed");
            assert!(
                matches!(err3, BackendError::Unavailable(_)),
                "HTTP 200 NotSent {spoofed_code} must map to Unavailable, got {err3:?}"
            );
            srv3.abort();
        }

        // Non-action endpoints (`latest_rgba`, `fetch_remote_audit`) MUST NEVER propagate
        // `APPROVAL_REQUIRED`, `STALE_FENCE`, `LEASE_REQUIRED`, or `OPERATION_IN_FLIGHT`.
        for disallowed in [
            "APPROVAL_REQUIRED",
            "STALE_FENCE",
            "LEASE_REQUIRED",
            "OPERATION_IN_FLIGHT",
        ] {
            let body = format!(r#"{{"code":"{disallowed}","error":"spoofed_non_action"}}"#);
            let raw = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes();
            let (url, srv) = spawn_raw_http_once(raw.clone()).await;
            let (backend, dev_id) = test_peer_backend(url);
            let obs_err = backend
                .latest_rgba(&dev_id)
                .await
                .expect_err("non-action observe must reject disallowed error code");
            assert!(
                matches!(obs_err, BackendError::Unavailable(_)),
                "observe {disallowed} must map to Unavailable, got {obs_err:?}"
            );
            srv.abort();

            let (url2, srv2) = spawn_raw_http_once(raw).await;
            let (backend2, _) = test_peer_backend(url2);
            let audit_err = backend2
                .fetch_remote_audit("peer-test", Some(5))
                .await
                .expect_err("non-action audit must reject disallowed error code");
            assert!(
                matches!(audit_err, BackendError::Unavailable(_)),
                "audit {disallowed} must map to Unavailable, got {audit_err:?}"
            );
            srv2.abort();
        }
    }

    #[tokio::test]
    async fn plaintext_tampered_and_mismatched_approval_required_are_rejected_fail_closed() {
        let action = Action::LaunchApp {
            app_id: "com.android.settings".into(),
        };
        let valid_approval_id = Uuid::new_v4();
        let valid_info = ApprovalRequiredInfo {
            approval_id: valid_approval_id,
            target_node_id: Some("peer-test".into()),
            target_device_id: "dev-1".into(),
            action_kind: action.kind_name().into(),
            payload_digest: action.payload_sha256(),
            expires_at_ms: now_ms() + 60_000,
        };
        let valid_payload = serde_json::json!({
            "code": "APPROVAL_REQUIRED",
            "error": "high-risk action requires daemon-signed human approval",
            "approval_id": valid_approval_id,
            "approval": valid_info,
        });

        // 1. Plaintext (unencrypted) 403 APPROVAL_REQUIRED -> MUST fail closed as Unavailable
        let plain_str = valid_payload.to_string();
        let plain_raw = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{plain_str}",
            plain_str.len()
        )
        .into_bytes();
        let (url1, srv1) = spawn_raw_http_once(plain_raw).await;
        let (backend1, dev1) = test_peer_backend(url1);
        let err1 = backend1
            .execute_action_with_approval(&dev1, &action, None, None, false)
            .await
            .expect_err("plaintext 403 APPROVAL_REQUIRED must fail closed");
        assert!(
            matches!(err1, BackendError::Unavailable(_)),
            "plaintext 403 APPROVAL_REQUIRED must map to Unavailable, got {err1:?}"
        );
        srv1.abort();

        // 2. Tampered AEAD 403 ciphertext -> MUST fail closed as Unavailable
        let mut tampered_raw = build_aead_http_response("403 Forbidden", &valid_payload);
        let last = tampered_raw.len() - 1;
        tampered_raw[last] ^= 0xff;
        let (url2, srv2) = spawn_raw_http_once(tampered_raw).await;
        let (backend2, dev2) = test_peer_backend(url2);
        let err2 = backend2
            .execute_action_with_approval(&dev2, &action, None, None, false)
            .await
            .expect_err("tampered AEAD 403 APPROVAL_REQUIRED must fail closed");
        assert!(
            matches!(err2, BackendError::Unavailable(_)),
            "tampered AEAD 403 must map to Unavailable, got {err2:?}"
        );
        srv2.abort();

        // 3. Mismatched ApprovalRequiredInfo bindings (target_node_id, target_device_id,
        //    action_kind, payload_digest, and unbound approval_id) -> ALL fail closed!
        let mismatched_cases = vec![
            (
                "wrong_target_node_id",
                serde_json::json!({
                    "code": "APPROVAL_REQUIRED",
                    "error": "approval required",
                    "approval_id": valid_approval_id,
                    "approval": {
                        "approval_id": valid_approval_id,
                        "target_node_id": "evil-other-peer",
                        "target_device_id": "dev-1",
                        "action_kind": action.kind_name(),
                        "payload_digest": action.payload_sha256(),
                        "expires_at_ms": now_ms() + 60_000,
                    }
                }),
            ),
            (
                "wrong_target_device_id",
                serde_json::json!({
                    "code": "APPROVAL_REQUIRED",
                    "error": "approval required",
                    "approval_id": valid_approval_id,
                    "approval": {
                        "approval_id": valid_approval_id,
                        "target_node_id": "peer-test",
                        "target_device_id": "dev-other",
                        "action_kind": action.kind_name(),
                        "payload_digest": action.payload_sha256(),
                        "expires_at_ms": now_ms() + 60_000,
                    }
                }),
            ),
            (
                "wrong_action_kind",
                serde_json::json!({
                    "code": "APPROVAL_REQUIRED",
                    "error": "approval required",
                    "approval_id": valid_approval_id,
                    "approval": {
                        "approval_id": valid_approval_id,
                        "target_node_id": "peer-test",
                        "target_device_id": "dev-1",
                        "action_kind": "tap",
                        "payload_digest": action.payload_sha256(),
                        "expires_at_ms": now_ms() + 60_000,
                    }
                }),
            ),
            (
                "wrong_payload_digest",
                serde_json::json!({
                    "code": "APPROVAL_REQUIRED",
                    "error": "approval required",
                    "approval_id": valid_approval_id,
                    "approval": {
                        "approval_id": valid_approval_id,
                        "target_node_id": "peer-test",
                        "target_device_id": "dev-1",
                        "action_kind": action.kind_name(),
                        "payload_digest": "0".repeat(64),
                        "expires_at_ms": now_ms() + 60_000,
                    }
                }),
            ),
            (
                "unbound_approval_id_without_info",
                serde_json::json!({
                    "code": "APPROVAL_REQUIRED",
                    "error": "approval required",
                    "approval_id": valid_approval_id,
                }),
            ),
        ];

        for (label, bad_payload) in mismatched_cases {
            let aead_raw = build_aead_http_response("403 Forbidden", &bad_payload);
            let (url, srv) = spawn_raw_http_once(aead_raw).await;
            let (backend, dev_id) = test_peer_backend(url);
            let err = backend
                .execute_action_with_approval(&dev_id, &action, None, None, false)
                .await
                .expect_err("mismatched ApprovalRequiredInfo must fail closed");
            assert!(
                matches!(err, BackendError::Unavailable(_)),
                "{label} must fail closed as Unavailable, got {err:?}"
            );
            srv.abort();
        }

        // 4. Genuine AEAD-encrypted 403 APPROVAL_REQUIRED with exact binding -> ACCEPTED!
        let good_raw = build_aead_http_response("403 Forbidden", &valid_payload);
        let (url_ok, srv_ok) = spawn_raw_http_once(good_raw).await;
        let (backend_ok, dev_ok) = test_peer_backend(url_ok);
        let err_ok = backend_ok
            .execute_action_with_approval(&dev_ok, &action, None, None, false)
            .await
            .expect_err("valid AEAD 403 returns ApprovalRequired error");
        match err_ok {
            BackendError::ApprovalRequired { approval, .. } => {
                let info = approval.expect("bound ApprovalRequiredInfo preserved");
                assert_eq!(info.approval_id, valid_approval_id);
                assert_eq!(info.target_node_id.as_deref(), Some("peer-test"));
                assert_eq!(info.target_device_id, "dev-1");
            }
            other => panic!("expected BackendError::ApprovalRequired, got {other:?}"),
        }
        srv_ok.abort();
    }
}
