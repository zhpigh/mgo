//! UI-agnostic desktop mirror carrier for the daemon's same-session phone lane.
//!
//! This crate owns only the client-side carrier. The daemon remains authoritative for
//! device, session, claim, claim epoch, fence epoch, human grant, frame sequence,
//! credit generation and transform generation. Frame bytes are held in memory until
//! the returned [`MirrorFrame`] is dropped. No UI toolkit, host pointer API, file
//! writer or audit sink is present here.
//!
//! [`NativeMirrorSurface`] is the optional macOS AppKit presentation layer. It
//! adds no authority of its own: it renders carrier frames in memory and turns
//! window-local human gestures into frame-bound carrier inputs.

mod native_surface;

pub use native_surface::{
    NativeMirrorSurface, NativeSurfaceError, SurfaceInputResult, SurfaceLifecycle,
};

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

/// The daemon's HTTP host bounds ordinary JSON requests at 64 KiB. Responses
/// may contain one bounded base64 frame, so the carrier applies its own larger
/// but finite response bound and never streams bytes to disk.
const MAX_RPC_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
static NEXT_CARRIER_ID: AtomicU64 = AtomicU64::new(1);

/// Ordinary request budget: frames and input stay short so a stuck daemon
/// fails fast.
const DEFAULT_RPC_TIMEOUT_SECS: u64 = 5;

/// Budget for a request that waits for a human to be present.
///
/// Invariant: **the client budget must be larger than the daemon's presence
/// wait budget.** The daemon asks the operating system for one biometric
/// confirmation and waits up to 8 s for it
/// (`crates/mgo-daemon/src/launch_presence.m`), and the takeover request-scoped
/// presence window is 12 s (`crates/mgo-daemon/src/launch_mac.rs`,
/// `TAKEOVER_PRESENCE_WINDOW`). A client that gives up sooner can time out
/// while the daemon is still legitimately waiting for the human, which would
/// make an accepted human gesture look like "nothing happened" while the
/// daemon had already issued the grant. This budget therefore exceeds the
/// 12 s window with margin.
const TAKEOVER_RPC_TIMEOUT_SECS: u64 = 15;

/// The takeover budget must never be shorter than the daemon's own takeover
/// presence window plus margin, and it must stay larger than the ordinary
/// request budget.
const _: () = assert!(
    TAKEOVER_RPC_TIMEOUT_SECS >= 15 && TAKEOVER_RPC_TIMEOUT_SECS > DEFAULT_RPC_TIMEOUT_SECS,
    "the client takeover budget must exceed the daemon's 12 s takeover presence window"
);

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(DEFAULT_RPC_TIMEOUT_SECS);
const TAKEOVER_RPC_TIMEOUT: Duration = Duration::from_secs(TAKEOVER_RPC_TIMEOUT_SECS);

use mgo_core::phase1::{
    identity::{
        ClaimEpoch, ClaimId, DeviceId, FenceEpoch, GrantId, IdempotencyKey,
        OperationId as CoreOperationId, SessionId, StreamId, SubscriptionId,
    },
    observation::{
        FrameDeliveryToken, FrameMetadata, FrameSubscriptionKey, validate_frame_metadata,
    },
    result::OperationResult,
};
use serde_json::{Value, json};
use thiserror::Error;

/// The narrow transport seam used by a UI, test harness or desktop host.
///
/// An implementation may send each value to the daemon's existing `/api/rpc`
/// endpoint. It must return the decoded JSON response and must not create a
/// second claim, fence or grant authority.
pub trait MirrorRpc {
    fn call(&mut self, request: Value) -> Result<Value, String>;

    /// Send one request with a caller-chosen transport budget.
    ///
    /// The default implementation delegates to [`MirrorRpc::call`], which keeps
    /// the ordinary short timeout. An operation that waits for a human to be
    /// present must use this seam with a budget larger than the daemon's own
    /// presence wait, or the client can time out while the daemon is still
    /// legitimately waiting for the human.
    fn call_with_timeout(&mut self, request: Value, _timeout: Duration) -> Result<Value, String> {
        self.call(request)
    }
}

/// Minimal loopback HTTP transport for the daemon-owned `/api/rpc` endpoint.
///
/// It is intentionally a transport only. It does not inspect or mint any
/// authority field, and it never writes a frame response to disk.
#[derive(Debug, Clone, Copy)]
pub struct LoopbackRpc {
    address: SocketAddr,
}

impl LoopbackRpc {
    pub fn new(address: SocketAddr) -> Self {
        Self { address }
    }

    pub fn address(self) -> SocketAddr {
        self.address
    }
}

impl MirrorRpc for LoopbackRpc {
    fn call(&mut self, request: Value) -> Result<Value, String> {
        self.send(request, DEFAULT_RPC_TIMEOUT)
    }

    fn call_with_timeout(&mut self, request: Value, timeout: Duration) -> Result<Value, String> {
        self.send(request, timeout)
    }
}

impl LoopbackRpc {
    /// Perform one request with an explicit per-call transport budget.
    ///
    /// The budget covers connect, write and read. Ordinary requests use
    /// [`DEFAULT_RPC_TIMEOUT`]; only a request that waits for a human to be
    /// present may use a larger one.
    fn send(&self, request: Value, timeout: Duration) -> Result<Value, String> {
        let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
        let mut stream = TcpStream::connect_timeout(&self.address, timeout)
            .map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| error.to_string())?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|error| error.to_string())?;
        let host = format!("localhost:{}", self.address.port());
        write!(
            stream,
            "POST /api/rpc HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .map_err(|error| error.to_string())?;
        stream
            .write_all(&body)
            .and_then(|_| stream.shutdown(std::net::Shutdown::Write))
            .map_err(|error| error.to_string())?;
        let mut response = Vec::new();
        stream
            .take((MAX_RPC_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .map_err(|error| error.to_string())?;
        if response.len() > MAX_RPC_RESPONSE_BYTES {
            return Err("rpc response exceeds in-memory bound".into());
        }
        let (headers, payload) = response.split_once_bytes(b"\r\n\r\n").ok_or_else(|| {
            format!(
                "malformed HTTP response: {} bytes, head {:?}",
                response.len(),
                String::from_utf8_lossy(&response[..response.len().min(160)])
            )
        })?;
        let status = headers
            .split(|byte| *byte == b'\n')
            .next()
            .and_then(|line| line.split(|byte| *byte == b' ').nth(1))
            .and_then(|value| std::str::from_utf8(value).ok())
            .and_then(|value| value.trim().parse::<u16>().ok())
            .ok_or_else(|| "malformed HTTP status".to_owned())?;
        let value: Value = serde_json::from_slice(payload).map_err(|error| error.to_string())?;
        if !(200..300).contains(&status) {
            return Ok(value);
        }
        Ok(value)
    }
}

trait SplitOnceBytes {
    fn split_once_bytes(&self, separator: &[u8]) -> Option<(&[u8], &[u8])>;
}

impl SplitOnceBytes for [u8] {
    fn split_once_bytes(&self, separator: &[u8]) -> Option<(&[u8], &[u8])> {
        self.windows(separator.len())
            .position(|window| window == separator)
            .map(|index| (&self[..index], &self[index + separator.len()..]))
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MirrorError {
    #[error("mirror transport failed: {0}")]
    Transport(String),
    #[error("daemon refused mirror request: {0}")]
    Remote(String),
    #[error("daemon returned an invalid mirror response")]
    InvalidResponse,
    #[error("the requested device or session is stale")]
    StaleSession,
    #[error("no daemon-issued human grant is bound to this mirror")]
    HumanActionNotAuthorized,
    #[error("the frame is stale or has already been superseded")]
    StaleFrame,
    #[error("the frame belongs to another mirror carrier")]
    ForeignFrame,
    #[error("the mirror carrier was revoked and no longer reaches the daemon")]
    Revoked,
}

/// Server-issued binding projection returned by `bridge_open`.
///
/// These values are copied into later requests exactly as returned. The carrier
/// cannot mint or advance them, and the daemon rechecks them against its live
/// `SessionRuntime` on every route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorBinding {
    pub bridge_token: String,
    pub device_id: DeviceId,
    pub session_id: SessionId,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub grant_id: Option<GrantId>,
    pub operation_id: CoreOperationId,
    pub idempotency_key: IdempotencyKey,
    pub stream_id: StreamId,
    pub subscription_id: SubscriptionId,
}

/// A device-domain input accepted by the existing `frame_input` route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorInput {
    Tap { x: u32, y: u32 },
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
}

/// One in-memory frame delivered by `frame_next`.
///
/// The `Arc` makes a clone of one frame safe to hand to a renderer while the
/// carrier still retains its generation identity. A frame from another carrier,
/// or an older frame after the next delivery, cannot be submitted.
#[derive(Debug, Clone)]
pub struct MirrorFrame {
    snapshot: Arc<FrameSnapshot>,
}

#[derive(Debug)]
struct FrameSnapshot {
    carrier_id: u64,
    key: FrameSubscriptionKey,
    token: FrameDeliveryToken,
    metadata: FrameMetadata,
    pixels: Vec<u8>,
}

impl MirrorFrame {
    pub fn key(&self) -> &FrameSubscriptionKey {
        &self.snapshot.key
    }

    pub fn token(&self) -> &FrameDeliveryToken {
        &self.snapshot.token
    }

    pub fn metadata(&self) -> &FrameMetadata {
        &self.snapshot.metadata
    }

    /// Return pixels without transferring ownership to a persistent store.
    pub fn pixels(&self) -> &[u8] {
        &self.snapshot.pixels
    }
}

/// A same-session mirror and human-input carrier.
///
/// `MirrorCarrier` is deliberately UI agnostic. It exposes a frame to any
/// presentation layer and accepts an explicit frame handle when that layer
/// requests a device input. The carrier only rejects locally provable stale,
/// foreign or grantless requests before forwarding to the daemon authority.
pub struct MirrorCarrier<R> {
    rpc: R,
    carrier_id: u64,
    binding: MirrorBinding,
    latest: Option<Arc<FrameSnapshot>>,
    revoked: bool,
}

impl<R> MirrorCarrier<R> {
    /// Terminally stop this carrier: drop the retained frame and refuse every
    /// later frame, refresh or input request locally, without a transport call.
    ///
    /// Revocation is a local stop only. It does not mint, release or advance
    /// any daemon claim, fence or grant; the daemon stays authoritative.
    pub fn revoke(&mut self) {
        self.latest = None;
        self.revoked = true;
    }

    pub fn is_revoked(&self) -> bool {
        self.revoked
    }
}

impl<R: MirrorRpc> MirrorCarrier<R> {
    /// Open a binding for the exact selected device and session.
    pub fn open(
        mut rpc: R,
        device_id: DeviceId,
        session_id: SessionId,
    ) -> Result<Self, MirrorError> {
        let response = rpc
            .call(json!({
                "op": "bridge_open",
                "request": {
                    "device_id": device_id,
                    "session_id": session_id,
                }
            }))
            .map_err(MirrorError::Transport)?;
        let binding = parse_binding(response)?;
        if binding.device_id != device_id || binding.session_id != session_id {
            return Err(MirrorError::StaleSession);
        }
        Ok(Self {
            rpc,
            carrier_id: NEXT_CARRIER_ID.fetch_add(1, Ordering::Relaxed),
            binding,
            latest: None,
            revoked: false,
        })
    }

    /// Refresh the server-issued binding after a grant or fence transition.
    ///
    /// A refreshed binding invalidates any previously retained frame.
    /// Ask the daemon to perform a human takeover, then refresh the
    /// server-issued binding carrying the new fence and grant.
    /// Ask the daemon to perform a human takeover, then refresh the
    /// server-issued binding to carry the new fence and grant.
    ///
    /// This is the one request that waits for a human to be present, so it
    /// uses [`TAKEOVER_RPC_TIMEOUT`] rather than the ordinary short budget.
    /// The client budget must stay larger than the daemon's presence wait, or
    /// a human who answers inside the daemon's window would still see the
    /// request fail on the client side.
    pub fn request_takeover(&mut self) -> Result<(), MirrorError> {
        self.ensure_live()?;
        let binding = &self.binding;
        let response = self
            .rpc
            .call_with_timeout(
                json!({
                    "op": "human_takeover",
                    "request": {
                        "device_id": binding.device_id,
                        "session_id": binding.session_id,
                    }
                }),
                TAKEOVER_RPC_TIMEOUT,
            )
            .map_err(MirrorError::Transport)?;
        let body = unwrap_response(response)?;
        if body.get("takeover").and_then(Value::as_str) != Some("accepted") {
            return Err(MirrorError::InvalidResponse);
        }
        self.refresh_binding()
    }

    pub fn refresh_binding(&mut self) -> Result<(), MirrorError> {
        self.ensure_live()?;
        let response = self
            .rpc
            .call(json!({
                "op": "bridge_open",
                "request": {
                    "device_id": self.binding.device_id,
                    "session_id": self.binding.session_id,
                }
            }))
            .map_err(MirrorError::Transport)?;
        let binding = parse_binding(response)?;
        if binding.device_id != self.binding.device_id
            || binding.session_id != self.binding.session_id
        {
            return Err(MirrorError::StaleSession);
        }
        self.binding = binding;
        self.latest = None;
        Ok(())
    }

    pub fn binding(&self) -> &MirrorBinding {
        &self.binding
    }

    fn ensure_live(&self) -> Result<(), MirrorError> {
        if self.revoked {
            Err(MirrorError::Revoked)
        } else {
            Ok(())
        }
    }

    /// Fetch one frame from the daemon's same-session `frame_next` route.
    pub fn next_frame(&mut self) -> Result<MirrorFrame, MirrorError> {
        self.ensure_live()?;
        let binding = &self.binding;
        let response = self
            .rpc
            .call(json!({
                "op": "frame_next",
                "bridge_token": binding.bridge_token,
                "binding": binding_json(binding),
                "request": {
                    "device_id": binding.device_id,
                    "session_id": binding.session_id,
                    "stream_id": binding.stream_id,
                    "subscription_id": binding.subscription_id,
                }
            }))
            .map_err(MirrorError::Transport)?;
        let snapshot = Arc::new(parse_frame(response, binding, self.carrier_id)?);
        self.latest = Some(snapshot.clone());
        Ok(MirrorFrame { snapshot })
    }

    /// Submit input against the exact frame the caller received.
    ///
    /// No request reaches the daemon when the carrier has no server-issued
    /// human grant, or when the supplied frame is stale or foreign. The daemon
    /// still repeats all checks through its existing `SessionRuntime` path.
    pub fn submit_input(
        &mut self,
        frame: &MirrorFrame,
        input: MirrorInput,
    ) -> Result<OperationResult, MirrorError> {
        self.ensure_live()?;
        let Some(grant_id) = self.binding.grant_id.as_ref() else {
            return Err(MirrorError::HumanActionNotAuthorized);
        };
        let Some(latest) = self.latest.as_ref() else {
            return Err(MirrorError::StaleFrame);
        };
        if !Arc::ptr_eq(latest, &frame.snapshot) {
            if latest.carrier_id != frame.snapshot.carrier_id {
                return Err(MirrorError::ForeignFrame);
            }
            return Err(MirrorError::StaleFrame);
        }
        let binding = &self.binding;
        let request = json!({
            "device_id": binding.device_id,
            "session_id": binding.session_id,
            "stream_id": frame.snapshot.key.stream_id,
            "subscription_id": frame.snapshot.key.subscription_id,
            "frame_sequence": frame.snapshot.token.sequence,
            "credit_generation": frame.snapshot.token.credit_generation,
            "transform_generation": frame.snapshot.metadata.display_transform.generation.get(),
            "operation_id": binding.operation_id,
            "idempotency_key": binding.idempotency_key,
            "action": input_json(input),
            "grant_id": grant_id,
        });
        let response = self
            .rpc
            .call(json!({
                "op": "frame_input",
                "bridge_token": binding.bridge_token,
                "binding": binding_json(binding),
                "request": request,
            }))
            .map_err(MirrorError::Transport)?;
        parse_input_result(response)
    }
}

fn binding_json(binding: &MirrorBinding) -> Value {
    json!({
        "device_id": binding.device_id,
        "session_id": binding.session_id,
        "claim_id": binding.claim_id,
        "claim_epoch": binding.claim_epoch.get(),
        "fence_epoch": binding.fence_epoch.get(),
        "grant_id": binding.grant_id,
        "operation_id": binding.operation_id,
        "idempotency_key": binding.idempotency_key,
        "stream_id": binding.stream_id,
        "subscription_id": binding.subscription_id,
    })
}

fn input_json(input: MirrorInput) -> Value {
    match input {
        MirrorInput::Tap { x, y } => json!({"action": "tap", "params": {"x": x, "y": y}}),
        MirrorInput::Swipe { x1, y1, x2, y2 } => json!({
            "action": "swipe",
            "params": {"x1": x1, "y1": y1, "x2": x2, "y2": y2}
        }),
    }
}

fn parse_binding(response: Value) -> Result<MirrorBinding, MirrorError> {
    let body = unwrap_response(response)?;
    let object = body
        .get("phone_bridge")
        .and_then(Value::as_object)
        .ok_or(MirrorError::InvalidResponse)?;
    Ok(MirrorBinding {
        bridge_token: required_string(object, "bridge_token")?,
        device_id: required_id(object, "device_id")?,
        session_id: required_id(object, "session_id")?,
        claim_id: required_id(object, "claim_id")?,
        claim_epoch: ClaimEpoch::new(required_u64(object, "claim_epoch")?),
        fence_epoch: FenceEpoch::new(required_u64(object, "fence_epoch")?),
        grant_id: optional_id(object, "grant_id")?,
        operation_id: required_id(object, "operation_id")?,
        idempotency_key: required_id(object, "idempotency_key")?,
        stream_id: required_id(object, "stream_id")?,
        subscription_id: required_id(object, "subscription_id")?,
    })
}

fn parse_frame(
    response: Value,
    binding: &MirrorBinding,
    carrier_id: u64,
) -> Result<FrameSnapshot, MirrorError> {
    let body = unwrap_response(response)?;
    let key: FrameSubscriptionKey = serde_json::from_value(
        body.get("key")
            .cloned()
            .ok_or(MirrorError::InvalidResponse)?,
    )
    .map_err(|_| MirrorError::InvalidResponse)?;
    if key.device_id != binding.device_id
        || key.session_id != binding.session_id
        || key.stream_id != binding.stream_id
        || key.subscription_id != binding.subscription_id
    {
        return Err(MirrorError::StaleSession);
    }
    let token: FrameDeliveryToken = serde_json::from_value(
        body.get("token")
            .cloned()
            .ok_or(MirrorError::InvalidResponse)?,
    )
    .map_err(|_| MirrorError::InvalidResponse)?;
    let metadata: FrameMetadata = serde_json::from_value(
        body.get("metadata")
            .cloned()
            .ok_or(MirrorError::InvalidResponse)?,
    )
    .map_err(|_| MirrorError::InvalidResponse)?;
    if token.key != key
        || token.sequence != metadata.sequence
        || token.credit_generation == 0
        || token.byte_len != metadata.byte_len
        || metadata.display_transform.generation.get() == 0
    {
        return Err(MirrorError::InvalidResponse);
    }
    validate_frame_metadata(&metadata).map_err(|_| MirrorError::InvalidResponse)?;
    let encoded = body
        .get("pixels_base64")
        .and_then(Value::as_str)
        .ok_or(MirrorError::InvalidResponse)?;
    let pixels = decode_base64(encoded).ok_or(MirrorError::InvalidResponse)?;
    if pixels.len() as u64 != metadata.byte_len {
        return Err(MirrorError::InvalidResponse);
    }
    Ok(FrameSnapshot {
        carrier_id,
        key,
        token,
        metadata,
        pixels,
    })
}

fn parse_input_result(response: Value) -> Result<OperationResult, MirrorError> {
    let body = unwrap_response(response)?;
    if body.get("outcome").and_then(Value::as_str) != Some("accepted") {
        return Err(MirrorError::InvalidResponse);
    }
    serde_json::from_value(
        body.get("result")
            .cloned()
            .ok_or(MirrorError::InvalidResponse)?,
    )
    .map_err(|_| MirrorError::InvalidResponse)
}

fn unwrap_response(response: Value) -> Result<Value, MirrorError> {
    if response.get("ok").and_then(Value::as_bool) == Some(false) {
        let code = response
            .pointer("/data/error/code")
            .and_then(Value::as_str)
            .unwrap_or("remote_refusal");
        return Err(MirrorError::Remote(code.to_owned()));
    }
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        return response
            .get("data")
            .cloned()
            .ok_or(MirrorError::InvalidResponse);
    }
    Ok(response)
}

fn required_string(
    object: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<String, MirrorError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or(MirrorError::InvalidResponse)
}

fn required_u64(object: &serde_json::Map<String, Value>, field: &str) -> Result<u64, MirrorError> {
    object
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(MirrorError::InvalidResponse)
}

fn required_id<T>(object: &serde_json::Map<String, Value>, field: &str) -> Result<T, MirrorError>
where
    T: std::str::FromStr,
{
    required_string(object, field)?
        .parse()
        .map_err(|_| MirrorError::InvalidResponse)
}

fn optional_id<T>(
    object: &serde_json::Map<String, Value>,
    field: &str,
) -> Result<Option<T>, MirrorError>
where
    T: std::str::FromStr,
{
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => value
            .parse()
            .map(Some)
            .map_err(|_| MirrorError::InvalidResponse),
        _ => Err(MirrorError::InvalidResponse),
    }
}

fn decode_base64(value: &str) -> Option<Vec<u8>> {
    if value.is_empty() || !value.len().is_multiple_of(4) {
        return None;
    }
    let mut output = Vec::with_capacity(value.len() / 4 * 3);
    for chunk in value.as_bytes().chunks_exact(4) {
        let a = base64_digit(chunk[0])?;
        let b = base64_digit(chunk[1])?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            base64_digit(chunk[2])?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            base64_digit(chunk[3])?
        };
        if chunk[2] == b'=' && chunk[3] != b'=' {
            return None;
        }
        output.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            output.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            output.push((c << 6) | d);
        }
    }
    Some(output)
}

fn base64_digit(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::identity::{DeviceId, SessionId};
    struct FakeRpc {
        grant_id: Option<String>,
        next_sequence: u64,
        input_calls: usize,
        requests: Vec<Value>,
        /// Timeout budget each call was given, so a test can prove that only
        /// the presence-waiting request uses the long budget.
        budgets: Vec<Duration>,
        /// What `human_takeover` answers with.
        takeover: Option<Value>,
        /// The binding returned by `bridge_open` once a takeover was accepted.
        bridge_after_takeover: Option<Value>,
        /// Whether the takeover has already been accepted.
        takeover_done: bool,
    }

    impl FakeRpc {
        fn new(grant_id: Option<&str>) -> Self {
            Self {
                grant_id: grant_id.map(str::to_owned),
                next_sequence: 7,
                input_calls: 0,
                requests: Vec::new(),
                budgets: Vec::new(),
                takeover: None,
                bridge_after_takeover: None,
                takeover_done: false,
            }
        }

        /// A fake that accepts a takeover and rebinds to a new fence and grant.
        fn with_takeover() -> Self {
            let mut rpc = Self::new(None);
            rpc.takeover = Some(json!({"ok": true, "data": {
                "takeover": "accepted",
                "grant_id": "grant-2",
                "fence_epoch": 10,
                "scope": ["tap", "swipe", "release"]
            }}));
            rpc.bridge_after_takeover = Some(json!({"ok": true, "data": {"phone_bridge": {
                "bridge_token": "bridge-2", "device_id": "device-1", "session_id": "session-1",
                "claim_id": "claim-1", "claim_epoch": 4, "fence_epoch": 10, "grant_id": "grant-2",
                "operation_id": "00000000-0000-0000-0000-000000000002",
                "idempotency_key": "idempotency-2",
                "stream_id": "stream-1", "subscription_id": "subscription-1"
            }}}));
            rpc
        }
    }

    impl FakeRpc {
        fn dispatch(&mut self, request: Value) -> Result<Value, String> {
            self.requests.push(request.clone());
            match request.get("op").and_then(Value::as_str) {
                Some("bridge_open") => {
                    if self.takeover_done
                        && let Some(bridge) = self.bridge_after_takeover.clone()
                    {
                        Ok(bridge)
                    } else {
                        Ok(bridge_response(self.grant_id.as_deref()))
                    }
                }
                Some("frame_next") => {
                    let response = frame_response(self.next_sequence);
                    self.next_sequence += 1;
                    Ok(response)
                }
                Some("frame_input") => {
                    self.input_calls += 1;
                    Ok(input_response())
                }
                Some("human_takeover") => {
                    let response = self
                        .takeover
                        .clone()
                        .unwrap_or_else(|| json!({"ok": true, "data": {"takeover": "refused"}}));
                    if response.pointer("/data/takeover").and_then(Value::as_str)
                        == Some("accepted")
                    {
                        self.takeover_done = true;
                    }
                    Ok(response)
                }
                _ => Err("unexpected request".to_owned()),
            }
        }
    }

    impl MirrorRpc for FakeRpc {
        fn call(&mut self, request: Value) -> Result<Value, String> {
            self.budgets.push(DEFAULT_RPC_TIMEOUT);
            self.dispatch(request)
        }

        fn call_with_timeout(
            &mut self,
            request: Value,
            timeout: Duration,
        ) -> Result<Value, String> {
            self.budgets.push(timeout);
            self.dispatch(request)
        }
    }

    fn bridge_response(grant_id: Option<&str>) -> Value {
        json!({"ok": true, "data": {"phone_bridge": {
            "bridge_token": "bridge-1", "device_id": "device-1", "session_id": "session-1",
            "claim_id": "claim-1", "claim_epoch": 4, "fence_epoch": 9, "grant_id": grant_id,
            "operation_id": "00000000-0000-0000-0000-000000000001", "idempotency_key": "idempotency-1",
            "stream_id": "stream-1", "subscription_id": "subscription-1"
        }}})
    }

    fn frame_response(sequence: u64) -> Value {
        let key = json!({"device_id":"device-1","session_id":"session-1","stream_id":"stream-1","subscription_id":"subscription-1"});
        let metadata = metadata(sequence);
        json!({"ok": true, "data": {
            "key": key,
            "token": {"key": key, "sequence": sequence, "credit_generation": 1, "byte_len": 3,
                "surface_token_id":"surface-1", "expires_at": 10000},
            "metadata": metadata,
            "pixels_base64": "bWdv"
        }})
    }

    fn metadata(sequence: u64) -> Value {
        json!({"sequence":sequence,"capture_clock_id":"clock-1","captured_at":sequence,
            "width":1,"height":3,"pixel_format":"opaque","codec_format":"png",
            "orientation":"degrees0","display_transform": {"generation":1,"rotation":"degrees0",
                "device_width":1,"device_height":3,"viewport_width":1,"viewport_height":3,
                "offset_x":0,"offset_y":0},"keyframe":true,"discontinuity":false,"byte_len":3,
            "evidence":{"evidence_id":format!("evidence-{sequence}"),"kind":"mock_contract",
                "source":"test","source_version":"1","observed_at":sequence,
                "hash": "0000000000000000000000000000000000000000000000000000000000000000",
                "interpretation":"synthetic"}})
    }

    fn input_response() -> Value {
        let result = json!({"schema_version":{"major":1,"minor":0},"operation_id":"00000000-0000-0000-0000-000000000001",
            "device_id":"device-1","session_id":"session-1","claim_id":"claim-1","claim_epoch":4,
            "fence_epoch":9,"actor_id":"human-1","state":"completed","outcome":"completed",
            "was_dispatched":true,"effect_confirmation":"not_requested",
            "delivery_disposition":"delivered_unverified","lease_invalidated":false,"error":null,
            "evidence":null,"accepted_at":1,"dispatched_at":1,"finished_at":1,"reconciled_at":null});
        json!({"ok":true,"data":{"outcome":"accepted","result":result}})
    }

    /// The malformed-response diagnostic must keep reporting how much came
    /// back and what it started with, so a truncated reply can be diagnosed
    /// instead of collapsing into a single opaque sentence.
    #[test]
    fn a_malformed_http_response_reports_its_length_and_head() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Consume the request fully so closing the socket does not reset
            // the connection, then answer with a response that has no header
            // separator at all.
            let mut sink = Vec::new();
            let _ = stream.read_to_end(&mut sink);
            let _ = stream.write_all(b"HTTP/1.1 200 OK Content-Length: 4");
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        let mut rpc = LoopbackRpc::new(addr);
        let error = rpc.call(json!({"op": "get_backend"})).unwrap_err();
        assert!(
            error.starts_with("malformed HTTP response:"),
            "unexpected diagnostic: {error}"
        );
        assert!(
            error.contains("bytes"),
            "the diagnostic must report the response length: {error}"
        );
        assert!(
            error.contains("head"),
            "the diagnostic must report the response head: {error}"
        );
        assert!(
            error.contains("HTTP/1.1"),
            "the diagnostic must include the head bytes: {error}"
        );
    }

    /// A takeover the daemon did not accept must never be reported as one.
    #[test]
    fn takeover_that_is_not_accepted_is_an_invalid_response() {
        let rpc = FakeRpc::new(None);
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        assert_eq!(
            carrier.request_takeover(),
            Err(MirrorError::InvalidResponse)
        );
        // A refused takeover leaves the grantless binding untouched.
        assert_eq!(carrier.binding().grant_id, None);
    }

    /// After an accepted takeover the carrier must carry the new fence and the
    /// new server-issued grant, not the pre-takeover binding.
    #[test]
    fn accepted_takeover_rebinds_to_the_new_fence_and_grant() {
        let rpc = FakeRpc::with_takeover();
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        assert_eq!(carrier.binding().grant_id, None);
        assert_eq!(carrier.binding().fence_epoch.get(), 9);
        carrier.request_takeover().unwrap();
        assert_eq!(
            carrier.binding().grant_id.as_ref().map(|id| id.as_str()),
            Some("grant-2")
        );
        assert_eq!(carrier.binding().fence_epoch.get(), 10);
        assert_ne!(carrier.binding().fence_epoch.get(), 9);
    }

    /// The presence-waiting request must carry a budget larger than the
    /// daemon's own takeover presence window, while frame and input requests
    /// keep the short budget. This is the regression guard for the inverted
    /// client budget: a client that gave up first would make an accepted human
    /// gesture look like "nothing happened".
    #[test]
    fn only_the_presence_waiting_request_uses_the_long_budget() {
        let rpc = FakeRpc::with_takeover();
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let _frame = carrier.next_frame().unwrap();
        carrier.request_takeover().unwrap();
        // A frame and an input after the takeover must still use the short
        // budget.
        let frame = carrier.next_frame().unwrap();
        carrier
            .submit_input(&frame, MirrorInput::Tap { x: 1, y: 2 })
            .unwrap();
        // The budgets are recorded in call order: bridge_open, frame_next,
        // takeover, rebind, frame_next, frame_input.
        let budgets = carrier.rpc.budgets.clone();
        assert_eq!(budgets.len(), 6);
        let takeover_budget = budgets[2];
        assert_eq!(takeover_budget, TAKEOVER_RPC_TIMEOUT);
        assert!(
            takeover_budget >= Duration::from_secs(15),
            "the client takeover budget must exceed the daemon's 12 s presence window"
        );
        assert!(
            takeover_budget > DEFAULT_RPC_TIMEOUT,
            "the presence-waiting request must not use the ordinary short budget"
        );
        // Every other request (bridge_open, frame_next, frame_input) used the
        // short budget.
        for (index, budget) in budgets.iter().enumerate() {
            if index == 2 {
                continue;
            }
            assert_eq!(*budget, DEFAULT_RPC_TIMEOUT, "request {index}");
        }
    }

    #[test]
    fn no_grant_refuses_without_a_frame_input_transport_call() {
        let rpc = FakeRpc::new(None);
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let frame = carrier.next_frame().unwrap();
        assert_eq!(
            carrier.submit_input(&frame, MirrorInput::Tap { x: 1, y: 2 }),
            Err(MirrorError::HumanActionNotAuthorized)
        );
        assert_eq!(carrier.rpc.input_calls, 0);
    }

    #[test]
    fn stale_frame_is_rejected_at_the_carrier_boundary() {
        let rpc = FakeRpc::new(Some("grant-1"));
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let old = carrier.next_frame().unwrap();
        let _new = carrier.next_frame().unwrap();
        assert_eq!(
            carrier.submit_input(&old, MirrorInput::Tap { x: 1, y: 2 }),
            Err(MirrorError::StaleFrame)
        );
        assert_eq!(carrier.rpc.input_calls, 0);
    }

    #[test]
    fn foreign_frame_is_rejected_even_when_wire_generations_match() {
        let rpc_a = FakeRpc::new(Some("grant-1"));
        let mut a = MirrorCarrier::open(
            rpc_a,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let rpc_b = FakeRpc::new(Some("grant-1"));
        let mut b = MirrorCarrier::open(
            rpc_b,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let foreign = b.next_frame().unwrap();
        let _local = a.next_frame().unwrap();
        assert_eq!(
            a.submit_input(&foreign, MirrorInput::Tap { x: 1, y: 2 }),
            Err(MirrorError::ForeignFrame)
        );
        assert_eq!(a.rpc.input_calls, 0);
    }

    #[test]
    fn accepted_input_carries_frame_generation_and_authority_projection() {
        let rpc = FakeRpc::new(Some("grant-1"));
        let mut carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let frame = carrier.next_frame().unwrap();
        carrier
            .submit_input(&frame, MirrorInput::Tap { x: 1, y: 2 })
            .unwrap();
        let request = carrier.rpc.requests.last().unwrap();
        assert_eq!(request["request"]["frame_sequence"], 7);
        assert_eq!(request["request"]["credit_generation"], 1);
        assert_eq!(request["request"]["transform_generation"], 1);
        assert_eq!(request["binding"]["fence_epoch"], 9);
        assert_eq!(carrier.rpc.input_calls, 1);
    }
}
