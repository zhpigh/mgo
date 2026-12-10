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
use serde::Serialize;
use std::time::Instant;
#[cfg(target_os = "macos")]
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DecoderBackendKind {
    VideoToolboxHardware,
    OpenH264Software,
    Png,
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub seq: u32,
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub backend: DecoderBackendKind,
    pub decode_us: u64,
}

type DecodedPlane = (u32, u32, Vec<u8>, DecoderBackendKind);

/// Splits an Annex-B byte stream into individual NAL payloads (without start codes).
pub fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    if starts.is_empty() {
        return if data.is_empty() {
            Vec::new()
        } else {
            vec![data]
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
            nals.push(&data[payload_start..payload_end]);
        }
    }
    nals
}

/// Returns the H.264 NAL unit type (`nal[0] & 0x1F`).
pub fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|b| b & 0x1F)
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

pub struct FrameDecoder {
    sps_pps_annex_b: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    #[cfg(target_os = "macos")]
    vt: Option<VideoToolboxDecoder>,
    #[cfg(target_os = "macos")]
    vt_disabled: bool,
    sw: Option<OpenH264Decoder>,
    sw_primed: bool,
    h264_seen_keyframe: bool,
    latency_ms: LatencyTracker,
    last_backend: Option<DecoderBackendKind>,
    frames_decoded: u64,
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
            sps: None,
            pps: None,
            #[cfg(target_os = "macos")]
            vt: Some(VideoToolboxDecoder::new()),
            #[cfg(target_os = "macos")]
            vt_disabled: false,
            sw: None,
            sw_primed: false,
            h264_seen_keyframe: false,
            latency_ms: LatencyTracker::new(256),
            last_backend: None,
            frames_decoded: 0,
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
        self.sps.is_some() && self.pps.is_some()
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
        let mut updated = false;
        for nal in &nals {
            match nal_type(nal) {
                Some(7) if self.sps.as_deref() != Some(*nal) => {
                    self.sps = Some(nal.to_vec());
                    updated = true;
                }
                Some(8) if self.pps.as_deref() != Some(*nal) => {
                    self.pps = Some(nal.to_vec());
                    updated = true;
                }
                _ => {}
            }
        }
        if updated && let (Some(sps), Some(pps)) = (&self.sps, &self.pps) {
            let mut annex_b = Vec::with_capacity(sps.len() + pps.len() + 8);
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(sps);
            annex_b.extend_from_slice(&[0, 0, 0, 1]);
            annex_b.extend_from_slice(pps);
            self.sps_pps_annex_b = Some(annex_b);
            self.sw_primed = false;
            self.h264_seen_keyframe = false;

            // Eagerly warm up Apple VideoToolbox session on SPS/PPS config arrival so
            // the first IDR frame decodes with steady-state sub-millisecond hardware latency.
            #[cfg(target_os = "macos")]
            if !self.vt_disabled
                && let Some(vt) = self.vt.as_mut()
                && let Err(err) = vt.configure(sps, pps)
            {
                warn!(error = %err, "VideoToolbox session pre-warm failed; falling back to OpenH264");
                self.vt_disabled = true;
                self.vt = None;
            }
        }
    }

    /// Decodes a raw `mgo-daemon` WebSocket binary frame (`[kind][seq][ts][payload]`).
    pub fn decode_ws_binary(&mut self, data: &[u8]) -> Result<Option<DecodedFrame>, String> {
        let (kind, seq, ts_ms, payload) = FramePacket::parse_ws_binary(data)?;
        let t0 = Instant::now();

        let decoded = match kind {
            1 => {
                // H.264 Annex-B config (SPS/PPS)
                self.ingest_parameter_sets(payload);
                return Ok(None);
            }
            2 => {
                // H.264 Annex-B IDR keyframe
                self.ingest_parameter_sets(payload);
                if !self.has_parameter_sets() {
                    return Ok(None);
                }
                let frame = self.decode_h264(payload, true)?;
                if frame.is_some() {
                    self.h264_seen_keyframe = true;
                }
                frame
            }
            3 => {
                // H.264 Annex-B delta frame: never feed unreferenced P-frames before an IDR
                // keyframe arrives, which would error out VideoToolbox hardware decode.
                self.ingest_parameter_sets(payload);
                if !self.has_parameter_sets() || !self.h264_seen_keyframe {
                    return Ok(None);
                }
                self.decode_h264(payload, false)?
            }
            4 => {
                // PNG frame
                let RgbaFrame {
                    width,
                    height,
                    rgba,
                    ..
                } = decode_png_to_rgba(payload, ts_ms)?;
                Some((width, height, rgba, DecoderBackendKind::Png))
            }
            other => return Err(format!("unsupported ws binary frame kind: {other}")),
        };

        let Some((width, height, rgba, backend)) = decoded else {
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
            backend,
            decode_us,
        }))
    }

    fn decode_h264(
        &mut self,
        payload: &[u8],
        is_keyframe: bool,
    ) -> Result<Option<DecodedPlane>, String> {
        #[cfg(target_os = "macos")]
        if !self.vt_disabled
            && let (Some(sps), Some(pps)) = (self.sps.clone(), self.pps.clone())
            && let Some(vt) = self.vt.as_mut()
        {
            match vt.configure(&sps, &pps) {
                Ok(()) => {
                    let vcl_nals: Vec<&[u8]> = split_annex_b_nals(payload)
                        .into_iter()
                        .filter(|n| !matches!(nal_type(n), Some(7) | Some(8)))
                        .collect();
                    if vcl_nals.is_empty() {
                        return Ok(None);
                    }
                    let avcc = nals_to_avcc(&vcl_nals);
                    match vt.decode_avcc(&avcc) {
                        Ok(Some((w, h, rgba))) => {
                            return Ok(Some((
                                w,
                                h,
                                rgba,
                                DecoderBackendKind::VideoToolboxHardware,
                            )));
                        }
                        Ok(None) => return Ok(None),
                        Err(err) => {
                            warn!(error = %err, "VideoToolbox H.264 decode failed; falling back to OpenH264");
                            self.vt_disabled = true;
                            self.vt = None;
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "VideoToolbox session init failed; falling back to OpenH264");
                    self.vt_disabled = true;
                    self.vt = None;
                }
            }
        }

        self.decode_openh264(payload, is_keyframe)
    }

    fn decode_openh264(
        &mut self,
        payload: &[u8],
        is_keyframe: bool,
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
        let mut last_rgba: Option<(u32, u32, Vec<u8>)> = None;

        // OpenH264 decodes Annex-B access units directly; feed NAL-by-NAL with start codes.
        for nal in split_annex_b_nals(&input) {
            let mut unit = Vec::with_capacity(4 + nal.len());
            unit.extend_from_slice(&[0, 0, 0, 1]);
            unit.extend_from_slice(nal);
            match dec.decode(&unit) {
                Ok(Some(yuv)) => {
                    let (w, h) = yuv.dimensions();
                    let mut rgba = vec![0u8; w * h * 4];
                    yuv.write_rgba8(&mut rgba);
                    last_rgba = Some((w as u32, h as u32, rgba));
                }
                Ok(None) => {}
                Err(err) => return Err(format!("openh264 decode: {err}")),
            }
        }

        Ok(last_rgba.map(|(w, h, rgba)| (w, h, rgba, DecoderBackendKind::OpenH264Software)))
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

    #[test]
    fn real_h264_annex_b_decode_produces_rgba_under_20ms() {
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
        assert!(hw_first.decode_ws_binary(&cfg_wire).unwrap().is_none());
        let mut last_hw_us = u64::MAX;
        for _ in 0..4 {
            let frame = hw_first
                .decode_ws_binary(&idr_wire)
                .expect("h264 decode ok")
                .expect("produced decoded frame");
            assert_eq!((frame.width, frame.height), (128, 128));
            assert_eq!(frame.rgba.len(), 128 * 128 * 4);
            assert!(frame.rgba.iter().any(|&b| b > 0));
            #[cfg(target_os = "macos")]
            assert_eq!(frame.backend, DecoderBackendKind::VideoToolboxHardware);
            last_hw_us = frame.decode_us;
        }
        assert!(
            last_hw_us < 20_000,
            "expected steady-state H.264 decode < 20ms, got {last_hw_us}us"
        );

        // 2. Explicit cross-platform OpenH264 software fallback path
        let mut sw = FrameDecoder::new_software_only();
        assert!(sw.decode_ws_binary(&cfg_wire).unwrap().is_none());
        let mut last_sw_us = u64::MAX;
        for _ in 0..4 {
            let sw_frame = sw
                .decode_ws_binary(&idr_wire)
                .expect("sw h264 decode ok")
                .expect("sw produced decoded frame");
            assert_eq!((sw_frame.width, sw_frame.height), (128, 128));
            assert_eq!(sw_frame.rgba.len(), 128 * 128 * 4);
            assert_eq!(sw_frame.backend, DecoderBackendKind::OpenH264Software);
            last_sw_us = sw_frame.decode_us;
        }
        assert!(
            last_sw_us < 20_000,
            "expected steady-state OpenH264 decode < 20ms, got {last_sw_us}us"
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
    }
}
