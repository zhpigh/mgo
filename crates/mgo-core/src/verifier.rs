use crate::domain::{EffectEvidence, EffectVerdict, RgbaFrame};
use std::collections::VecDeque;
use std::io::Cursor;

#[derive(Debug, Clone)]
pub struct EffectVerifyConfig {
    pub max_freshness_ms: u64,
    pub ignore_top_rows: u32,
    pub ignore_bottom_rows: u32,
    pub pixel_diff_threshold: u8,
    pub min_cluster_pixels: usize,
}

impl Default for EffectVerifyConfig {
    fn default() -> Self {
        Self {
            max_freshness_ms: 2_000,
            ignore_top_rows: 24,
            ignore_bottom_rows: 20,
            pixel_diff_threshold: 16,
            min_cluster_pixels: 24,
        }
    }
}

/// 4-layer action effect verifier over before/after RGBA frames:
/// 1. Pre-action freshness budget check
/// 2. Row-level ignore mask (excludes top/bottom status-bar rows so clock ticks never false-positive)
/// 3. Connected change-cluster detection with bounding box
/// 4. Causal attribution -> `Confirmed | Unchanged | Ambiguous | Skipped`
pub fn verify_frame_effect(
    before: &RgbaFrame,
    after: &RgbaFrame,
    action_started_ms: u64,
    cfg: &EffectVerifyConfig,
) -> EffectEvidence {
    let before_age_ms = action_started_ms.saturating_sub(before.captured_at_ms);
    if before_age_ms > cfg.max_freshness_ms {
        return EffectEvidence {
            verdict: EffectVerdict::Ambiguous,
            before_age_ms,
            changed_pixels: 0,
            cluster_pixels: 0,
            cluster_bbox: None,
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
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
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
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
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
            reason: "RGBA buffer size mismatch".to_string(),
        };
    }

    let w = before.width as usize;
    let h = before.height as usize;
    let y_start = (cfg.ignore_top_rows as usize).min(h);
    let y_end = h
        .saturating_sub(cfg.ignore_bottom_rows as usize)
        .max(y_start);
    let thresh = cfg.pixel_diff_threshold as i16;

    let mut mask = vec![false; w * h];
    let mut changed_pixels = 0usize;

    for y in y_start..y_end {
        let row_offset = y * w;
        for x in 0..w {
            let p_idx = (row_offset + x) * 4;
            let dr = (before.rgba[p_idx] as i16 - after.rgba[p_idx] as i16).abs();
            let dg = (before.rgba[p_idx + 1] as i16 - after.rgba[p_idx + 1] as i16).abs();
            let db = (before.rgba[p_idx + 2] as i16 - after.rgba[p_idx + 2] as i16).abs();
            if dr >= thresh || dg >= thresh || db >= thresh {
                mask[row_offset + x] = true;
                changed_pixels += 1;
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
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
            reason: "no pixel change detected outside status-bar allowlist".to_string(),
        };
    }

    // 4-connected BFS to find largest contiguous change cluster and its bounding box.
    let mut visited = vec![false; w * h];
    let mut best_count = 0usize;
    let mut best_bbox: Option<[u32; 4]> = None;
    let mut queue = VecDeque::new();

    for y in y_start..y_end {
        for x in 0..w {
            let idx = y * w + x;
            if !mask[idx] || visited[idx] {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));
            let mut count = 0usize;
            let mut min_x = x as u32;
            let mut min_y = y as u32;
            let mut max_x = x as u32;
            let mut max_y = y as u32;

            while let Some((cx, cy)) = queue.pop_front() {
                count += 1;
                min_x = min_x.min(cx as u32);
                min_y = min_y.min(cy as u32);
                max_x = max_x.max(cx as u32);
                max_y = max_y.max(cy as u32);

                let neighbors = [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < w && ny >= y_start && ny < y_end {
                        let nidx = ny * w + nx;
                        if mask[nidx] && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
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
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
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
            ignored_top_rows: cfg.ignore_top_rows,
            ignored_bottom_rows: cfg.ignore_bottom_rows,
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
}
