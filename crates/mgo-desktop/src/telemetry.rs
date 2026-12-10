//! Lightweight, strictly O(1) bounded per-device decode & frame-pacing telemetry.
//!
//! Stores decode latencies (microseconds) and monotonic arrival timestamps in fixed
//! 64-sample stack-allocated ring buffers with zero heap growth, zero frame/text
//! persistence, and deterministic percentile (`p50`/`p95`/`max`) + rolling FPS
//! computation.

use crate::decoder::DecoderBackendKind;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Fixed rolling window capacity for per-device decode latency and frame-pacing samples.
/// Strictly O(1) memory per device with zero heap allocations.
pub const TELEMETRY_RING_CAPACITY: usize = 64;

/// Point-in-time snapshot of a single device's decode & frame-pacing telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct DecodeTelemetrySnapshot {
    pub frames_decoded: u64,
    pub frames_dropped: u64,
    pub decode_p50_us: u64,
    pub decode_p95_us: u64,
    pub decode_max_us: u64,
    pub avg_fps: f64,
    pub decoder_backend: Option<DecoderBackendKind>,
}

/// Serializable per-device decode & frame-pacing telemetry record emitted by
/// `--smoke-mock` JSON output and optional `--verbose` stdout logs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceDecodeTelemetry {
    pub device_id: String,
    pub frames_decoded: u64,
    pub frames_dropped: u64,
    pub decode_p50_us: u64,
    pub decode_p95_us: u64,
    pub decode_max_us: u64,
    pub avg_fps: f64,
    pub decoder_backend: Option<DecoderBackendKind>,
}

impl DeviceDecodeTelemetry {
    pub fn from_snapshot(device_id: impl Into<String>, snap: DecodeTelemetrySnapshot) -> Self {
        Self {
            device_id: device_id.into(),
            frames_decoded: snap.frames_decoded,
            frames_dropped: snap.frames_dropped,
            decode_p50_us: snap.decode_p50_us,
            decode_p95_us: snap.decode_p95_us,
            decode_max_us: snap.decode_max_us,
            avg_fps: snap.avg_fps,
            decoder_backend: snap.decoder_backend,
        }
    }
}

/// Strictly O(1) bounded per-device decode & frame-pacing telemetry tracker.
///
/// Uses fixed 64-slot stack arrays so the hot frame decode path never grows a `Vec`
/// or allocates on the heap.
#[derive(Debug, Clone)]
pub struct DecodeTelemetryTracker {
    decode_us_ring: [u64; TELEMETRY_RING_CAPACITY],
    timestamp_us_ring: [u64; TELEMETRY_RING_CAPACITY],
    write_idx: usize,
    sample_len: usize,
    frames_decoded: u64,
    frames_dropped: u64,
    decoder_backend: Option<DecoderBackendKind>,
    started_at: Instant,
}

impl Default for DecodeTelemetryTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DecodeTelemetryTracker {
    pub fn new() -> Self {
        Self {
            decode_us_ring: [0; TELEMETRY_RING_CAPACITY],
            timestamp_us_ring: [0; TELEMETRY_RING_CAPACITY],
            write_idx: 0,
            sample_len: 0,
            frames_decoded: 0,
            frames_dropped: 0,
            decoder_backend: None,
            started_at: Instant::now(),
        }
    }

    /// Records a successfully decoded frame using this tracker's monotonic clock.
    pub fn record_decoded(&mut self, decode_us: u64, backend: DecoderBackendKind) {
        let now_us = self.started_at.elapsed().as_micros() as u64;
        self.record_decoded_at(decode_us, backend, now_us);
    }

    /// Records a successfully decoded frame at an explicit monotonic timestamp (`timestamp_us`)
    /// in O(1) time and O(1) space.
    pub fn record_decoded_at(
        &mut self,
        decode_us: u64,
        backend: DecoderBackendKind,
        timestamp_us: u64,
    ) {
        self.decode_us_ring[self.write_idx] = decode_us;
        self.timestamp_us_ring[self.write_idx] = timestamp_us;
        self.write_idx = (self.write_idx + 1) % TELEMETRY_RING_CAPACITY;
        if self.sample_len < TELEMETRY_RING_CAPACITY {
            self.sample_len += 1;
        }
        self.frames_decoded = self.frames_decoded.saturating_add(1);
        self.decoder_backend = Some(backend);
    }

    /// Records `count` dropped/skipped/failed frames in O(1).
    pub fn record_dropped(&mut self, count: u64) {
        if count > 0 {
            self.frames_dropped = self.frames_dropped.saturating_add(count);
        }
    }

    /// Returns the number of samples currently retained in the bounded ring buffer
    /// (always `<= TELEMETRY_RING_CAPACITY`).
    pub fn sample_len(&self) -> usize {
        self.sample_len
    }

    /// Computes a deterministic snapshot over the bounded 64-sample ring buffer on the stack.
    pub fn snapshot(&self) -> DecodeTelemetrySnapshot {
        let n = self.sample_len;
        if n == 0 {
            return DecodeTelemetrySnapshot {
                frames_decoded: self.frames_decoded,
                frames_dropped: self.frames_dropped,
                decode_p50_us: 0,
                decode_p95_us: 0,
                decode_max_us: 0,
                avg_fps: 0.0,
                decoder_backend: self.decoder_backend,
            };
        }

        let mut sorted = [0u64; TELEMETRY_RING_CAPACITY];
        sorted[..n].copy_from_slice(&self.decode_us_ring[..n]);
        let valid = &mut sorted[..n];
        valid.sort_unstable();

        let decode_p50_us = valid[(n - 1) * 50 / 100];
        let decode_p95_us = valid[(n - 1) * 95 / 100];
        let decode_max_us = valid[n - 1];

        let avg_fps = if n < 2 {
            0.0
        } else {
            let (oldest_idx, newest_idx) = if n < TELEMETRY_RING_CAPACITY {
                (0, n - 1)
            } else {
                (
                    self.write_idx,
                    (self.write_idx + TELEMETRY_RING_CAPACITY - 1) % TELEMETRY_RING_CAPACITY,
                )
            };
            let span_us = self.timestamp_us_ring[newest_idx]
                .saturating_sub(self.timestamp_us_ring[oldest_idx]);
            if span_us == 0 {
                0.0
            } else {
                let raw_fps = ((n - 1) as f64) * 1_000_000.0 / (span_us as f64);
                (raw_fps * 100.0).round() / 100.0
            }
        };

        DecodeTelemetrySnapshot {
            frames_decoded: self.frames_decoded,
            frames_dropped: self.frames_dropped,
            decode_p50_us,
            decode_p95_us,
            decode_max_us,
            avg_fps,
            decoder_backend: self.decoder_backend,
        }
    }
}

/// Formats a single redacted `--verbose` stdout telemetry line for one device.
/// Never includes frame pixels, secrets, tokens, or free-text content.
pub fn format_verbose_telemetry_line(device_id: &str, snap: &DecodeTelemetrySnapshot) -> String {
    let backend = snap
        .decoder_backend
        .map_or("none", DecoderBackendKind::as_str);
    format!(
        "[mgo-desktop] telemetry device={device_id} backend={backend} frames_decoded={} frames_dropped={} decode_p50_us={} decode_p95_us={} decode_max_us={} avg_fps={:.2}",
        snap.frames_decoded,
        snap.frames_dropped,
        snap.decode_p50_us,
        snap.decode_p95_us,
        snap.decode_max_us,
        snap.avg_fps,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_zero_samples_is_safe_and_zeroed() {
        let tracker = DecodeTelemetryTracker::new();
        assert_eq!(tracker.sample_len(), 0);
        let snap = tracker.snapshot();
        assert_eq!(snap, DecodeTelemetrySnapshot::default());
        assert_eq!(snap.frames_decoded, 0);
        assert_eq!(snap.frames_dropped, 0);
        assert_eq!(snap.decode_p50_us, 0);
        assert_eq!(snap.decode_p95_us, 0);
        assert_eq!(snap.decode_max_us, 0);
        assert_eq!(snap.avg_fps, 0.0);
        assert_eq!(snap.decoder_backend, None);
    }

    #[test]
    fn ring_buffer_one_sample_computes_exact_percentiles_without_panic() {
        let mut tracker = DecodeTelemetryTracker::new();
        tracker.record_decoded_at(420, DecoderBackendKind::VideoToolboxHardware, 10_000);
        assert_eq!(tracker.sample_len(), 1);

        let snap = tracker.snapshot();
        assert_eq!(snap.frames_decoded, 1);
        assert_eq!(snap.frames_dropped, 0);
        assert_eq!(snap.decode_p50_us, 420);
        assert_eq!(snap.decode_p95_us, 420);
        assert_eq!(snap.decode_max_us, 420);
        assert_eq!(snap.avg_fps, 0.0);
        assert_eq!(
            snap.decoder_backend,
            Some(DecoderBackendKind::VideoToolboxHardware)
        );
    }

    #[test]
    fn ring_buffer_ten_samples_computes_accurate_percentiles_and_fps() {
        let mut tracker = DecodeTelemetryTracker::new();
        // Record 10 unsorted samples whose sorted values are 100, 200, ..., 1000 us,
        // arriving every 25_000 us (40.00 FPS).
        let latencies = [900, 100, 700, 300, 500, 1000, 200, 800, 400, 600];
        for (i, &us) in latencies.iter().enumerate() {
            tracker.record_decoded_at(
                us,
                DecoderBackendKind::OpenH264Software,
                (i as u64) * 25_000,
            );
        }
        tracker.record_dropped(2);

        assert_eq!(tracker.sample_len(), 10);
        let snap = tracker.snapshot();
        assert_eq!(snap.frames_decoded, 10);
        assert_eq!(snap.frames_dropped, 2);
        // Sorted: [100, 200, 300, 400, 500, 600, 700, 800, 900, 1000]
        // p50 idx = (9 * 50) / 100 = 4 -> 500
        // p95 idx = (9 * 95) / 100 = 8 -> 900
        // max = 1000
        assert_eq!(snap.decode_p50_us, 500);
        assert_eq!(snap.decode_p95_us, 900);
        assert_eq!(snap.decode_max_us, 1000);
        assert_eq!(snap.avg_fps, 40.0);
        assert_eq!(
            snap.decoder_backend,
            Some(DecoderBackendKind::OpenH264Software)
        );
    }

    #[test]
    fn ring_buffer_hundred_samples_enforces_o1_64_bound_and_evicts_old_outliers() {
        let mut tracker = DecodeTelemetryTracker::new();
        // Seed an extreme early outlier at sample #1 that MUST be evicted once >64 newer samples arrive.
        tracker.record_decoded_at(999_999, DecoderBackendKind::Png, 0);
        // Now push 100 samples 1..=100 at 10ms intervals (100.00 FPS).
        for v in 1u64..=100 {
            tracker.record_decoded_at(v, DecoderBackendKind::Png, v * 10_000);
        }
        tracker.record_dropped(3);

        assert_eq!(tracker.sample_len(), TELEMETRY_RING_CAPACITY);
        let snap = tracker.snapshot();
        assert_eq!(snap.frames_decoded, 101);
        assert_eq!(snap.frames_dropped, 3);
        // Most recent 64 samples are strictly 37..=100 (early 999_999 outlier evicted!):
        // p50 idx = (63 * 50) / 100 = 31 -> 37 + 31 = 68
        // p95 idx = (63 * 95) / 100 = 59 -> 37 + 59 = 96
        // max = 100
        assert_eq!(snap.decode_p50_us, 68);
        assert_eq!(snap.decode_p95_us, 96);
        assert_eq!(snap.decode_max_us, 100);
        assert_eq!(snap.avg_fps, 100.0);
        assert_eq!(snap.decoder_backend, Some(DecoderBackendKind::Png));
    }

    #[test]
    fn equal_timestamps_produce_zero_fps_and_backends_serialize_canonically() {
        let mut tracker = DecodeTelemetryTracker::new();
        tracker.record_decoded_at(250, DecoderBackendKind::VideoToolboxHardware, 5_000);
        tracker.record_decoded_at(350, DecoderBackendKind::VideoToolboxHardware, 5_000);
        let snap = tracker.snapshot();
        assert_eq!(snap.avg_fps, 0.0);
        assert!(snap.avg_fps.is_finite());

        assert_eq!(
            serde_json::to_string(&DecoderBackendKind::VideoToolboxHardware).unwrap(),
            "\"videotoolbox\""
        );
        assert_eq!(
            serde_json::to_string(&DecoderBackendKind::OpenH264Software).unwrap(),
            "\"openh264\""
        );
        assert_eq!(
            serde_json::to_string(&DecoderBackendKind::Png).unwrap(),
            "\"png\""
        );

        let line = format_verbose_telemetry_line("mock-android-01", &snap);
        assert!(line.contains("device=mock-android-01"));
        assert!(line.contains("backend=videotoolbox"));
        assert!(line.contains("frames_decoded=2"));
        assert!(line.contains("decode_p50_us=250"));
        assert!(line.contains("decode_max_us=350"));
    }
}
