use crate::domain::{EffectEvidence, EffectVerdict, RgbaFrame};
use std::collections::VecDeque;
use std::io::Cursor;

pub const DEFAULT_IGNORE_TOP_ROWS: u32 = 24;
pub const DEFAULT_IGNORE_BOTTOM_ROWS: u32 = 20;
pub const DEFAULT_IGNORE_TOP_PERCENT: u8 = 6;
pub const DEFAULT_IGNORE_BOTTOM_PERCENT: u8 = 4;

#[derive(Debug, Clone)]
pub struct EffectVerifyConfig {
    pub max_freshness_ms: u64,
    pub ignore_top_rows: u32,
    pub ignore_bottom_rows: u32,
    pub ignore_top_percent: u8,
    pub ignore_bottom_percent: u8,
    pub pixel_diff_threshold: u8,
    pub min_cluster_pixels: usize,
}

impl Default for EffectVerifyConfig {
    fn default() -> Self {
        Self {
            max_freshness_ms: 2_000,
            ignore_top_rows: DEFAULT_IGNORE_TOP_ROWS,
            ignore_bottom_rows: DEFAULT_IGNORE_BOTTOM_ROWS,
            ignore_top_percent: DEFAULT_IGNORE_TOP_PERCENT,
            ignore_bottom_percent: DEFAULT_IGNORE_BOTTOM_PERCENT,
            pixel_diff_threshold: 16,
            min_cluster_pixels: 24,
        }
    }
}

impl EffectVerifyConfig {
    /// Computes effective `(top_rows, bottom_rows)` ignore bands for a frame of `height` pixels.
    ///
    /// By default, uses proportional masking (`max(24, height * 6 / 100)` top for modern 3x status
    /// bars / notches / Dynamic Island, and `max(20, height * 4 / 100)` bottom for the home
    /// indicator). Explicit custom `ignore_top_rows` / `ignore_bottom_rows` overrides (such as `0`
    /// or a fixed pixel height) are respected directly unless a custom percentage is also set.
    pub fn effective_ignore_bands(&self, height: u32) -> (u32, u32) {
        let top = if self.ignore_top_rows == DEFAULT_IGNORE_TOP_ROWS
            || self.ignore_top_percent != DEFAULT_IGNORE_TOP_PERCENT
        {
            let proportional = (height as u64 * self.ignore_top_percent as u64 / 100) as u32;
            self.ignore_top_rows.max(proportional)
        } else {
            self.ignore_top_rows
        };
        let bottom = if self.ignore_bottom_rows == DEFAULT_IGNORE_BOTTOM_ROWS
            || self.ignore_bottom_percent != DEFAULT_IGNORE_BOTTOM_PERCENT
        {
            let proportional = (height as u64 * self.ignore_bottom_percent as u64 / 100) as u32;
            self.ignore_bottom_rows.max(proportional)
        } else {
            self.ignore_bottom_rows
        };
        (top.min(height), bottom.min(height))
    }
}

/// 4-layer action effect verifier over before/after RGBA frames:
/// 1. Pre-action freshness budget check
/// 2. Proportional row-level ignore mask (excludes top/bottom status-bar & home-indicator bands so clock ticks never false-positive)
/// 3. Connected change-cluster detection with bounding box
/// 4. Causal attribution -> `Confirmed | Unchanged | Ambiguous | Skipped`
pub fn verify_frame_effect(
    before: &RgbaFrame,
    after: &RgbaFrame,
    action_started_ms: u64,
    cfg: &EffectVerifyConfig,
) -> EffectEvidence {
    let before_age_ms = action_started_ms.saturating_sub(before.captured_at_ms);
    let (ignored_top_rows, ignored_bottom_rows) = cfg.effective_ignore_bands(before.height);

    if before_age_ms > cfg.max_freshness_ms {
        return EffectEvidence {
            verdict: EffectVerdict::Ambiguous,
            before_age_ms,
            changed_pixels: 0,
            cluster_pixels: 0,
            cluster_bbox: None,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: format!(
                "pre-action frame stale ({before_age_ms}ms > {}ms)",
                cfg.max_freshness_ms
            ),
        };
    }

    if before.width != after.width || before.height != after.height {
        return EffectEvidence {
            verdict: EffectVerdict::Confirmed,
            before_age_ms,
            changed_pixels: (after.width as usize).saturating_mul(after.height as usize),
            cluster_pixels: (after.width as usize).saturating_mul(after.height as usize),
            cluster_bbox: Some([
                0,
                0,
                after.width.saturating_sub(1),
                after.height.saturating_sub(1),
            ]),
            ignored_top_rows,
            ignored_bottom_rows,
            reason: "frame dimensions changed (orientation/window resize)".to_string(),
        };
    }

    let expected_len = (before.width as usize)
        .saturating_mul(before.height as usize)
        .saturating_mul(4);
    if before.rgba.len() != expected_len || after.rgba.len() != expected_len {
        return EffectEvidence {
            verdict: EffectVerdict::Ambiguous,
            before_age_ms,
            changed_pixels: 0,
            cluster_pixels: 0,
            cluster_bbox: None,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: "RGBA buffer size mismatch".to_string(),
        };
    }

    let w = before.width as usize;
    let h = before.height as usize;
    let y_start = (ignored_top_rows as usize).min(h);
    let y_end = h.saturating_sub(ignored_bottom_rows as usize).max(y_start);
    let active_h = y_end - y_start;
    let thresh = cfg.pixel_diff_threshold as i16;

    if w == 0 || active_h == 0 {
        return EffectEvidence {
            verdict: EffectVerdict::Unchanged,
            before_age_ms,
            changed_pixels: 0,
            cluster_pixels: 0,
            cluster_bbox: None,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: "no pixel change detected outside status-bar allowlist".to_string(),
        };
    }

    // Allocate diff mask only for the active body band (`active_h * w`) and track
    // tight changed bounding coordinates so BFS skips unchanged screen regions.
    let mut mask = vec![false; active_h * w];
    let mut changed_pixels = 0usize;
    let mut min_cy = active_h;
    let mut max_cy = 0usize;
    let mut min_cx = w;
    let mut max_cx = 0usize;
    let row_bytes = w * 4;

    for rel_y in 0..active_h {
        let byte_start = (y_start + rel_y) * row_bytes;
        let byte_end = byte_start + row_bytes;
        let b_row = &before.rgba[byte_start..byte_end];
        let a_row = &after.rgba[byte_start..byte_end];
        if b_row == a_row {
            continue;
        }
        let mask_row = &mut mask[rel_y * w..(rel_y + 1) * w];
        for (x, mask_slot) in mask_row.iter_mut().enumerate() {
            let p_idx = x * 4;
            let dr = (b_row[p_idx] as i16 - a_row[p_idx] as i16).abs();
            let dg = (b_row[p_idx + 1] as i16 - a_row[p_idx + 1] as i16).abs();
            let db = (b_row[p_idx + 2] as i16 - a_row[p_idx + 2] as i16).abs();
            if dr >= thresh || dg >= thresh || db >= thresh {
                *mask_slot = true;
                changed_pixels += 1;
                if rel_y < min_cy {
                    min_cy = rel_y;
                }
                if rel_y > max_cy {
                    max_cy = rel_y;
                }
                if x < min_cx {
                    min_cx = x;
                }
                if x > max_cx {
                    max_cx = x;
                }
            }
        }
    }

    if changed_pixels == 0 {
        return EffectEvidence {
            verdict: EffectVerdict::Unchanged,
            before_age_ms,
            changed_pixels: 0,
            cluster_pixels: 0,
            cluster_bbox: None,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: "no pixel change detected outside status-bar allowlist".to_string(),
        };
    }

    // 4-connected BFS clearing `mask` in-place (zero extra `visited` buffer) over the
    // tight changed bounding region to find the largest contiguous change cluster.
    let mut best_count = 0usize;
    let mut best_bbox: Option<[u32; 4]> = None;
    let mut queue = VecDeque::new();

    for rel_y in min_cy..=max_cy {
        for x in min_cx..=max_cx {
            let idx = rel_y * w + x;
            if !mask[idx] {
                continue;
            }
            mask[idx] = false;
            queue.push_back((x, rel_y));
            let mut count = 0usize;
            let mut min_x = x as u32;
            let mut min_y = (y_start + rel_y) as u32;
            let mut max_x = x as u32;
            let mut max_y = (y_start + rel_y) as u32;

            while let Some((cx, cy)) = queue.pop_front() {
                count += 1;
                let abs_y = (y_start + cy) as u32;
                min_x = min_x.min(cx as u32);
                min_y = min_y.min(abs_y);
                max_x = max_x.max(cx as u32);
                max_y = max_y.max(abs_y);

                if cx > 0 {
                    let nidx = cy * w + (cx - 1);
                    if mask[nidx] {
                        mask[nidx] = false;
                        queue.push_back((cx - 1, cy));
                    }
                }
                if cx + 1 < w {
                    let nidx = cy * w + (cx + 1);
                    if mask[nidx] {
                        mask[nidx] = false;
                        queue.push_back((cx + 1, cy));
                    }
                }
                if cy > 0 {
                    let nidx = (cy - 1) * w + cx;
                    if mask[nidx] {
                        mask[nidx] = false;
                        queue.push_back((cx, cy - 1));
                    }
                }
                if cy + 1 < active_h {
                    let nidx = (cy + 1) * w + cx;
                    if mask[nidx] {
                        mask[nidx] = false;
                        queue.push_back((cx, cy + 1));
                    }
                }
            }

            if count > best_count {
                best_count = count;
                best_bbox = Some([min_x, min_y, max_x, max_y]);
            }
        }
    }

    if best_count >= cfg.min_cluster_pixels {
        EffectEvidence {
            verdict: EffectVerdict::Confirmed,
            before_age_ms,
            changed_pixels,
            cluster_pixels: best_count,
            cluster_bbox: best_bbox,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: format!(
                "confirmed visual cluster of {best_count} pixels (total changed {changed_pixels})"
            ),
        }
    } else {
        EffectEvidence {
            verdict: EffectVerdict::Ambiguous,
            before_age_ms,
            changed_pixels,
            cluster_pixels: best_count,
            cluster_bbox: best_bbox,
            ignored_top_rows,
            ignored_bottom_rows,
            reason: format!(
                "largest change cluster {best_count}px below minimum {}px",
                cfg.min_cluster_pixels
            ),
        }
    }
}

pub fn encode_rgba_to_png(frame: &RgbaFrame) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("png header error: {e}"))?;
        writer
            .write_image_data(&frame.rgba)
            .map_err(|e| format!("png write error: {e}"))?;
    }
    Ok(out)
}

pub fn decode_png_to_rgba(png_bytes: &[u8], captured_at_ms: u64) -> Result<RgbaFrame, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("png decode info error: {e}"))?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png decode frame error: {e}"))?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for px in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        other => return Err(format!("unsupported decoded png color type: {other:?}")),
    };
    Ok(RgbaFrame {
        width: info.width,
        height: info.height,
        captured_at_ms,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank(w: u32, h: u32, ts: u64) -> RgbaFrame {
        RgbaFrame {
            width: w,
            height: h,
            captured_at_ms: ts,
            rgba: vec![20; (w * h * 4) as usize],
        }
    }

    #[test]
    fn ignores_status_bar_clock_ticks_and_confirms_content_cluster() {
        let cfg = EffectVerifyConfig::default();
        let before = blank(120, 200, 1000);
        let mut after_clock = blank(120, 200, 1050);
        // Mutate top status bar rows 0..20 only -> must be Unchanged
        for y in 0..20 {
            for x in 0..40 {
                let idx = ((y * 120 + x) * 4) as usize;
                after_clock.rgba[idx] = 250;
            }
        }
        let ev1 = verify_frame_effect(&before, &after_clock, 1010, &cfg);
        assert_eq!(ev1.verdict, EffectVerdict::Unchanged);

        // Mutate 10x10 cluster inside body -> Confirmed
        let mut after_tap = blank(120, 200, 1060);
        for y in 60..70 {
            for x in 30..40 {
                let idx = ((y * 120 + x) * 4) as usize;
                after_tap.rgba[idx] = 240;
            }
        }
        let ev2 = verify_frame_effect(&before, &after_tap, 1010, &cfg);
        assert_eq!(ev2.verdict, EffectVerdict::Confirmed);
        assert_eq!(ev2.cluster_pixels, 100);
        assert_eq!(ev2.cluster_bbox, Some([30, 60, 39, 69]));
    }

    #[test]
    fn stale_pre_action_frame_is_ambiguous() {
        let cfg = EffectVerifyConfig {
            max_freshness_ms: 500,
            ..Default::default()
        };
        let before = blank(100, 100, 1000);
        let after = blank(100, 100, 2000);
        let ev = verify_frame_effect(&before, &after, 2000, &cfg);
        assert_eq!(ev.verdict, EffectVerdict::Ambiguous);
    }

    #[test]
    fn png_roundtrip() {
        let frame = blank(32, 32, 1234);
        let png = encode_rgba_to_png(&frame).unwrap();
        let decoded = decode_png_to_rgba(&png, 1234).unwrap();
        assert_eq!(decoded.width, 32);
        assert_eq!(decoded.height, 32);
        assert_eq!(decoded.rgba, frame.rgba);
    }

    #[test]
    fn proportional_masking_ignores_clock_tick_at_row_80_on_1080x2400_and_confirms_body_change() {
        let cfg = EffectVerifyConfig::default();
        assert_eq!(cfg.effective_ignore_bands(2400), (144, 96));

        let before = blank(1080, 2400, 1000);

        // Clock-tick change at row 80..100 (modern 3x status bar / Dynamic Island zone) -> Unchanged
        let mut after_clock = before.clone();
        after_clock.captured_at_ms = 1050;
        for y in 80..100 {
            for x in 60..140 {
                let idx = ((y * 1080 + x) * 4) as usize;
                after_clock.rgba[idx] = 250;
            }
        }
        let ev_clock = verify_frame_effect(&before, &after_clock, 1010, &cfg);
        assert_eq!(ev_clock.verdict, EffectVerdict::Unchanged);
        assert_eq!(ev_clock.changed_pixels, 0);
        assert_eq!(ev_clock.ignored_top_rows, 144);
        assert_eq!(ev_clock.ignored_bottom_rows, 96);

        // Home-indicator change in bottom 4% band (rows 2320..2360) -> Unchanged
        let mut after_home_bar = before.clone();
        after_home_bar.captured_at_ms = 1055;
        for y in 2320..2360 {
            for x in 400..680 {
                let idx = ((y * 1080 + x) * 4) as usize;
                after_home_bar.rgba[idx] = 240;
            }
        }
        let ev_home = verify_frame_effect(&before, &after_home_bar, 1010, &cfg);
        assert_eq!(ev_home.verdict, EffectVerdict::Unchanged);

        // Real app button/page change below status bar (rows 400..410) -> Confirmed
        let mut after_button = before.clone();
        after_button.captured_at_ms = 1060;
        for y in 400..410 {
            for x in 200..210 {
                let idx = ((y * 1080 + x) * 4) as usize;
                after_button.rgba[idx] = 245;
            }
        }
        let ev_btn = verify_frame_effect(&before, &after_button, 1010, &cfg);
        assert_eq!(ev_btn.verdict, EffectVerdict::Confirmed);
        assert_eq!(ev_btn.cluster_pixels, 100);
        assert_eq!(ev_btn.cluster_bbox, Some([200, 400, 209, 409]));
        assert_eq!(ev_btn.ignored_top_rows, 144);
        assert_eq!(ev_btn.ignored_bottom_rows, 96);
    }

    #[test]
    fn custom_verifier_config_overrides_are_respected() {
        let before = blank(1080, 2400, 1000);
        let mut after_row80 = before.clone();
        after_row80.captured_at_ms = 1050;
        for y in 80..90 {
            for x in 50..60 {
                let idx = ((y * 1080 + x) * 4) as usize;
                after_row80.rgba[idx] = 250;
            }
        }

        // Explicit zero-band override disables proportional masking so row 80 is confirmed.
        let zero_cfg = EffectVerifyConfig {
            ignore_top_rows: 0,
            ignore_bottom_rows: 0,
            ..Default::default()
        };
        assert_eq!(zero_cfg.effective_ignore_bands(2400), (0, 0));
        let ev_zero = verify_frame_effect(&before, &after_row80, 1010, &zero_cfg);
        assert_eq!(ev_zero.verdict, EffectVerdict::Confirmed);
        assert_eq!(ev_zero.ignored_top_rows, 0);
        assert_eq!(ev_zero.ignored_bottom_rows, 0);

        // Explicit 50px override respects 50px instead of 6% (144px).
        let custom_px_cfg = EffectVerifyConfig {
            ignore_top_rows: 50,
            ignore_bottom_rows: 10,
            ..Default::default()
        };
        assert_eq!(custom_px_cfg.effective_ignore_bands(2400), (50, 10));
        let ev_px = verify_frame_effect(&before, &after_row80, 1010, &custom_px_cfg);
        assert_eq!(ev_px.verdict, EffectVerdict::Confirmed);
        assert_eq!(ev_px.ignored_top_rows, 50);

        // Explicit custom percentage override scales proportionally.
        let custom_pct_cfg = EffectVerifyConfig {
            ignore_top_percent: 10,
            ignore_bottom_percent: 5,
            ..Default::default()
        };
        assert_eq!(custom_pct_cfg.effective_ignore_bands(1000), (100, 50));
    }
}
