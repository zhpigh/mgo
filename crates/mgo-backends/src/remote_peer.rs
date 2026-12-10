use async_trait::async_trait;
use base64::Engine as _;
use mgo_core::{
    Action, ActionExecResult, ActionOutcome, BackendError, ControlBackend, DeviceDescriptor,
    ErrorCode, HumanInputEvent, LatencyStats, ObserveSnapshot, PeerRecord, PeerRegistry,
    PeerTrustState, RgbaFrame, StreamHandle, TargetKind, UiNode, decode_png_to_rgba, now_ms,
    sign_peer_request,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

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

/// Direction D & all 36 cross-device pairs:
/// Connects to any paired remote `mgo-daemon` over the HMAC-SHA256 authenticated peer channel
/// and exposes remote node devices through the exact same `ControlBackend` trait.
/// Remote human preemption and revocation still take effect immediately on the remote daemon.
pub struct RemotePeerBackend {
    local_node_id: String,
    peers: Arc<PeerRegistry>,
    http: reqwest::Client,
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
        }
    }

    pub fn format_remote_id(peer_id: &str, remote_device_id: &str) -> String {
        format!("remote:{peer_id}:{remote_device_id}")
    }

    pub fn parse_remote_id(device_id: &str) -> Option<(&str, &str)> {
        let rest = device_id.strip_prefix("remote:")?;
        rest.split_once(':')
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

    async fn signed_post_raw(
        &self,
        peer: &PeerRecord,
        path: &str,
        body_bytes: Vec<u8>,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let ts = now_ms();
        let nonce = Uuid::new_v4().simple().to_string();
        let sig = sign_peer_request(&peer.shared_key, ts, &nonce, "POST", path, &body_bytes);
        let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
        self.http
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Mgo-Peer-Id", &self.local_node_id)
            .header("X-Mgo-Timestamp", ts.to_string())
            .header("X-Mgo-Nonce", nonce)
            .header("X-Mgo-Signature", sig)
            .body(body_bytes)
            .send()
            .await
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
                out.push(dev);
            }
        }
        out
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let (peer, remote_device_id) = self.resolve_peer(device_id)?;
        let frame = self.latest_rgba(device_id).await?;
        let png_bytes = mgo_core::encode_rgba_to_png(&frame).map_err(BackendError::Internal)?;
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        let initial = mgo_core::FramePacket {
            seq: 1,
            timestamp_ms: now_ms(),
            codec: mgo_core::VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: frame.width,
            height: frame.height,
            payload: bytes::Bytes::from(png_bytes),
        };
        let _ = tx.send(initial.clone());
        let _ = (peer, remote_device_id);
        Ok(StreamHandle {
            rx,
            width: frame.width,
            height: frame.height,
            codec: mgo_core::VideoCodecKind::Png,
            initial_config: Some(initial),
        })
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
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
            .signed_post_raw(&peer, "/api/v2/peer/remote/action", body)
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
