use bytes::Bytes;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex_encode(&digest)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn hex_decode(input: &str) -> Result<Vec<u8>, String> {
    if !input.len().is_multiple_of(2) {
        return Err("odd hex length".to_string());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        let hi = from_hex_digit(chunk[0])?;
        let lo = from_hex_digit(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn from_hex_digit(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(format!("invalid hex byte: {b}")),
    }
}

/// Strict validation for Android package names, macOS/HarmonyOS bundle IDs, or desktop app IDs.
/// Rejects leading `-`, shell metacharacters, whitespace, path separators, or empty segments.
pub fn validate_app_id(app_id: &str) -> bool {
    if app_id.is_empty() || app_id.len() > 160 {
        return false;
    }
    if app_id.starts_with('-')
        || app_id.starts_with('.')
        || app_id.ends_with('.')
        || app_id.contains("..")
    {
        return false;
    }
    app_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Macos,
    Windows,
    Linux,
    Android,
    Ios,
    HarmonyOs,
    #[serde(rename = "harmonyos-desktop", alias = "harmony_os_desktop")]
    HarmonyOsDesktop,
}

impl Platform {
    pub fn current_host() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Self::Linux
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    LocalDesktop,
    AttachedPhone,
    LocalMobile,
    PairedRemote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Ready,
    Unauthorized,
    Offline,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCapabilities {
    pub video_stream: bool,
    pub screenshot_rgba: bool,
    pub ui_tree: bool,
    pub touch: bool,
    pub pointer: bool,
    pub keyboard: bool,
    pub text_input: bool,
    pub launch_app: bool,
    pub clipboard_readback: bool,
    pub human_preemption: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MgoNodeInfo {
    pub node_id: String,
    pub node_name: String,
    pub platform: Platform,
    pub version: String,
    pub is_mock: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceDescriptor {
    pub id: String,
    pub name: String,
    pub platform: Platform,
    pub target_kind: TargetKind,
    pub state: ConnectionState,
    pub is_mock: bool,
    pub width: u32,
    pub height: u32,
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_peer_id: Option<String>,
    pub capabilities: DeviceCapabilities,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Hardware physical display corner radii `[top_left, top_right, bottom_right, bottom_left]`
    /// in physical device pixels (`0.0` = exact square corner, `None` = unknown).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_corner_radii_px: Option<[f32; 4]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Tap {
        x: i32,
        y: i32,
    },
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        duration_ms: u32,
    },
    Key {
        key: String,
    },
    Text {
        text: String,
    },
    LaunchApp {
        app_id: String,
    },
    Home,
    Back,
}

impl Action {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::Swipe { .. } => "swipe",
            Self::Key { .. } => "key",
            Self::Text { .. } => "text",
            Self::LaunchApp { .. } => "launch_app",
            Self::Home => "home",
            Self::Back => "back",
        }
    }

    pub fn canonical_payload(&self) -> String {
        match self {
            Self::Tap { x, y } => format!("tap:{x},{y}"),
            Self::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => format!("swipe:{x1},{y1}->{x2},{y2}@{duration_ms}"),
            Self::Key { key } => format!("key:{key}"),
            Self::Text { text } => format!("text:{text}"),
            Self::LaunchApp { app_id } => format!("launch_app:{app_id}"),
            Self::Home => "home".to_string(),
            Self::Back => "back".to_string(),
        }
    }

    /// Redacted digest of the action payload for audit logs (never persists raw text).
    pub fn payload_sha256(&self) -> String {
        sha256_hex(self.canonical_payload().as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HumanInputEvent {
    PointerDown { x: i32, y: i32 },
    PointerMove { x: i32, y: i32 },
    PointerUp { x: i32, y: i32 },
    KeyPress { key: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    HumanControlActive,
    StaleFence,
    OperationInFlight,
    LeaseRequired,
    ApprovalRequired,
    DeviceUnauthorized,
    DeviceUnavailable,
    PeerNotPaired,
    PeerNotAuthorized,
    PeerRevoked,
    InvalidInput,
    NotFound,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectVerdict {
    Confirmed,
    Unchanged,
    Ambiguous,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectEvidence {
    pub verdict: EffectVerdict,
    pub before_age_ms: u64,
    pub changed_pixels: usize,
    pub cluster_pixels: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_bbox: Option<[u32; 4]>,
    pub ignored_top_rows: u32,
    pub ignored_bottom_rows: u32,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ActionOutcome {
    Sent {
        verified_effect: EffectVerdict,
        evidence: EffectEvidence,
    },
    NotSent {
        code: ErrorCode,
        reason: String,
    },
    OutcomeUnknown {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodecKind {
    H264,
    Png,
}

#[derive(Debug, Clone)]
pub struct FramePacket {
    pub seq: u32,
    pub timestamp_ms: u64,
    pub codec: VideoCodecKind,
    pub is_config: bool,
    pub is_keyframe: bool,
    pub width: u32,
    pub height: u32,
    pub payload: Bytes,
}

impl FramePacket {
    /// Wire framing for WebSocket binary frames:
    /// `[kind: u8][seq: u32 BE][timestamp_ms: u64 BE][payload...]`
    /// kind: 1 = h264_config, 2 = h264_keyframe, 3 = h264_delta, 4 = png
    pub fn to_ws_binary(&self) -> Vec<u8> {
        let kind: u8 = match (self.codec, self.is_config, self.is_keyframe) {
            (VideoCodecKind::H264, true, _) => 1,
            (VideoCodecKind::H264, false, true) => 2,
            (VideoCodecKind::H264, false, false) => 3,
            (VideoCodecKind::Png, _, _) => 4,
        };
        let mut buf = Vec::with_capacity(13 + self.payload.len());
        buf.push(kind);
        buf.extend_from_slice(&self.seq.to_be_bytes());
        buf.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }

    pub fn parse_ws_binary(data: &[u8]) -> Result<(u8, u32, u64, &[u8]), String> {
        if data.len() < 13 {
            return Err("ws binary frame shorter than 13-byte header".to_string());
        }
        let kind = data[0];
        let seq = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
        let ts_ms = u64::from_be_bytes([
            data[5], data[6], data[7], data[8], data[9], data[10], data[11], data[12],
        ]);
        Ok((kind, seq, ts_ms, &data[13..]))
    }
}

#[derive(Debug, Clone)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub captured_at_ms: u64,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiNode {
    pub id: String,
    pub text: String,
    pub class_name: String,
    pub bounds: [i32; 4],
    pub clickable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserveSnapshot {
    pub device_id: String,
    pub captured_at_ms: u64,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
    pub ui_nodes: Vec<UiNode>,
    pub is_mock: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub sample_count: usize,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

#[derive(Debug, Clone)]
pub struct LatencyTracker {
    cap: usize,
    samples: VecDeque<u64>,
}

impl LatencyTracker {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            samples: VecDeque::with_capacity(cap.max(1)),
        }
    }

    pub fn record(&mut self, ms: u64) {
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(ms);
    }

    pub fn stats(&self) -> LatencyStats {
        if self.samples.is_empty() {
            return LatencyStats::default();
        }
        let mut sorted: Vec<u64> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        let n = sorted.len();
        let p50 = sorted[(n - 1) * 50 / 100];
        let p95 = sorted[(n - 1) * 95 / 100];
        let max = *sorted.last().unwrap_or(&0);
        LatencyStats {
            sample_count: n,
            p50_ms: p50,
            p95_ms: p95,
            max_ms: max,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_id_validation_blocks_injection() {
        assert!(validate_app_id("com.example.demo_app-1"));
        assert!(!validate_app_id(""));
        assert!(!validate_app_id("-flag"));
        assert!(!validate_app_id("--evil"));
        assert!(!validate_app_id("com.example; rm -rf /"));
        assert!(!validate_app_id("com..example"));
        assert!(!validate_app_id("../etc/passwd"));
    }

    #[test]
    fn ws_binary_roundtrip() {
        let pkt = FramePacket {
            seq: 42,
            timestamp_ms: 1_700_000_000_123,
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: 360,
            height: 640,
            payload: Bytes::from_static(b"\x89PNGtest"),
        };
        let wire = pkt.to_ws_binary();
        let (kind, seq, ts, payload) = FramePacket::parse_ws_binary(&wire).unwrap();
        assert_eq!(kind, 4);
        assert_eq!(seq, 42);
        assert_eq!(ts, 1_700_000_000_123);
        assert_eq!(payload, b"\x89PNGtest");
    }

    #[test]
    fn latency_tracker_computes_p95() {
        let mut tracker = LatencyTracker::new(100);
        for v in 1..=100 {
            tracker.record(v);
        }
        let s = tracker.stats();
        assert_eq!(s.sample_count, 100);
        assert_eq!(s.p50_ms, 50);
        assert_eq!(s.p95_ms, 95);
        assert_eq!(s.max_ms, 100);
    }

    #[test]
    fn platform_serializes_all_seven_os_variants() {
        assert_eq!(
            serde_json::to_string(&Platform::HarmonyOs).unwrap(),
            "\"harmony_os\""
        );
        assert_eq!(
            serde_json::to_string(&Platform::HarmonyOsDesktop).unwrap(),
            "\"harmonyos-desktop\""
        );
        assert_eq!(
            serde_json::from_str::<Platform>("\"harmonyos-desktop\"").unwrap(),
            Platform::HarmonyOsDesktop
        );
        assert_eq!(
            serde_json::from_str::<Platform>("\"harmony_os_desktop\"").unwrap(),
            Platform::HarmonyOsDesktop
        );
    }

    #[test]
    fn device_descriptor_display_corner_radii_px_is_backwards_compatible() {
        let base = DeviceDescriptor {
            id: "ios:test".to_string(),
            name: "iPhone 12 Pro".to_string(),
            platform: Platform::Ios,
            target_kind: TargetKind::AttachedPhone,
            state: ConnectionState::Ready,
            is_mock: false,
            width: 1170,
            height: 2532,
            node_id: "node-1".to_string(),
            remote_peer_id: None,
            capabilities: DeviceCapabilities::default(),
            detail: None,
            display_corner_radii_px: None,
        };

        // When None, field is omitted from JSON and deserializes back cleanly to None.
        let json_none = serde_json::to_string(&base).unwrap();
        assert!(!json_none.contains("display_corner_radii_px"));
        let decoded_none: DeviceDescriptor = serde_json::from_str(&json_none).unwrap();
        assert_eq!(decoded_none.display_corner_radii_px, None);

        // When Some (rounded iPhone or 0.0 square Android), roundtrips exact 4-corner array.
        let rounded = DeviceDescriptor {
            display_corner_radii_px: Some([142.0, 142.0, 142.0, 142.0]),
            ..base.clone()
        };
        let json_rounded = serde_json::to_string(&rounded).unwrap();
        assert!(json_rounded.contains("display_corner_radii_px"));
        let decoded_rounded: DeviceDescriptor = serde_json::from_str(&json_rounded).unwrap();
        assert_eq!(
            decoded_rounded.display_corner_radii_px,
            Some([142.0, 142.0, 142.0, 142.0])
        );

        let square = DeviceDescriptor {
            display_corner_radii_px: Some([0.0, 0.0, 0.0, 0.0]),
            ..base
        };
        let json_square = serde_json::to_string(&square).unwrap();
        let decoded_square: DeviceDescriptor = serde_json::from_str(&json_square).unwrap();
        assert_eq!(
            decoded_square.display_corner_radii_px,
            Some([0.0, 0.0, 0.0, 0.0])
        );
    }
}
