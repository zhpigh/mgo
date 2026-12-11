//! Hardware-first / software-fallback H.264 Annex-B & PNG frame decoder.
//!
//! Wire framing matches `mgo_core::FramePacket::to_ws_binary`:
//! - `kind = 1`: H.264 Annex-B config (SPS/PPS) — cached & prepended to IDR frames
//! - `kind = 2`: H.264 Annex-B IDR keyframe
//! - `kind = 3`: H.264 Annex-B delta frame
//! - `kind = 4`: PNG frame (macOS desktop & `--mock` backends)
//!
//! Decode strategy:
//! - macOS: Apple VideoToolbox hardware H.264 decoder (`VTDecompressionSession`),
//!   automatically falling back to `openh264` (BSD-2-Clause) if hardware decode fails.
//! - Linux / Windows / CI: `openh264` (BSD-2-Clause) software H.264 decoder.

#[cfg(target_os = "macos")]
use crate::videotoolbox::VideoToolboxDecoder;
use mgo_core::{FramePacket, LatencyStats, LatencyTracker, RgbaFrame, decode_png_to_rgba};
use openh264::decoder::Decoder as OpenH264Decoder;
use openh264::formats::YUVSource;
use serde::{Deserialize, Serialize};
use std::ops::Deref;
use std::sync::{Arc, Mutex};
use std::time::Instant;
#[cfg(target_os = "macos")]
use tracing::warn;

/// Maximum number of reusable frame buffers retained per device decoder pool.
const MAX_POOLED_FRAME_BUFFERS: usize = 3;

/// Bounded per-device pool for reusable decoded video pixel buffers (~9–12 MB each at 1080p+).
///
/// Eliminates ~280–700 MB/s of macOS `mmap`/`__bzero`/`madvise` allocator churn on 30–60fps
/// hardware-decoded streams while strictly bounding memory per device to at most 3 buffers.
#[derive(Debug, Default)]
pub struct PixelBufferPool {
    buffers: Mutex<Vec<Vec<u8>>>,
}

impl PixelBufferPool {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Acquires a cleared `Vec<u8>` with at least `min_capacity` bytes of capacity, reusing an
    /// already-mapped buffer from the pool whenever available (zero `__bzero`, zero `madvise`).
    pub fn acquire(&self, min_capacity: usize) -> Vec<u8> {
        let mut guard = self.buffers.lock().expect("pixel buffer pool lock");
        // Prefer a buffer that already meets `min_capacity` to avoid reallocations.
        if let Some(idx) = guard.iter().position(|b| b.capacity() >= min_capacity) {
            let mut buf = guard.swap_remove(idx);
            buf.clear();
            return buf;
        }
        if let Some(mut buf) = guard.pop() {
            buf.clear();
            buf.reserve(min_capacity);
            return buf;
        }
        Vec::with_capacity(min_capacity)
    }

    /// Returns a buffer to the pool (up to `MAX_POOLED_FRAME_BUFFERS` retained).
    pub fn recycle(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 {
            return;
        }
        let mut guard = self.buffers.lock().expect("pixel buffer pool lock");
        if guard.len() < MAX_POOLED_FRAME_BUFFERS {
            buf.clear();
            guard.push(buf);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.buffers.lock().expect("pixel buffer pool lock").len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Owned decoded pixel buffer that automatically recycles its backing allocation back into its
/// [`PixelBufferPool`] when dropped (once the last `Arc<DecodedFrame>` reference releases it).
#[derive(Debug)]
pub struct FramePixels {
    data: Vec<u8>,
    pool: Option<Arc<PixelBufferPool>>,
}

impl FramePixels {
    pub fn from_vec(data: Vec<u8>) -> Self {
        Self { data, pool: None }
    }

    pub fn from_pooled(data: Vec<u8>, pool: Arc<PixelBufferPool>) -> Self {
        Self {
            data,
            pool: Some(pool),
        }
    }
}

impl Deref for FramePixels {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.data
    }
}

impl AsRef<[u8]> for FramePixels {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Clone for FramePixels {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            pool: None,
        }
    }
}

impl Drop for FramePixels {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            let buf = std::mem::take(&mut self.data);
            pool.recycle(buf);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DecoderBackendKind {
    #[serde(rename = "videotoolbox")]
    VideoToolboxHardware,
    #[serde(rename = "openh264")]
    OpenH264Software,
    #[serde(rename = "png")]
    Png,
}

impl DecoderBackendKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VideoToolboxHardware => "videotoolbox",
            Self::OpenH264Software => "openh264",
            Self::Png => "png",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FramePixelFormat {
    #[serde(rename = "rgba8")]
    Rgba8,
    #[serde(rename = "bgra8")]
    Bgra8,
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub seq: u32,
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Tightly packed 4-byte-per-pixel buffer in [`FramePixelFormat`] channel order
    /// (`RGBA` for `Rgba8`, `BGRA` for `Bgra8`), backed by a reusable [`PixelBufferPool`] on
    /// hardware-decoded streams to avoid per-frame multi-megabyte allocator churn.
    pub rgba: FramePixels,
    pub pixel_format: FramePixelFormat,
    pub backend: DecoderBackendKind,
    pub decode_us: u64,
}

type DecodedPlane = (u32, u32, FramePixels, FramePixelFormat, DecoderBackendKind);

/// Strips trailing zero-byte padding (H.264 Annex-B `trailing_zero_8bits`) from a NAL slice.
fn trim_trailing_zeros(mut nal: &[u8]) -> &[u8] {
    while nal.last() == Some(&0) {
        nal = &nal[..nal.len() - 1];
    }
    nal
}

/// Splits an Annex-B byte stream into individual NAL payloads (without start codes).
///
/// Handles 3-byte (`00 00 01`), 4-byte (`00 00 00 01`), and extended zero-padded start codes
/// (`00 00 00 00 01`) cleanly so trailing zero bytes never corrupt SPS/PPS or VCL boundaries.
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            let mut z = i + 2;
            while z < data.len() && data[z] == 0 {
                z += 1;
            }
            if z < data.len() && data[z] == 1 {
                starts.push((i, (z + 1) - i));
                i = z + 1;
                continue;
            }
            i = z;
            continue;
        }
        i += 1;
    }
    if starts.is_empty() {
        let trimmed = trim_trailing_zeros(data);
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed]
        };
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (pos, sc_len) = starts[idx];
        let payload_start = pos + sc_len;
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if payload_start < payload_end {
            let slice = &data[payload_start..payload_end];
            if !slice.is_empty() {
                nals.push(slice);
            }
        }
    }
    nals
}

/// Returns the H.264 NAL unit type (`nal[0] & 0x1F`).
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1F)
}

/// Returns `true` iff `nal` is an H.264 VCL slice unit (NAL types `1..=5`, where `5` is IDR).
pub fn is_vcl_nal(nal: &[u8]) -> bool {
    matches!(nal_type(nal), Some(1..=5))
}

/// Converts raw NAL units (without start codes) into 4-byte big-endian length-prefixed AVCC.
pub fn nals_to_avcc(nals: &[&[u8]]) -> Vec<u8> {
    let total: usize = nals.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nals {
        let len = nal.len() as u32;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

#[cfg(target_os = "macos")]
const MAX_CONSECUTIVE_VT_IDR_FAILURES: u32 = 3;

pub struct FrameDecoder {
    sps_pps_annex_b: Option<Vec<u8>>,
    sps_list: Vec<Vec<u8>>,
    pps_list: Vec<Vec<u8>>,
    #[cfg(target_os = "macos")]
    vt: Option<VideoToolboxDecoder>,
    #[cfg(target_os = "macos")]
    vt_disabled: bool,
    #[cfg(target_os = "macos")]
    vt_consecutive_idr_failures: u32,
    sw: Option<OpenH264Decoder>,
    sw_primed: bool,
    h264_seen_keyframe: bool,
    pixel_pool: Arc<PixelBufferPool>,
    latency_ms: LatencyTracker,
    last_backend: Option<DecoderBackendKind>,
    frames_decoded: u64,
    frames_dropped: u64,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            sps_pps_annex_b: None,
            sps_list: Vec::new(),
            pps_list: Vec::new(),
            #[cfg(target_os = "macos")]
            vt: Some(VideoToolboxDecoder::new()),
            #[cfg(target_os = "macos")]
            vt_disabled: false,
            #[cfg(target_os = "macos")]
            vt_consecutive_idr_failures: 0,
            sw: None,
            sw_primed: false,
            h264_seen_keyframe: false,
            pixel_pool: PixelBufferPool::new(),
            latency_ms: LatencyTracker::new(256),
            last_backend: None,
            frames_decoded: 0,
            frames_dropped: 0,
        }
    }

    /// Creates a decoder forcing the cross-platform `openh264` software path (useful for tests).
    pub fn new_software_only() -> Self {
        #[cfg(target_os = "macos")]
        {
            let mut dec = Self::new();
            dec.vt = None;
            dec.vt_disabled = true;
            dec
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::new()
        }
    }

    pub fn cached_sps_pps(&self) -> Option<&[u8]> {
        self.sps_pps_annex_b.as_deref()
    }

    pub fn has_parameter_sets(&self) -> bool {
        !self.sps_list.is_empty() && !self.pps_list.is_empty()
    }

    pub fn latency_stats(&self) -> LatencyStats {
        self.latency_ms.stats()
    }

    pub fn last_backend(&self) -> Option<DecoderBackendKind> {
        self.last_backend
    }

    pub fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    pub fn frames_dropped(&self) -> u64 {
        self.frames_dropped
    }

    /// Prepends cached Annex-B SPS/PPS to an IDR packet if it does not already carry inline SPS.
    pub fn prepare_annex_b_for_idr(&self, payload: &[u8]) -> Vec<u8> {
        let has_inline_sps = split_annex_b_nals(payload)
            .iter()
            .any(|n| nal_type(n) == Some(7));
        if !has_inline_sps && let Some(cfg) = &self.sps_pps_annex_b {
            let mut combined = Vec::with_capacity(cfg.len() + payload.len());
            combined.extend_from_slice(cfg);
            combined.extend_from_slice(payload);
            return combined;
        }
        payload.to_vec()
    }

    fn ingest_parameter_sets(&mut self, data: &[u8]) {
        let nals = split_annex_b_nals(data);
        let mut new_sps: Vec<Vec<u8>> = Vec::new();
        let mut new_pps: Vec<Vec<u8>> = Vec::new();
        for nal in &nals {
            let clean = trim_trailing_zeros(nal);
            if clean.is_empty() {
                continue;
            }
            match nal_type(clean) {
                Some(7) if !new_sps.iter().any(|existing| existing.as_slice() == clean) => {
                    new_sps.push(clean.to_vec());
                }
                Some(8) if !new_pps.iter().any(|existing| existing.as_slice() == clean) => {
                    new_pps.push(clean.to_vec());
                }
                _ => {}
            }
        }

        let mut updated = false;
        if !new_sps.is_empty() && self.sps_list != new_sps {
            self.sps_list = new_sps;
            updated = true;
        }
        if !new_pps.is_empty() && self.pps_list != new_pps {
            self.pps_list = new_pps;
            updated = true;
        }

        if updated && self.has_parameter_sets() {
            let total_len: usize = self
                .sps_list
                .iter()
                .chain(self.pps_list.iter())
                .map(|p| 4 + p.len())
                .sum();
            let mut annex_b = Vec::with_capacity(total_len);
            for ps in self.sps_list.iter().chain(self.pps_list.iter()) {
                annex_b.extend_from_slice(&[0, 0, 0, 1]);
                annex_b.extend_from_slice(ps);
            }
            self.sps_pps_annex_b = Some(annex_b);
            self.sw_primed = false;
            self.h264_seen_keyframe = false;

            // Eagerly warm up Apple VideoToolbox session on SPS/PPS config arrival so
            // the first IDR frame decodes with steady-state sub-millisecond hardware latency.
            #[cfg(target_os = "macos")]
            if !self.vt_disabled
                && let Some(vt) = self.vt.as_mut()
            {
                let param_slices: Vec<&[u8]> = self
                    .sps_list
                    .iter()
                    .chain(self.pps_list.iter())
                    .map(Vec::as_slice)
                    .collect();
                if let Err(err) = vt.configure_parameter_sets(&param_slices) {
                    warn!(error = %err, "VideoToolbox session pre-warm failed; falling back to OpenH264");
                    self.vt_disabled = true;
                    self.vt = None;
                }
            }
        }
    }

    /// Decodes a raw `mgo-daemon` WebSocket binary frame (`[kind][seq][ts][payload]`).
    pub fn decode_ws_binary(&mut self, data: &[u8]) -> Result<Option<DecodedFrame>, String> {
        self.decode_ws_binary_options(data, false)
    }

    /// Decodes a raw `mgo-daemon` WebSocket binary frame.
    ///
    /// When `skip_output` is `true` on H.264 frames, hardware VideoToolbox updates its internal
    /// reference pictures without copying pixel bytes or returning a [`DecodedFrame`], allowing
    /// the decode thread to catch up through a short burst of queued P-frames in sub-millisecond
    /// time with zero 10MB memory churn.
    pub fn decode_ws_binary_options(
        &mut self,
        data: &[u8],
        skip_output: bool,
    ) -> Result<Option<DecodedFrame>, String> {
        let (kind, seq, ts_ms, payload) = match FramePacket::parse_ws_binary(data) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.frames_dropped = self.frames_dropped.saturating_add(1);
                return Err(err);
            }
        };
        let t0 = Instant::now();

        let decoded = match kind {
            1 => {
                // H.264 Annex-B config (SPS/PPS). Some encoders bundle config + IDR in one packet.
                self.ingest_parameter_sets(payload);
                let has_idr = split_annex_b_nals(payload)
                    .iter()
                    .any(|n| nal_type(n) == Some(5));
                if !has_idr || !self.has_parameter_sets() {
                    return Ok(None);
                }
                let frame = match self.decode_h264(payload, true, skip_output) {
                    Ok(frame) => frame,
                    Err(err) => {
                        self.frames_dropped = self.frames_dropped.saturating_add(1);
                        return Err(err);
                    }
                };
                if frame.is_some() || skip_output {
                    self.h264_seen_keyframe = true;
                }
                frame
            }
            2 => {
                // H.264 Annex-B IDR keyframe
                self.ingest_parameter_sets(payload);
                if !self.has_parameter_sets() {
                    self.frames_dropped = self.frames_dropped.saturating_add(1);
                    return Ok(None);
                }
                let frame = match self.decode_h264(payload, true, skip_output) {
                    Ok(frame) => frame,
                    Err(err) => {
                        self.frames_dropped = self.frames_dropped.saturating_add(1);
                        return Err(err);
                    }
                };
                if frame.is_some() || skip_output {
                    self.h264_seen_keyframe = true;
                }
                frame
            }
            3 => {
                // H.264 Annex-B delta frame: never feed unreferenced P-frames before an IDR
                // keyframe arrives, which would error out VideoToolbox hardware decode.
                // Also recognize inline IDR slices (NAL type 5) even if the upstream packet flag
                // omitted `is_keyframe`.
                self.ingest_parameter_sets(payload);
                let nals = split_annex_b_nals(payload);
                let contains_idr = nals.iter().any(|n| nal_type(n) == Some(5));
                if !self.has_parameter_sets() || (!self.h264_seen_keyframe && !contains_idr) {
                    self.frames_dropped = self.frames_dropped.saturating_add(1);
                    return Ok(None);
                }
                let frame = match self.decode_h264(payload, contains_idr, skip_output) {
                    Ok(frame) => frame,
                    Err(err) => {
                        self.frames_dropped = self.frames_dropped.saturating_add(1);
                        return Err(err);
                    }
                };
                if contains_idr && (frame.is_some() || skip_output) {
                    self.h264_seen_keyframe = true;
                }
                frame
            }
            4 => {
                // PNG frame
                if skip_output {
                    return Ok(None);
                }
                let RgbaFrame {
                    width,
                    height,
                    rgba,
                    ..
                } = match decode_png_to_rgba(payload, ts_ms) {
                    Ok(frame) => frame,
                    Err(err) => {
                        self.frames_dropped = self.frames_dropped.saturating_add(1);
                        return Err(err);
                    }
                };
                Some((
                    width,
                    height,
                    FramePixels::from_vec(rgba),
                    FramePixelFormat::Rgba8,
                    DecoderBackendKind::Png,
                ))
            }
            other => {
                self.frames_dropped = self.frames_dropped.saturating_add(1);
                return Err(format!("unsupported ws binary frame kind: {other}"));
            }
        };

        let Some((width, height, rgba, pixel_format, backend)) = decoded else {
            return Ok(None);
        };

        let elapsed = t0.elapsed();
        let decode_us = elapsed.as_micros() as u64;
        self.latency_ms.record(elapsed.as_millis() as u64);
        self.last_backend = Some(backend);
        self.frames_decoded += 1;

        Ok(Some(DecodedFrame {
            seq,
            timestamp_ms: ts_ms,
            width,
            height,
            rgba,
            pixel_format,
            backend,
            decode_us,
        }))
    }

    fn decode_h264(
        &mut self,
        payload: &[u8],
        is_keyframe: bool,
        skip_output: bool,
    ) -> Result<Option<DecodedPlane>, String> {
        #[cfg(target_os = "macos")]
        if !self.vt_disabled && self.has_parameter_sets() && self.vt.is_some() {
            let vcl_nals: Vec<&[u8]> = split_annex_b_nals(payload)
                .into_iter()
                .filter(|n| is_vcl_nal(n))
                .collect();
            if vcl_nals.is_empty() {
                // Ignore non-VCL-only packets (SEI / AUD / Filler) without feeding empty access
                // units to VideoToolbox (which would error out with kVTVideoDecoderBadDataErr).
                return Ok(None);
            }

            let param_slices: Vec<&[u8]> = self
                .sps_list
                .iter()
                .chain(self.pps_list.iter())
                .map(Vec::as_slice)
                .collect();
            let avcc = nals_to_avcc(&vcl_nals);

            let vt = self.vt.as_mut().expect("vt checked is_some");
            match vt.configure_parameter_sets(&param_slices) {
                Ok(()) => match vt.decode_avcc_pooled(&avcc, &self.pixel_pool, skip_output) {
                    Ok(Some((w, h, bgra))) => {
                        self.vt_consecutive_idr_failures = 0;
                        return Ok(Some((
                            w,
                            h,
                            bgra,
                            FramePixelFormat::Bgra8,
                            DecoderBackendKind::VideoToolboxHardware,
                        )));
                    }
                    Ok(None) => {
                        self.vt_consecutive_idr_failures = 0;
                        return Ok(None);
                    }
                    Err(err) => {
                        if !is_keyframe {
                            // Transient P-frame error (e.g. dropped reference after broadcast lag
                            // or session reset on sleep/wake): NEVER permanently disable hardware
                            // VideoToolbox! Rebuild session cleanly and wait for the next IDR.
                            warn!(
                                error = %err,
                                "VideoToolbox delta frame decode error; resetting and waiting for next IDR keyframe"
                            );
                            vt.invalidate();
                            self.h264_seen_keyframe = false;
                            self.frames_dropped = self.frames_dropped.saturating_add(1);
                            return Ok(None);
                        }

                        // IDR keyframe failed: rebuild VideoToolbox session once and retry before
                        // falling back to OpenH264 so transient session invalidation (-12903)
                        // never demotes a stream to software decoding.
                        vt.invalidate();
                        if vt.configure_parameter_sets(&param_slices).is_ok()
                            && let Ok(retried) =
                                vt.decode_avcc_pooled(&avcc, &self.pixel_pool, skip_output)
                        {
                            self.vt_consecutive_idr_failures = 0;
                            return Ok(retried.map(|(w, h, bgra)| {
                                (
                                    w,
                                    h,
                                    bgra,
                                    FramePixelFormat::Bgra8,
                                    DecoderBackendKind::VideoToolboxHardware,
                                )
                            }));
                        }

                        self.vt_consecutive_idr_failures =
                            self.vt_consecutive_idr_failures.saturating_add(1);
                        if self.vt_consecutive_idr_failures >= MAX_CONSECUTIVE_VT_IDR_FAILURES {
                            warn!(
                                error = %err,
                                failures = self.vt_consecutive_idr_failures,
                                "VideoToolbox H.264 IDR decode failed repeatedly; falling back to OpenH264"
                            );
                            self.vt_disabled = true;
                            self.vt = None;
                        } else {
                            warn!(
                                error = %err,
                                failures = self.vt_consecutive_idr_failures,
                                "VideoToolbox H.264 IDR decode failed; decoding this frame via OpenH264 and keeping VideoToolbox active"
                            );
                        }
                    }
                },
                Err(err) => {
                    warn!(error = %err, "VideoToolbox session init failed; falling back to OpenH264");
                    self.vt_disabled = true;
                    self.vt = None;
                }
            }
        }

        self.decode_openh264(payload, is_keyframe, skip_output)
    }

    fn decode_openh264(
        &mut self,
        payload: &[u8],
        is_keyframe: bool,
        skip_output: bool,
    ) -> Result<Option<DecodedPlane>, String> {
        if self.sw.is_none() {
            let dec = OpenH264Decoder::new().map_err(|e| format!("openh264 init: {e}"))?;
            self.sw = Some(dec);
            self.sw_primed = false;
        }

        let input = if is_keyframe || !self.sw_primed {
            self.sw_primed = true;
            self.prepare_annex_b_for_idr(payload)
        } else {
            payload.to_vec()
        };

        let dec = self.sw.as_mut().expect("sw decoder initialized");
        let mut last_rgba: Option<(u32, u32, FramePixels)> = None;

        // OpenH264 decodes Annex-B access units directly; feed NAL-by-NAL with start codes.
        for nal in split_annex_b_nals(&input) {
            let mut unit = Vec::with_capacity(4 + nal.len());
            unit.extend_from_slice(&[0, 0, 0, 1]);
            unit.extend_from_slice(nal);
            match dec.decode(&unit) {
                Ok(Some(yuv)) => {
                    if !skip_output {
                        let (w, h) = yuv.dimensions();
                        let total = w * h * 4;
                        let mut rgba = self.pixel_pool.acquire(total);
                        rgba.resize(total, 0);
                        yuv.write_rgba8(&mut rgba);
                        last_rgba = Some((
                            w as u32,
                            h as u32,
                            FramePixels::from_pooled(rgba, Arc::clone(&self.pixel_pool)),
                        ));
                    }
                }
                Ok(None) => {}
                Err(err) => return Err(format!("openh264 decode: {err}")),
            }
        }

        if skip_output {
            return Ok(None);
        }

        Ok(last_rgba.map(|(w, h, rgba)| {
            (
                w,
                h,
                rgba,
                FramePixelFormat::Rgba8,
                DecoderBackendKind::OpenH264Software,
            )
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use mgo_core::{VideoCodecKind, encode_rgba_to_png};
    use openh264::encoder::{Encoder, EncoderConfig};
    use openh264::formats::{RgbSliceU8, YUVBuffer};

    fn encode_synthetic_h264_annex_b(w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) * 3;
                rgb[idx] = ((x * 2) % 256) as u8;
                rgb[idx + 1] = ((y * 2) % 256) as u8;
                rgb[idx + 2] = 180;
            }
        }
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (w, h)));
        let cfg = EncoderConfig::new();
        let mut enc = Encoder::with_api_config(openh264::OpenH264API::from_source(), cfg)
            .expect("openh264 encoder");
        let bs = enc.encode(&yuv).expect("encode keyframe");
        let full = bs.to_vec();

        let mut config_annex_b = Vec::new();
        let mut idr_annex_b = Vec::new();
        for nal in split_annex_b_nals(&full) {
            match nal_type(nal) {
                Some(7) | Some(8) => {
                    config_annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    config_annex_b.extend_from_slice(nal);
                }
                _ => {
                    idr_annex_b.extend_from_slice(&[0, 0, 0, 1]);
                    idr_annex_b.extend_from_slice(nal);
                }
            }
        }
        (config_annex_b, idr_annex_b)
    }

    #[test]
    fn annex_b_sps_pps_caching_and_prepending() {
        let (cfg_bytes, idr_bytes) = encode_synthetic_h264_annex_b(64, 64);
        assert!(!cfg_bytes.is_empty());
        assert!(!idr_bytes.is_empty());

        let mut dec = FrameDecoder::new_software_only();
        let cfg_pkt = FramePacket {
            seq: 1,
            timestamp_ms: 100,
            codec: VideoCodecKind::H264,
            is_config: true,
            is_keyframe: false,
            width: 64,
            height: 64,
            payload: Bytes::from(cfg_bytes.clone()),
        };
        assert!(
            dec.decode_ws_binary(&cfg_pkt.to_ws_binary())
                .unwrap()
                .is_none()
        );
        assert!(dec.has_parameter_sets());
        assert!(dec.cached_sps_pps().is_some());

        // Prepending inserts SPS(7) and PPS(8) before an IDR payload that lacks them.
        let prepended = dec.prepare_annex_b_for_idr(&idr_bytes);
        let nals = split_annex_b_nals(&prepended);
        assert!(nals.iter().any(|n| nal_type(n) == Some(7)));
        assert!(nals.iter().any(|n| nal_type(n) == Some(8)));
        assert!(nals.iter().any(|n| nal_type(n) == Some(5)));
    }

    fn is_ci_env() -> bool {
        std::env::var_os("CI").is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    }

    /// Returns `(steady_state_p50_budget_us, single_frame_regression_ceiling_us)`.
    ///
    /// Keeps a strict 20ms steady-state median locally, allows 50ms steady-state median
    /// on virtualized shared CI runners, and enforces a 150ms hard ceiling everywhere
    /// to catch genuine decode performance regressions without VM-jitter flakes.
    fn h264_decode_budgets_us(is_ci: bool) -> (u64, u64) {
        if is_ci {
            (50_000, 150_000)
        } else {
            (20_000, 150_000)
        }
    }

    fn verify_and_measure_h264_steady_state(
        label: &str,
        decoder: &mut FrameDecoder,
        cfg_wire: &[u8],
        idr_wire: &[u8],
        expected_backend: Option<DecoderBackendKind>,
    ) {
        assert!(decoder.decode_ws_binary(cfg_wire).unwrap().is_none());

        // Warm up 1 frame before steady-state timing so first-frame VideoToolbox /
        // OpenH264 session allocation never skews steady-state latency, while still
        // strictly verifying pixel/dimension/non-black output on the warm-up frame.
        let warmup = decoder
            .decode_ws_binary(idr_wire)
            .expect("h264 warm-up decode ok")
            .expect("warm-up produced decoded frame");
        assert_eq!((warmup.width, warmup.height), (128, 128));
        assert_eq!(warmup.rgba.len(), 128 * 128 * 4);
        assert!(
            warmup.rgba.iter().any(|&b| b > 0),
            "{label} warm-up frame must not be all-black"
        );
        if let Some(exp) = expected_backend {
            assert_eq!(warmup.backend, exp);
        }

        const STEADY_FRAMES: usize = 5;
        let mut samples_us = [0u64; STEADY_FRAMES];
        let mut backend = warmup.backend;
        for sample in &mut samples_us {
            let frame = decoder
                .decode_ws_binary(idr_wire)
                .expect("h264 steady-state decode ok")
                .expect("steady-state produced decoded frame");
            assert_eq!((frame.width, frame.height), (128, 128));
            assert_eq!(frame.rgba.len(), 128 * 128 * 4);
            assert!(
                frame.rgba.iter().any(|&b| b > 0),
                "{label} steady-state frame must not be all-black"
            );
            if let Some(exp) = expected_backend {
                assert_eq!(frame.backend, exp);
            }
            backend = frame.backend;
            *sample = frame.decode_us;
        }

        let mut sorted = samples_us;
        sorted.sort_unstable();
        let p50_us = sorted[STEADY_FRAMES / 2];
        let max_us = sorted[STEADY_FRAMES - 1];
        let is_ci = is_ci_env();
        let (p50_budget_us, max_ceiling_us) = h264_decode_budgets_us(is_ci);

        println!(
            "[h264-decode] path={label} backend={} ci={is_ci} warmup_us={} steady_us={samples_us:?} p50_us={p50_us} max_us={max_us} budget_p50_us={p50_budget_us} ceiling_max_us={max_ceiling_us}",
            backend.as_str(),
            warmup.decode_us,
        );

        assert!(
            p50_us < p50_budget_us,
            "expected steady-state {label} ({}) H.264 p50 decode < {p50_budget_us}us (ci={is_ci}), got p50={p50_us}us (samples={samples_us:?})",
            backend.as_str()
        );
        assert!(
            max_us < max_ceiling_us,
            "expected worst-case {label} ({}) H.264 decode < {max_ceiling_us}us regression ceiling, got max={max_us}us (samples={samples_us:?})",
            backend.as_str()
        );
    }

    #[test]
    fn h264_decode_budget_policy_distinguishes_local_and_ci() {
        assert_eq!(h264_decode_budgets_us(false), (20_000, 150_000));
        assert_eq!(h264_decode_budgets_us(true), (50_000, 150_000));
    }

    #[test]
    fn real_h264_annex_b_decode_produces_rgba_within_budget() {
        let (cfg_bytes, idr_bytes) = encode_synthetic_h264_annex_b(128, 128);
        let cfg_wire = FramePacket {
            seq: 1,
            timestamp_ms: 1_000,
            codec: VideoCodecKind::H264,
            is_config: true,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from(cfg_bytes),
        }
        .to_ws_binary();
        let idr_wire = FramePacket {
            seq: 2,
            timestamp_ms: 1_016,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: true,
            width: 128,
            height: 128,
            payload: Bytes::from(idr_bytes),
        }
        .to_ws_binary();

        // 1. Default decoder (VideoToolbox HW on macOS, OpenH264 on Linux/Windows)
        let mut hw_first = FrameDecoder::new();
        #[cfg(target_os = "macos")]
        let expected_default = Some(DecoderBackendKind::VideoToolboxHardware);
        #[cfg(not(target_os = "macos"))]
        let expected_default = Some(DecoderBackendKind::OpenH264Software);
        verify_and_measure_h264_steady_state(
            "default",
            &mut hw_first,
            &cfg_wire,
            &idr_wire,
            expected_default,
        );

        // 2. Explicit cross-platform OpenH264 software fallback path
        let mut sw = FrameDecoder::new_software_only();
        verify_and_measure_h264_steady_state(
            "openh264_sw",
            &mut sw,
            &cfg_wire,
            &idr_wire,
            Some(DecoderBackendKind::OpenH264Software),
        );
    }

    #[test]
    fn png_ws_binary_frame_decodes_to_rgba() {
        let rgba = [40u8, 120, 220, 255].repeat(32 * 32);
        let png_bytes = encode_rgba_to_png(&RgbaFrame {
            width: 32,
            height: 32,
            captured_at_ms: 500,
            rgba,
        })
        .expect("encode png");
        let wire = FramePacket {
            seq: 7,
            timestamp_ms: 500,
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: 32,
            height: 32,
            payload: Bytes::from(png_bytes),
        }
        .to_ws_binary();

        let mut dec = FrameDecoder::new();
        let frame = dec
            .decode_ws_binary(&wire)
            .expect("decode png")
            .expect("png frame");
        assert_eq!((frame.width, frame.height), (32, 32));
        assert_eq!(frame.backend, DecoderBackendKind::Png);
        assert_eq!(&frame.rgba[0..4], &[40, 120, 220, 255]);
    }

    #[test]
    fn skips_delta_before_idr_and_switches_seamlessly_from_png_to_h264() {
        let (cfg_bytes, idr_bytes) = encode_synthetic_h264_annex_b(128, 128);
        let rgba = [20u8, 160, 240, 255].repeat(64 * 64);
        let png_bytes = encode_rgba_to_png(&RgbaFrame {
            width: 64,
            height: 64,
            captured_at_ms: 100,
            rgba,
        })
        .expect("encode png");

        let mut dec = FrameDecoder::new();

        // 1. Warm-up PNG frame decodes immediately.
        let png_wire = FramePacket {
            seq: 1,
            timestamp_ms: 100,
            codec: VideoCodecKind::Png,
            is_config: false,
            is_keyframe: true,
            width: 64,
            height: 64,
            payload: Bytes::from(png_bytes),
        }
        .to_ws_binary();
        let f0 = dec.decode_ws_binary(&png_wire).unwrap().expect("png frame");
        assert_eq!(f0.backend, DecoderBackendKind::Png);
        assert_eq!((f0.width, f0.height), (64, 64));

        // 2. SPS/PPS followed by a delta frame before any IDR must be skipped without erroring
        //    or disabling VideoToolbox.
        let cfg_wire = FramePacket {
            seq: 2,
            timestamp_ms: 120,
            codec: VideoCodecKind::H264,
            is_config: true,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from(cfg_bytes),
        }
        .to_ws_binary();
        assert!(dec.decode_ws_binary(&cfg_wire).unwrap().is_none());

        let fake_delta_wire = FramePacket {
            seq: 3,
            timestamp_ms: 130,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from_static(&[0, 0, 0, 1, 0x21, 0x9a, 0x00, 0x01]),
        }
        .to_ws_binary();
        assert!(dec.decode_ws_binary(&fake_delta_wire).unwrap().is_none());
        assert_eq!(dec.frames_dropped(), 1);

        // 3. Subsequent IDR decodes cleanly with hardware VideoToolbox on macOS.
        let idr_wire = FramePacket {
            seq: 4,
            timestamp_ms: 140,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: true,
            width: 128,
            height: 128,
            payload: Bytes::from(idr_bytes),
        }
        .to_ws_binary();
        let f1 = dec.decode_ws_binary(&idr_wire).unwrap().expect("idr frame");
        assert_eq!((f1.width, f1.height), (128, 128));
        #[cfg(target_os = "macos")]
        assert_eq!(f1.backend, DecoderBackendKind::VideoToolboxHardware);

        // 4. Malformed wire payload increments frames_dropped without panicking.
        assert!(dec.decode_ws_binary(&[0xFF]).is_err());
        assert_eq!(dec.frames_dropped(), 2);
    }

    #[test]
    fn split_annex_b_handles_extended_zero_start_codes_and_trailing_padding() {
        let stream = [
            0, 0, 0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, // 5-zero start code + SPS
            0, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, // 4-zero start code + PPS
            0, 0, 1, 0x65, 0x88, 0x84, // 3-byte start code + IDR
        ];
        let nals = split_annex_b_nals(&stream);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x67, 0x42, 0x00, 0x1e]);
        assert_eq!(nals[1], &[0x68, 0xce, 0x38, 0x80]);
        assert_eq!(nals[2], &[0x65, 0x88, 0x84]);
        assert_eq!(nal_type(nals[0]), Some(7));
        assert_eq!(nal_type(nals[1]), Some(8));
        assert_eq!(nal_type(nals[2]), Some(5));
        assert!(is_vcl_nal(nals[2]));
        assert!(!is_vcl_nal(nals[0]));
        assert!(!is_vcl_nal(nals[1]));
    }

    #[test]
    fn videotoolbox_survives_sei_aud_and_corrupted_p_frame_and_recovers_on_next_idr() {
        let (cfg_bytes, idr_bytes) = encode_synthetic_h264_annex_b(128, 128);
        let cfg_wire = FramePacket {
            seq: 1,
            timestamp_ms: 100,
            codec: VideoCodecKind::H264,
            is_config: true,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from(cfg_bytes),
        }
        .to_ws_binary();
        let idr_wire = FramePacket {
            seq: 2,
            timestamp_ms: 116,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: true,
            width: 128,
            height: 128,
            payload: Bytes::from(idr_bytes.clone()),
        }
        .to_ws_binary();

        let mut dec = FrameDecoder::new();
        assert!(dec.decode_ws_binary(&cfg_wire).unwrap().is_none());
        let f1 = dec.decode_ws_binary(&idr_wire).unwrap().expect("first IDR");
        #[cfg(target_os = "macos")]
        {
            assert_eq!(f1.backend, DecoderBackendKind::VideoToolboxHardware);
            assert_eq!(f1.pixel_format, FramePixelFormat::Bgra8);
            // Verify opaque alpha on hardware 32BGRA output.
            assert_eq!(f1.rgba[3], 255);
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(f1.backend, DecoderBackendKind::OpenH264Software);
            assert_eq!(f1.pixel_format, FramePixelFormat::Rgba8);
        }

        // SEI-only (type 6) + AUD-only (type 9) packet MUST be ignored without failing or
        // disabling hardware VideoToolbox.
        let sei_aud_wire = FramePacket {
            seq: 3,
            timestamp_ms: 132,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from_static(&[
                0, 0, 0, 1, 0x09, 0x10, // AUD
                0, 0, 0, 1, 0x06, 0x05, 0x01, 0xaa, 0x80, // SEI
            ]),
        }
        .to_ws_binary();
        assert!(dec.decode_ws_binary(&sei_aud_wire).unwrap().is_none());

        // Corrupted P-frame after simulated broadcast lag MUST NOT permanently disable
        // VideoToolbox; decoder resets cleanly and waits for the next IDR keyframe.
        let bad_p_wire = FramePacket {
            seq: 4,
            timestamp_ms: 148,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from_static(&[0, 0, 0, 1, 0x41, 0xff, 0xfe, 0xfd, 0x00, 0x12]),
        }
        .to_ws_binary();
        let _ = dec.decode_ws_binary(&bad_p_wire);

        // Next IDR (even if upstream marked kind=3 without keyframe bit!) recovers on hardware VT.
        let idr_as_delta_wire = FramePacket {
            seq: 5,
            timestamp_ms: 164,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from(idr_bytes),
        }
        .to_ws_binary();
        let f2 = dec
            .decode_ws_binary(&idr_as_delta_wire)
            .unwrap()
            .expect("recovered IDR");
        assert_eq!((f2.width, f2.height), (128, 128));
        #[cfg(target_os = "macos")]
        assert_eq!(
            f2.backend,
            DecoderBackendKind::VideoToolboxHardware,
            "transient P-frame error must NEVER permanently demote macOS to OpenH264"
        );

        // Reference-only catch-up decode (`skip_output = true`) returns Ok(None) cleanly and
        // preserves hardware decode for the subsequent visible frame.
        assert!(
            dec.decode_ws_binary_options(&idr_wire, true)
                .unwrap()
                .is_none()
        );
        let f3 = dec
            .decode_ws_binary_options(&idr_wire, false)
            .unwrap()
            .expect("post-skip visible frame");
        assert_eq!((f3.width, f3.height), (128, 128));
        #[cfg(target_os = "macos")]
        assert_eq!(f3.backend, DecoderBackendKind::VideoToolboxHardware);

        // Verify channel order parity between VideoToolbox (BGRA) and OpenH264 (RGBA).
        let mut sw = FrameDecoder::new_software_only();
        assert!(sw.decode_ws_binary(&cfg_wire).unwrap().is_none());
        let sw_frame = sw.decode_ws_binary(&idr_wire).unwrap().expect("sw frame");
        assert_eq!(sw_frame.pixel_format, FramePixelFormat::Rgba8);
        #[cfg(target_os = "macos")]
        {
            // Sample center pixel: VideoToolbox BGRA [B, G, R, 255] vs OpenH264 RGBA [R, G, B, 255].
            let idx = (64 * 128 + 64) * 4;
            let (vt_b, vt_g, vt_r, vt_a) = (
                f3.rgba[idx] as i32,
                f3.rgba[idx + 1] as i32,
                f3.rgba[idx + 2] as i32,
                f3.rgba[idx + 3],
            );
            let (sw_r, sw_g, sw_b, sw_a) = (
                sw_frame.rgba[idx] as i32,
                sw_frame.rgba[idx + 1] as i32,
                sw_frame.rgba[idx + 2] as i32,
                sw_frame.rgba[idx + 3],
            );
            assert_eq!(vt_a, 255);
            assert_eq!(sw_a, 255);
            assert!(
                (vt_r - sw_r).abs() <= 20 && (vt_g - sw_g).abs() <= 20 && (vt_b - sw_b).abs() <= 20,
                "VT BGRA ({vt_r},{vt_g},{vt_b}) must match OpenH264 RGBA ({sw_r},{sw_g},{sw_b})"
            );
        }
    }

    #[test]
    fn pixel_buffer_pool_reuses_backing_allocation_across_consecutive_frames() {
        let (cfg_bytes, idr_bytes) = encode_synthetic_h264_annex_b(128, 128);
        let cfg_wire = FramePacket {
            seq: 1,
            timestamp_ms: 100,
            codec: VideoCodecKind::H264,
            is_config: true,
            is_keyframe: false,
            width: 128,
            height: 128,
            payload: Bytes::from(cfg_bytes),
        }
        .to_ws_binary();
        let idr_wire = FramePacket {
            seq: 2,
            timestamp_ms: 116,
            codec: VideoCodecKind::H264,
            is_config: false,
            is_keyframe: true,
            width: 128,
            height: 128,
            payload: Bytes::from(idr_bytes),
        }
        .to_ws_binary();

        let mut dec = FrameDecoder::new();
        assert!(dec.decode_ws_binary(&cfg_wire).unwrap().is_none());

        let f1 = dec.decode_ws_binary(&idr_wire).unwrap().expect("frame 1");
        let ptr1 = f1.rgba.as_ptr() as usize;
        assert_eq!(dec.pixel_pool.len(), 0);
        drop(f1);
        assert_eq!(
            dec.pixel_pool.len(),
            1,
            "dropping DecodedFrame must recycle its buffer into the pool"
        );

        let f2 = dec.decode_ws_binary(&idr_wire).unwrap().expect("frame 2");
        let ptr2 = f2.rgba.as_ptr() as usize;
        assert_eq!(
            ptr1, ptr2,
            "consecutive frame decode MUST reuse the pooled backing allocation without realloc/bzero"
        );
        drop(f2);
        assert_eq!(dec.pixel_pool.len(), 1);
    }
}
