/// Responsive multi-device tile layout, tight window auto-sizing, and HiDPI-aware coordinate mapping.
///
/// Mirrors Apple's macOS iPhone Mirroring geometry:
/// - For 1 phone: the dark metallic rounded phone bezel fills ~97–99% of the tight portrait window
///   with zero permanent top bar or wasted backdrop.
/// - For 2+ devices: floating rounded bezels sit side-by-side with minimal clean spacing (14pt),
///   preserving each device's exact aspect ratio and mapping physical/logical cursor coordinates
///   cleanly to device pixels.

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
    pub hover_zone: Rect,
    pub pill_rect: Rect,
    pub approval_pill_rect: Rect,
    pub bezel_radius: f32,
    pub screen_radius: f32,
    pub device_width: u32,
    pub device_height: u32,
    pub is_desktop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillAction {
    Close,
    ToggleControl,
    DragWindow,
    Home,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalPillAction {
    Approve,
    Dismiss,
    /// Click landed on the translucent approval bar body outside the two icon buttons;
    /// MUST still consume the pointer event so it never leaks a tap to the phone screen.
    ConsumeOnly,
}

impl TileLayout {
    /// Returns true if `(px, py)` falls inside this tile's visible rounded bezel silhouette.
    pub fn contains_rounded_bezel(&self, px: f32, py: f32) -> bool {
        point_in_rounded_rect(self.bezel_rect, self.bezel_radius, px, py)
    }

    /// Returns true if `(px, py)` falls inside this tile's visible rounded phone screen.
    pub fn contains_rounded_screen(&self, px: f32, py: f32) -> bool {
        point_in_rounded_rect(self.screen_rect, self.screen_radius, px, py)
    }

    /// Hit-tests the floating top hover control pill when visible.
    ///
    /// Icon centers mirror `QUAD_WGSL` mode 3:
    /// - Left red close dot: `[x, x + h]`
    /// - Control status dot: `(x + h, x + h + 18pt]`
    /// - Right Home icon:    `[right - h, right]`
    /// - Center grab bar:    everything in between
    pub fn hit_test_pill(&self, lx: f32, ly: f32) -> Option<PillAction> {
        if !self.pill_rect.contains(lx, ly) {
            return None;
        }
        let h = self.pill_rect.h;
        let rel_x = lx - self.pill_rect.x;
        if rel_x <= h {
            Some(PillAction::Close)
        } else if rel_x >= self.pill_rect.w - h {
            Some(PillAction::Home)
        } else if rel_x <= h + 18.0 {
            Some(PillAction::ToggleControl)
        } else {
            Some(PillAction::DragWindow)
        }
    }

    /// Logical center `(x, y)` of the green Approve check button inside `approval_pill_rect`.
    /// Matches `QUAD_WGSL` mode 4 (`approve_c = vec2(half_w - half_h * 2.70, 0.0)`).
    pub fn approval_approve_center(&self) -> (f32, f32) {
        let r = self.approval_pill_rect;
        (r.x + r.w - r.h * 1.35, r.y + r.h * 0.5)
    }

    /// Logical center `(x, y)` of the subtle Dismiss X button inside `approval_pill_rect`.
    /// Matches `QUAD_WGSL` mode 4 (`dismiss_c = vec2(half_w - half_h, 0.0)`).
    pub fn approval_dismiss_center(&self) -> (f32, f32) {
        let r = self.approval_pill_rect;
        (r.x + r.w - r.h * 0.5, r.y + r.h * 0.5)
    }

    /// Hit-tests the on-demand translucent bottom approval pill when a tile has an active
    /// pending high-risk approval.
    ///
    /// Returns `None` outside the rounded pill capsule so normal screen touches work elsewhere.
    /// Inside the capsule, returns `Approve`, `Dismiss`, or `ConsumeOnly` so clicks NEVER leak
    /// through to the underlying phone display.
    pub fn hit_test_approval_pill(&self, lx: f32, ly: f32) -> Option<ApprovalPillAction> {
        let r = self.approval_pill_rect;
        if !point_in_rounded_rect(r, r.h * 0.5, lx, ly) {
            return None;
        }
        let rel_x = lx - r.x;
        if rel_x >= r.w - r.h * 0.925 {
            Some(ApprovalPillAction::Dismiss)
        } else if rel_x >= r.w - r.h * 1.85 {
            Some(ApprovalPillAction::Approve)
        } else {
            Some(ApprovalPillAction::ConsumeOnly)
        }
    }
}

/// Signed-distance rounded-rectangle containment check matching `sd_rounded_box` in `renderer.rs`.
pub fn point_in_rounded_rect(r: Rect, radius: f32, px: f32, py: f32) -> bool {
    if !r.contains(px, py) {
        return false;
    }
    let half_w = r.w * 0.5;
    let half_h = r.h * 0.5;
    let rad = radius.clamp(0.0, half_w.min(half_h));
    let lx = (px - (r.x + half_w)).abs();
    let ly = (py - (r.y + half_h)).abs();
    let qx = (lx - (half_w - rad)).max(0.0);
    let qy = (ly - (half_h - rad)).max(0.0);
    qx * qx + qy * qy <= rad * rad
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileHit {
    pub device_id: String,
    pub device_x: i32,
    pub device_y: i32,
    pub in_screen: bool,
}

const SINGLE_OUTER_PAD: f32 = 2.0;
const MULTI_OUTER_PAD: f32 = 8.0;
const TILE_GAP: f32 = 14.0;
const SINGLE_BEZEL_PAD: f32 = 6.0;
const MULTI_BEZEL_PAD: f32 = 6.0;
const HOVER_BAND_HEIGHT: f32 = 28.0;
const PILL_HEIGHT: f32 = 22.0;

/// Computes the maximum usable logical work area `(max_w, max_h)` bounded inside the host
/// monitor so frameless multi-device grids (up to 15+ devices) never overflow off-screen.
pub fn monitor_work_area_bounds(monitor_logical_w: f32, monitor_logical_h: f32) -> (f32, f32) {
    let mon_w = if monitor_logical_w.is_finite() && monitor_logical_w > 320.0 {
        monitor_logical_w
    } else {
        1440.0
    };
    let mon_h = if monitor_logical_h.is_finite() && monitor_logical_h > 320.0 {
        monitor_logical_h
    } else {
        900.0
    };

    let max_w = (mon_w * 0.88).clamp(260.0, 1680.0).min(mon_w);
    let max_h = (mon_h * 0.80).clamp(260.0, 860.0).min(mon_h);
    (max_w, max_h)
}

/// Computes the ideal tight native window logical size `(width, height)` for the active devices,
/// dynamically fitting within the host monitor work area so 1 phone hugs tightly like Apple iPhone
/// Mirroring and 2–15+ phones pack neatly into an area-maximizing grid without overflowing.
pub fn compute_ideal_window_size(
    specs: &[TileSpec],
    monitor_logical_w: f32,
    monitor_logical_h: f32,
) -> (f32, f32) {
    let (max_w, max_h) = monitor_work_area_bounds(monitor_logical_w, monitor_logical_h);

    if specs.is_empty() {
        // Default compact iPhone-proportioned portrait window while waiting for first device.
        let pad = (SINGLE_OUTER_PAD + SINGLE_BEZEL_PAD) * 2.0;
        let (sw, sh) = fit_aspect(
            (max_w - pad).max(160.0),
            (max_h - pad).max(240.0),
            1170.0,
            2532.0,
        );
        return ((sw + pad).round().min(max_w), (sh + pad).round().min(max_h));
    }

    if specs.len() == 1 {
        let s = &specs[0];
        let dw = s.device_width.max(1) as f32;
        let dh = s.device_height.max(1) as f32;
        let pad = (SINGLE_OUTER_PAD + SINGLE_BEZEL_PAD) * 2.0;
        let (sw, sh) = fit_aspect((max_w - pad).max(160.0), (max_h - pad).max(240.0), dw, dh);
        return (
            (sw + pad).round().clamp(240.0, max_w),
            (sh + pad).round().clamp(260.0, max_h),
        );
    }

    // Multi-device: pick the grid shape `cols in 1..=n` that maximizes rendered screen area inside
    // `(max_w, max_h)`, then tight-wrap the window to exact bezel + gap bounds without overflow.
    let n = specs.len();
    let avail_w = (max_w - MULTI_OUTER_PAD * 2.0).max(64.0);
    let avail_h = (max_h - MULTI_OUTER_PAD * 2.0).max(64.0);

    let mut best_area = -1.0f32;
    let mut best_win = (max_w.round(), max_h.round());

    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let gap_w = TILE_GAP * (cols.saturating_sub(1) as f32);
        let gap_h = TILE_GAP * (rows.saturating_sub(1) as f32);
        let cell_w = (avail_w - gap_w) / cols as f32;
        let cell_h = (avail_h - gap_h) / rows as f32;
        if cell_w < 32.0 || cell_h < 32.0 {
            continue;
        }

        let mut total_area = 0.0f32;
        let mut max_bezel_w = 0.0f32;
        let mut max_bezel_h = 0.0f32;
        for s in specs {
            let (sw, sh) = fit_aspect(
                (cell_w - MULTI_BEZEL_PAD * 2.0).max(16.0),
                (cell_h - MULTI_BEZEL_PAD * 2.0).max(16.0),
                s.device_width.max(1) as f32,
                s.device_height.max(1) as f32,
            );
            total_area += sw * sh;
            max_bezel_w = max_bezel_w.max(sw + MULTI_BEZEL_PAD * 2.0);
            max_bezel_h = max_bezel_h.max(sh + MULTI_BEZEL_PAD * 2.0);
        }

        if total_area > best_area {
            best_area = total_area;
            let win_w = (max_bezel_w * cols as f32 + gap_w + MULTI_OUTER_PAD * 2.0)
                .min(max_w)
                .round()
                .max(260.0_f32.min(max_w));
            let win_h = (max_bezel_h * rows as f32 + gap_h + MULTI_OUTER_PAD * 2.0)
                .min(max_h)
                .round()
                .max(260.0_f32.min(max_h));
            best_win = (win_w, win_h);
        }
    }

    best_win
}

/// Computes responsive grid layout in logical pixels for `1..=15+` devices.
///
/// For 1 device, hugs the window edge-to-edge (`SINGLE_OUTER_PAD`) with zero permanent top bar.
/// For 2+ devices, chooses the column count `cols in 1..=n` that maximizes total rendered screen
/// area inside the available viewport without clipping or overlap.
pub fn compute_grid_layout(
    viewport_w: f32,
    viewport_h: f32,
    specs: &[TileSpec],
) -> Vec<TileLayout> {
    if specs.is_empty() || viewport_w <= 1.0 || viewport_h <= 1.0 {
        return Vec::new();
    }

    let n = specs.len();
    let outer_pad = if n == 1 {
        SINGLE_OUTER_PAD
    } else {
        MULTI_OUTER_PAD
    };
    let bezel_pad = if n == 1 {
        SINGLE_BEZEL_PAD
    } else {
        MULTI_BEZEL_PAD
    };

    let avail_w = (viewport_w - outer_pad * 2.0).max(32.0);
    let avail_h = (viewport_h - outer_pad * 2.0).max(32.0);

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
                (cell_w - bezel_pad * 2.0).max(16.0),
                (cell_h - bezel_pad * 2.0).max(16.0),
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
    let origin_x = outer_pad + ((avail_w - grid_w) * 0.5).max(0.0);
    let origin_y = outer_pad + ((avail_h - grid_h) * 0.5).max(0.0);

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
            (cell_w - bezel_pad * 2.0).max(16.0),
            (cell_h - bezel_pad * 2.0).max(16.0),
            dev_w as f32,
            dev_h as f32,
        );

        let bezel_w = screen_w + bezel_pad * 2.0;
        let bezel_h = screen_h + bezel_pad * 2.0;
        let bezel_x = cell_x + (cell_w - bezel_w) * 0.5;
        let bezel_y = cell_y + (cell_h - bezel_h) * 0.5;

        let bezel_rect = Rect {
            x: bezel_x,
            y: bezel_y,
            w: bezel_w,
            h: bezel_h,
        };
        let screen_rect = Rect {
            x: bezel_x + bezel_pad,
            y: bezel_y + bezel_pad,
            w: screen_w,
            h: screen_h,
        };

        let hover_zone = Rect {
            x: bezel_rect.x,
            y: bezel_rect.y,
            w: bezel_rect.w,
            h: HOVER_BAND_HEIGHT.min(bezel_rect.h * 0.25),
        };

        let pill_w = (screen_w * 0.44)
            .clamp(96.0, 132.0)
            .min((screen_w - 16.0).max(64.0));
        let pill_h = PILL_HEIGHT.min((hover_zone.h - 4.0).max(16.0));
        let pill_rect = Rect {
            x: bezel_rect.x + (bezel_rect.w - pill_w) * 0.5,
            y: bezel_rect.y + ((hover_zone.h - pill_h) * 0.5).max(3.0),
            w: pill_w,
            h: pill_h,
        };

        // Sleek on-demand bottom rounded-glass approval pill (ONLY rendered/hit-tested when
        // a tile has an active pending high-risk approval; zero idle chrome!).
        let approval_pill_h = 30.0_f32.min((screen_h * 0.14).max(20.0));
        let approval_pill_w = (screen_w * 0.54)
            .clamp(112.0, 168.0)
            .min((screen_w - 14.0).max(68.0));
        let approval_bottom_margin = (screen_h * 0.045).clamp(10.0, 22.0);
        let approval_pill_rect = Rect {
            x: screen_rect.x + (screen_rect.w - approval_pill_w) * 0.5,
            y: (screen_rect.bottom() - approval_bottom_margin - approval_pill_h)
                .max(screen_rect.y + 4.0),
            w: approval_pill_w,
            h: approval_pill_h,
        };

        // Concentric modern iPhone corner radii (~12% of screen short edge).
        let (screen_radius, bezel_radius) = if spec.is_desktop {
            (8.0, 8.0 + bezel_pad * 0.7)
        } else {
            let sr = (screen_w.min(screen_h) * 0.12).clamp(10.0, 42.0);
            (sr, sr + bezel_pad)
        };

        layouts.push(TileLayout {
            device_id: spec.device_id.clone(),
            bezel_rect,
            screen_rect,
            hover_zone,
            pill_rect,
            approval_pill_rect,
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
    fn ideal_window_size_tightly_hugs_single_iphone_and_scales_for_multi_phone() {
        let iphone = vec![TileSpec {
            device_id: "ios:12pro".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let (w, h) = compute_ideal_window_size(&iphone, 1440.0, 900.0);
        assert!(h <= 900.0 * 0.82, "window height {h} exceeds 82% of 900pt");
        assert!(w < h, "single iPhone window must be portrait ({w}x{h})");

        let tiles = compute_grid_layout(w, h, &iphone);
        assert_eq!(tiles.len(), 1);
        let fill_w = tiles[0].bezel_rect.w / w;
        let fill_h = tiles[0].bezel_rect.h / h;
        assert!(
            fill_w >= 0.96,
            "expected tight width fill >= 96%, got {fill_w}"
        );
        assert!(
            fill_h >= 0.96,
            "expected tight height fill >= 96%, got {fill_h}"
        );

        let two_phones = vec![iphone[0].clone(), iphone[0].clone()];
        let (w2, h2) = compute_ideal_window_size(&two_phones, 1440.0, 900.0);
        assert!(w2 > w * 1.8 && w2 <= 1440.0 * 0.90);
        assert!(h2 <= 900.0 * 0.82);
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

    #[test]
    fn hotplug_window_sizing_scales_1_2_5_15_and_bounds_inside_monitor_work_area() {
        for &(mon_w, mon_h) in &[(1440.0_f32, 900.0_f32), (1280.0, 720.0), (960.0, 600.0)] {
            let (max_w, max_h) = monitor_work_area_bounds(mon_w, mon_h);
            let mut sizes = Vec::new();

            for &count in &[1usize, 2, 5, 15] {
                let specs = phone_specs(count);
                let (w, h) = compute_ideal_window_size(&specs, mon_w, mon_h);
                assert!(
                    w <= max_w + 0.5 && w <= mon_w,
                    "mon={mon_w}x{mon_h} count={count}: width {w} overflowed work area {max_w}"
                );
                assert!(
                    h <= max_h + 0.5 && h <= mon_h,
                    "mon={mon_w}x{mon_h} count={count}: height {h} overflowed work area {max_h}"
                );

                // Every tile laid out inside the computed window fits with zero overlap.
                let tiles = compute_grid_layout(w, h, &specs);
                assert_eq!(tiles.len(), count);
                for (i, a) in tiles.iter().enumerate() {
                    assert!(a.bezel_rect.x >= 0.0 && a.bezel_rect.right() <= w + 0.5);
                    assert!(a.bezel_rect.y >= 0.0 && a.bezel_rect.bottom() <= h + 0.5);
                    for b in &tiles[i + 1..] {
                        let ox = a.bezel_rect.x < b.bezel_rect.right()
                            && b.bezel_rect.x < a.bezel_rect.right();
                        let oy = a.bezel_rect.y < b.bezel_rect.bottom()
                            && b.bezel_rect.y < a.bezel_rect.bottom();
                        assert!(!(ox && oy), "overlap at count={count} on {mon_w}x{mon_h}");
                    }
                }
                sizes.push((count, w, h));
            }

            // 1 -> 2 grows wider; 2 -> 1 returns to exact single-phone size.
            assert!(sizes[1].1 > sizes[0].1, "2 phones should be wider than 1");
            let (back_w, back_h) = compute_ideal_window_size(&phone_specs(1), mon_w, mon_h);
            assert_eq!((back_w, back_h), (sizes[0].1, sizes[0].2));
        }
    }

    #[test]
    fn approval_pill_hit_testing_distinguishes_approve_dismiss_body_and_outside_across_grids() {
        for &count in &[1usize, 5, 15] {
            let specs = phone_specs(count);
            let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
            let tiles = compute_grid_layout(vw, vh, &specs);
            assert_eq!(tiles.len(), count);

            for tile in &tiles {
                let r = tile.approval_pill_rect;
                assert!(
                    r.x >= tile.screen_rect.x && r.right() <= tile.screen_rect.right() + 0.5,
                    "count={count}: approval pill x out of screen bounds"
                );
                assert!(
                    r.y >= tile.screen_rect.y && r.bottom() <= tile.screen_rect.bottom() + 0.5,
                    "count={count}: approval pill y out of screen bounds"
                );

                // Green Approve check center -> Approve
                let (ax, ay) = tile.approval_approve_center();
                assert_eq!(
                    tile.hit_test_approval_pill(ax, ay),
                    Some(ApprovalPillAction::Approve)
                );

                // Subtle Dismiss X center -> Dismiss
                let (dx, dy) = tile.approval_dismiss_center();
                assert_eq!(
                    tile.hit_test_approval_pill(dx, dy),
                    Some(ApprovalPillAction::Dismiss)
                );

                // Left indicator / pill body -> ConsumeOnly (blocks tap leakage!)
                let body_x = r.x + r.h * 0.5;
                let body_y = r.y + r.h * 0.5;
                assert_eq!(
                    tile.hit_test_approval_pill(body_x, body_y),
                    Some(ApprovalPillAction::ConsumeOnly)
                );

                // Center of screen well above the bottom pill -> None
                let screen_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
                let screen_cy = tile.screen_rect.y + tile.screen_rect.h * 0.35;
                assert_eq!(tile.hit_test_approval_pill(screen_cx, screen_cy), None);
            }
        }
    }
}
