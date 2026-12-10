use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

/// Fixed rolling window size for per-session WebSocket frame delivery latency samples.
/// Strictly O(1) memory per session (512 bytes inline) with zero heap allocations.
pub const SESSION_LATENCY_WINDOW: usize = 64;

const UNSET_SAMPLE: u64 = u64::MAX;

/// Lock-free, read-only snapshot of [`crate::AuditJournal`] persistence and rotation metrics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditMetrics {
    pub current_file_bytes: u64,
    pub rotation_count: u64,
    pub total_entries: u64,
}

/// Real-time redacted telemetry for a single active daemon session.
/// Never contains secrets, lease IDs, approval tokens, or raw text/clipboard payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetrics {
    pub session_id: Uuid,
    pub device_id: String,
    pub owner_kind: String,
    pub fence_epoch: u64,
    pub frames_sent: u64,
    pub frames_dropped: u64,
    pub ws_latency_p50_ms: u64,
    pub ws_latency_p95_ms: u64,
    pub last_activity_ms: u64,
}

/// Real-time loopback observability snapshot returned by `GET /api/v2/metrics`
/// and rendered by `mgo stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonMetrics {
    pub uptime_ms: u64,
    pub is_mock: bool,
    pub active_sessions: usize,
    pub total_ws_mirror_clients: usize,
    pub pending_approvals: usize,
    pub audit: AuditMetrics,
    pub sessions: Vec<SessionMetrics>,
}

/// Snapshot of lock-free per-session WebSocket telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionTelemetrySnapshot {
    pub frames_sent: u64,
    pub frames_dropped: u64,
    pub ws_latency_p50_ms: u64,
    pub ws_latency_p95_ms: u64,
    pub last_frame_activity_ms: u64,
}

/// Lock-free, strictly O(1) per-session WebSocket mirror telemetry tracker.
///
/// Uses atomic counters and a fixed 64-slot atomic ring buffer so the hot
/// WebSocket frame delivery loop performs zero mutex acquisitions and zero allocations.
#[derive(Debug)]
pub struct SessionTelemetry {
    frames_sent: AtomicU64,
    frames_dropped: AtomicU64,
    latency_samples: [AtomicU64; SESSION_LATENCY_WINDOW],
    latency_samples_recorded: AtomicU64,
    last_frame_activity_ms: AtomicU64,
}

impl Default for SessionTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionTelemetry {
    pub fn new() -> Self {
        Self {
            frames_sent: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
            latency_samples: std::array::from_fn(|_| AtomicU64::new(UNSET_SAMPLE)),
            latency_samples_recorded: AtomicU64::new(0),
            last_frame_activity_ms: AtomicU64::new(0),
        }
    }

    /// Records a successfully delivered WS mirror frame and its latency sample in O(1) without locking.
    pub fn record_frame_sent(&self, latency_ms: u64, activity_ms: u64) {
        self.frames_sent.fetch_add(1, Ordering::Relaxed);
        let slot = self
            .latency_samples_recorded
            .fetch_add(1, Ordering::Relaxed);
        let clamped = latency_ms.min(UNSET_SAMPLE - 1);
        self.latency_samples[(slot as usize) % SESSION_LATENCY_WINDOW]
            .store(clamped, Ordering::Relaxed);
        self.last_frame_activity_ms
            .fetch_max(activity_ms, Ordering::Relaxed);
    }

    /// Records dropped/lagged WS mirror frames in O(1) without locking.
    pub fn record_frames_dropped(&self, count: u64) {
        if count > 0 {
            self.frames_dropped.fetch_add(count, Ordering::Relaxed);
        }
    }

    /// Produces a lock-free snapshot with p50/p95 computed over the bounded rolling window on the stack.
    pub fn snapshot(&self) -> SessionTelemetrySnapshot {
        let frames_sent = self.frames_sent.load(Ordering::Relaxed);
        let frames_dropped = self.frames_dropped.load(Ordering::Relaxed);
        let last_frame_activity_ms = self.last_frame_activity_ms.load(Ordering::Relaxed);
        let recorded = self.latency_samples_recorded.load(Ordering::Relaxed);
        let limit = (recorded as usize).min(SESSION_LATENCY_WINDOW);

        let mut buf = [0u64; SESSION_LATENCY_WINDOW];
        let mut n = 0usize;
        for slot in self.latency_samples.iter().take(limit) {
            let v = slot.load(Ordering::Relaxed);
            if v != UNSET_SAMPLE {
                buf[n] = v;
                n += 1;
            }
        }

        let (ws_latency_p50_ms, ws_latency_p95_ms) = if n == 0 {
            (0, 0)
        } else {
            let valid = &mut buf[..n];
            valid.sort_unstable();
            (valid[(n - 1) * 50 / 100], valid[(n - 1) * 95 / 100])
        };

        SessionTelemetrySnapshot {
            frames_sent,
            frames_dropped,
            ws_latency_p50_ms,
            ws_latency_p95_ms,
            last_frame_activity_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_telemetry_bounded_ring_buffer_computes_p50_and_p95() {
        let t = SessionTelemetry::new();
        assert_eq!(t.snapshot(), SessionTelemetrySnapshot::default());

        // Write 100 samples (> 64 window) so only the most recent 64 samples (37..=100) remain.
        for v in 1u64..=100 {
            t.record_frame_sent(v, 1_000 + v);
        }
        t.record_frames_dropped(3);

        let snap = t.snapshot();
        assert_eq!(snap.frames_sent, 100);
        assert_eq!(snap.frames_dropped, 3);
        assert_eq!(snap.last_frame_activity_ms, 1_100);
        // Window contains 37..=100 (n = 64):
        // p50 index = (63 * 50) / 100 = 31 -> 37 + 31 = 68
        // p95 index = (63 * 95) / 100 = 59 -> 37 + 59 = 96
        assert_eq!(snap.ws_latency_p50_ms, 68);
        assert_eq!(snap.ws_latency_p95_ms, 96);
    }

    #[test]
    fn daemon_metrics_json_roundtrip() {
        let sid = Uuid::new_v4();
        let m = DaemonMetrics {
            uptime_ms: 4_250,
            is_mock: true,
            active_sessions: 1,
            total_ws_mirror_clients: 1,
            pending_approvals: 2,
            audit: AuditMetrics {
                current_file_bytes: 1_024,
                rotation_count: 1,
                total_entries: 12,
            },
            sessions: vec![SessionMetrics {
                session_id: sid,
                device_id: "mock-android-01".to_string(),
                owner_kind: "ai".to_string(),
                fence_epoch: 2,
                frames_sent: 50,
                frames_dropped: 1,
                ws_latency_p50_ms: 4,
                ws_latency_p95_ms: 12,
                last_activity_ms: 1_700_000_000_000,
            }],
        };

        let raw = serde_json::to_string(&m).expect("serialize DaemonMetrics");
        let parsed: DaemonMetrics = serde_json::from_str(&raw).expect("deserialize DaemonMetrics");
        assert_eq!(parsed, m);
    }
}
