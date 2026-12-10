/// Responsive multi-device tile layout and HiDPI-aware coordinate mapping.
///
/// Supports 1 to 15+ concurrent floating phone/desktop bezels in a minimalist
/// macOS iPhone Mirroring side-by-side grid, preserving each device's exact aspect
/// ratio and mapping physical/logical cursor coordinates cleanly to device pixels.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

#[derive(Debug, Clone)]
pub struct TileSpec {
    pub device_id: String,
    pub device_width: u32,
    pub device_height: u32,
    pub is_desktop: bool,
}

#[derive(Debug, Clone)]
pub struct TileLayout {
    pub device_id: String,
    pub bezel_rect: Rect,
    pub screen_rect: Rect,
    pub pill_rect: Rect,
    pub bezel_radius: f32,
    pub screen_radius: f32,
    pub device_width: u32,
    pub device_height: u32,
    pub is_desktop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileHit {
    pub device_id: String,
    pub device_x: i32,
    pub device_y: i32,
    pub in_screen: bool,
}

const OUTER_PAD: f32 = 20.0;
const TOP_HUD_RESERVE: f32 = 44.0;
const TILE_GAP: f32 = 18.0;
const BEZEL_PAD: f32 = 7.0;
const PILL_HEIGHT: f32 = 24.0;
const PILL_INSET: f32 = 10.0;

/// Computes responsive grid layout in logical pixels for `1..=15+` devices.
///
/// Chooses the column count `cols in 1..=n` that maximizes the minimum tile scale
/// inside the available viewport, ensuring every bezel fits without clipping or overlap.
pub fn compute_grid_layout(
    viewport_w: f32,
    viewport_h: f32,
    specs: &[TileSpec],
) -> Vec<TileLayout> {
    if specs.is_empty() || viewport_w <= 1.0 || viewport_h <= 1.0 {
        return Vec::new();
    }

    let n = specs.len();
    let avail_w = (viewport_w - OUTER_PAD * 2.0).max(64.0);
    let avail_h = (viewport_h - TOP_HUD_RESERVE - OUTER_PAD).max(64.0);

    let mut best_cols = 1usize;
    let mut best_area = -1.0f32;

    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let cell_w = (avail_w - TILE_GAP * (cols.saturating_sub(1) as f32)) / cols as f32;
        let cell_h = (avail_h - TILE_GAP * (rows.saturating_sub(1) as f32)) / rows as f32;
        if cell_w < 32.0 || cell_h < 32.0 {
            continue;
        }
        let mut total_area = 0.0f32;
        for spec in specs {
            let (sw, sh) = fit_aspect(
                (cell_w - BEZEL_PAD * 2.0).max(16.0),
                (cell_h - BEZEL_PAD * 2.0).max(16.0),
                spec.device_width.max(1) as f32,
                spec.device_height.max(1) as f32,
            );
            total_area += sw * sh;
        }
        if total_area > best_area {
            best_area = total_area;
            best_cols = cols;
        }
    }

    let cols = best_cols;
    let rows = n.div_ceil(cols);
    let cell_w = ((avail_w - TILE_GAP * (cols.saturating_sub(1) as f32)) / cols as f32).max(32.0);
    let cell_h = ((avail_h - TILE_GAP * (rows.saturating_sub(1) as f32)) / rows as f32).max(32.0);

    let grid_w = cell_w * cols as f32 + TILE_GAP * (cols.saturating_sub(1) as f32);
    let grid_h = cell_h * rows as f32 + TILE_GAP * (rows.saturating_sub(1) as f32);
    let origin_x = OUTER_PAD + ((avail_w - grid_w) * 0.5).max(0.0);
    let origin_y = TOP_HUD_RESERVE + ((avail_h - grid_h) * 0.5).max(0.0);

    let mut layouts = Vec::with_capacity(n);
    for (idx, spec) in specs.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let row_items = if row == rows - 1 {
            n - row * cols
        } else {
            cols
        };
        let row_offset_x = if row_items < cols {
            let row_w = cell_w * row_items as f32 + TILE_GAP * (row_items.saturating_sub(1) as f32);
            (grid_w - row_w) * 0.5
        } else {
            0.0
        };

        let cell_x = origin_x + row_offset_x + col as f32 * (cell_w + TILE_GAP);
        let cell_y = origin_y + row as f32 * (cell_h + TILE_GAP);

        let dev_w = spec.device_width.max(1);
        let dev_h = spec.device_height.max(1);
        let (screen_w, screen_h) = fit_aspect(
            (cell_w - BEZEL_PAD * 2.0).max(16.0),
            (cell_h - BEZEL_PAD * 2.0).max(16.0),
            dev_w as f32,
            dev_h as f32,
        );

        let bezel_w = screen_w + BEZEL_PAD * 2.0;
        let bezel_h = screen_h + BEZEL_PAD * 2.0;
        let bezel_x = cell_x + (cell_w - bezel_w) * 0.5;
        let bezel_y = cell_y + (cell_h - bezel_h) * 0.5;

        let bezel_rect = Rect {
            x: bezel_x,
            y: bezel_y,
            w: bezel_w,
            h: bezel_h,
        };
        let screen_rect = Rect {
            x: bezel_x + BEZEL_PAD,
            y: bezel_y + BEZEL_PAD,
            w: screen_w,
            h: screen_h,
        };

        let pill_w = (screen_w - PILL_INSET * 2.0).clamp(48.0, 260.0);
        let pill_h = PILL_HEIGHT.min((screen_h * 0.18).max(16.0));
        let pill_rect = Rect {
            x: screen_rect.x + (screen_w - pill_w) * 0.5,
            y: screen_rect.y + 8.0,
            w: pill_w,
            h: pill_h,
        };

        let max_r = (bezel_w.min(bezel_h) * 0.14).min(28.0);
        let bezel_radius = if spec.is_desktop {
            max_r.min(14.0)
        } else {
            max_r.max(10.0)
        };
        let screen_radius = (bezel_radius - BEZEL_PAD * 0.7).max(4.0);

        layouts.push(TileLayout {
            device_id: spec.device_id.clone(),
            bezel_rect,
            screen_rect,
            pill_rect,
            bezel_radius,
            screen_radius,
            device_width: dev_w,
            device_height: dev_h,
            is_desktop: spec.is_desktop,
        });
    }

    layouts
}

fn fit_aspect(max_w: f32, max_h: f32, src_w: f32, src_h: f32) -> (f32, f32) {
    let scale = (max_w / src_w).min(max_h / src_h);
    ((src_w * scale).max(1.0), (src_h * scale).max(1.0))
}

/// Converts winit physical cursor coordinates to logical viewport coordinates using `scale_factor`.
pub fn physical_to_logical(phys_x: f64, phys_y: f64, scale_factor: f64) -> (f32, f32) {
    let sf = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    ((phys_x / sf) as f32, (phys_y / sf) as f32)
}

/// Maps logical cursor coordinates inside a tile's screen rect to device pixel space.
pub fn map_logical_to_device(tile: &TileLayout, logical_x: f32, logical_y: f32) -> (i32, i32) {
    let nx = ((logical_x - tile.screen_rect.x) / tile.screen_rect.w.max(1.0)).clamp(0.0, 1.0);
    let ny = ((logical_y - tile.screen_rect.y) / tile.screen_rect.h.max(1.0)).clamp(0.0, 1.0);
    let max_x = tile.device_width.saturating_sub(1) as f32;
    let max_y = tile.device_height.saturating_sub(1) as f32;
    ((nx * max_x).round() as i32, (ny * max_y).round() as i32)
}

/// Hit-tests physical cursor coordinates (winit `CursorMoved` / `MouseInput`) against all tiles.
pub fn hit_test_physical(
    tiles: &[TileLayout],
    phys_x: f64,
    phys_y: f64,
    scale_factor: f64,
) -> Option<TileHit> {
    let (lx, ly) = physical_to_logical(phys_x, phys_y, scale_factor);
    for tile in tiles {
        if tile.screen_rect.contains(lx, ly) {
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            return Some(TileHit {
                device_id: tile.device_id.clone(),
                device_x: dx,
                device_y: dy,
                in_screen: true,
            });
        }
        if tile.bezel_rect.contains(lx, ly) {
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            return Some(TileHit {
                device_id: tile.device_id.clone(),
                device_x: dx,
                device_y: dy,
                in_screen: false,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone_specs(n: usize) -> Vec<TileSpec> {
        (1..=n)
            .map(|i| TileSpec {
                device_id: format!("mock-phone-{i:02}"),
                device_width: 360,
                device_height: 640,
                is_desktop: false,
            })
            .collect()
    }

    #[test]
    fn hidpi_coordinate_mapping_exact_across_1x_2x_and_1_5x() {
        let specs = phone_specs(1);
        let tiles = compute_grid_layout(900.0, 800.0, &specs);
        assert_eq!(tiles.len(), 1);
        let t = &tiles[0];

        let cx_logical = t.screen_rect.x + t.screen_rect.w * 0.5;
        let cy_logical = t.screen_rect.y + t.screen_rect.h * 0.5;

        for &scale in &[1.0_f64, 2.0_f64, 1.5_f64] {
            let hit = hit_test_physical(
                &tiles,
                cx_logical as f64 * scale,
                cy_logical as f64 * scale,
                scale,
            )
            .expect("center hit");
            assert_eq!(hit.device_id, "mock-phone-01");
            assert!(hit.in_screen);
            assert!(
                (hit.device_x - 180).abs() <= 1,
                "scale={scale} dx={}",
                hit.device_x
            );
            assert!(
                (hit.device_y - 320).abs() <= 1,
                "scale={scale} dy={}",
                hit.device_y
            );

            // Top-left corner of screen maps to (0, 0)
            let tl = hit_test_physical(
                &tiles,
                t.screen_rect.x as f64 * scale,
                t.screen_rect.y as f64 * scale,
                scale,
            )
            .expect("top-left hit");
            assert_eq!((tl.device_x, tl.device_y), (0, 0));

            // Bottom-right corner of screen maps to (359, 639)
            let br = hit_test_physical(
                &tiles,
                (t.screen_rect.right() as f64 - 0.01) * scale,
                (t.screen_rect.bottom() as f64 - 0.01) * scale,
                scale,
            )
            .expect("bottom-right hit");
            assert_eq!((br.device_x, br.device_y), (359, 639));
        }
    }

    #[test]
    fn multi_tile_layout_and_hit_testing_across_1_5_and_15_tiles() {
        for &count in &[1usize, 5, 15] {
            let vw = 1600.0f32;
            let vh = 1000.0f32;
            let specs = phone_specs(count);
            let tiles = compute_grid_layout(vw, vh, &specs);
            assert_eq!(tiles.len(), count);

            // Verify every bezel fits inside viewport, preserves aspect ratio, and never overlaps.
            for (i, a) in tiles.iter().enumerate() {
                assert!(a.bezel_rect.x >= 0.0 && a.bezel_rect.right() <= vw + 0.5);
                assert!(a.bezel_rect.y >= 0.0 && a.bezel_rect.bottom() <= vh + 0.5);

                let expected_aspect = 360.0 / 640.0;
                let actual_aspect = a.screen_rect.w / a.screen_rect.h;
                assert!(
                    (actual_aspect - expected_aspect).abs() < 0.02,
                    "count={count} tile={i} aspect mismatch: {actual_aspect} vs {expected_aspect}"
                );

                for b in &tiles[i + 1..] {
                    let overlap_x = a.bezel_rect.x < b.bezel_rect.right()
                        && b.bezel_rect.x < a.bezel_rect.right();
                    let overlap_y = a.bezel_rect.y < b.bezel_rect.bottom()
                        && b.bezel_rect.y < a.bezel_rect.bottom();
                    assert!(
                        !(overlap_x && overlap_y),
                        "count={count} overlapping bezels: {} vs {}",
                        a.device_id,
                        b.device_id
                    );
                }

                // Hit test center at Retina 2x scale
                let cx = (a.screen_rect.x + a.screen_rect.w * 0.5) as f64 * 2.0;
                let cy = (a.screen_rect.y + a.screen_rect.h * 0.5) as f64 * 2.0;
                let hit = hit_test_physical(&tiles, cx, cy, 2.0).expect("tile center hit");
                assert_eq!(hit.device_id, a.device_id);
                assert!(hit.in_screen);
            }
        }
    }
}
