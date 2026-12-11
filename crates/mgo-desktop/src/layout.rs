//! Independent per-phone floating window geometry, authentic macOS iPhone Mirroring outer
//! hover-chrome layout, smart auto-staggered multi-window placement, and HiDPI-aware hit-testing.
//!
//! Geometry model:
//! - Every connected phone owns its OWN independent frameless transparent floating window (NEVER
//!   wrapping multiple phones inside one shared box).
//! - Each window reserves a completely invisible outer gutter around its single floating rounded
//!   phone bezel:
//!   - Top outer header gutter: `OUTER_HEADER_HEIGHT` (`36.0` logical pt) strictly ABOVE the
//!     phone bezel — ZERO pixel overlap with the phone video screen.
//!   - Left / Right / Bottom outer shell margin: `OUTER_SHELL_MARGIN` (`8.0` logical pt).
//! - When idle (`hover_chrome_alpha == 0.0`), only the pure floating rounded phone bezel is
//!   visible; clicking anywhere inside the phone's `screen_rect` (including the very top status bar
//!   / Dynamic Island pixel `y == screen_rect.y`) ALWAYS dispatches to the phone.
//! - When hovering ONLY this window's top outer edge (or the subtle `OUTER_TOP_TRIGGER_LIP` strictly
//!   along the top bezel rim above `screen_rect.y`), the dark translucent rounded outer shell and
//!   external macOS traffic lights smoothly animate in around this phone without overlapping a
//!   single pixel of its screen.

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

    /// Returns `true` iff `self` and `other` have non-empty interior overlap.
    pub fn intersects(&self, other: Rect) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && other.w > 0.0
            && other.h > 0.0
            && self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// Top outer header gutter strictly above the phone bezel in logical points.
pub const OUTER_HEADER_HEIGHT: f32 = 36.0;
/// Left, right, and bottom outer shell margin around the phone bezel in logical points.
pub const OUTER_SHELL_MARGIN: f32 = 8.0;
/// Subtle top-edge reveal/hysteresis lip along the top bezel rim strictly ABOVE `screen_rect.y`.
/// Strictly smaller than `BEZEL_PAD` (`6.0pt`) so it NEVER intersects any phone screen pixel.
pub const OUTER_TOP_TRIGGER_LIP: f32 = 5.0;
/// Metallic phone bezel thickness around the phone display in logical points.
pub const BEZEL_PAD: f32 = 6.0;
/// Authentic macOS traffic-light button diameter (`12.0pt`).
pub const TRAFFIC_LIGHT_DIAMETER: f32 = 12.0;
/// Authentic macOS traffic-light button radius (`6.0pt`).
pub const TRAFFIC_LIGHT_RADIUS: f32 = TRAFFIC_LIGHT_DIAMETER * 0.5;
/// Center-to-center spacing between adjacent macOS traffic lights (`20.0pt`).
pub const TRAFFIC_LIGHT_SPACING: f32 = 20.0;
/// Clean horizontal gap between adjacent independent floating phone windows in logical points.
pub const WINDOW_HORIZONTAL_GAP: f32 = 20.0;
/// Horizontal cascade step when spawning additional windows after a row overflows monitor width.
pub const WINDOW_CASCADE_STEP_X: f32 = 28.0;
/// Vertical cascade step when spawning additional windows after a row overflows monitor width.
pub const WINDOW_CASCADE_STEP_Y: f32 = 28.0;

const TRAFFIC_LIGHT_MIN_LEFT_INSET: f32 = 18.0;
const TRAFFIC_LIGHT_HIT_SLOP: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CircleButton {
    pub cx: f32,
    pub cy: f32,
    pub radius: f32,
}

impl CircleButton {
    pub fn contains(&self, lx: f32, ly: f32) -> bool {
        self.contains_with_slop(lx, ly, 0.0)
    }

    pub fn contains_with_slop(&self, lx: f32, ly: f32, slop: f32) -> bool {
        let r = self.radius + slop.max(0.0);
        let dx = lx - self.cx;
        let dy = ly - self.cy;
        dx * dx + dy * dy <= r * r
    }

    pub fn bounding_rect(&self) -> Rect {
        Rect {
            x: self.cx - self.radius,
            y: self.cy - self.radius,
            w: self.radius * 2.0,
            h: self.radius * 2.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderAction {
    /// Red macOS traffic light: closes ONLY this phone window.
    CloseWindow,
    /// Yellow macOS traffic light: minimizes ONLY this phone window.
    MinimizeWindow,
    /// Authentic Apple iPhone Mirroring muted grey disabled-zoom dot (non-interactive).
    DisabledZoom,
    /// Remaining top outer header drag handle (`window.drag_window()`).
    DragWindow,
}

/// Geometry of the external macOS iPhone Mirroring hover shell & top traffic-light header
/// for a single independent floating phone window.
///
/// Every header rect and button is guaranteed to sit strictly above the phone bezel and
/// have ZERO pixel intersection with `screen_rect`.
#[derive(Debug, Clone, PartialEq)]
pub struct OuterChromeLayout {
    pub shell_rect: Rect,
    pub shell_radius: f32,
    pub header_rect: Rect,
    pub top_trigger_lip: Rect,
    pub close_button: CircleButton,
    pub minimize_button: CircleButton,
    pub zoom_button: CircleButton,
    pub traffic_light_cluster_rect: Rect,
}

impl OuterChromeLayout {
    /// Returns `true` iff `(lx, ly)` lies inside the rounded outer wrapper shell silhouette.
    pub fn contains_rounded_shell(&self, lx: f32, ly: f32) -> bool {
        point_in_rounded_rect(self.shell_rect, self.shell_radius, lx, ly)
    }

    /// Returns `true` iff `(lx, ly)` lies inside the strictly external top header strip
    /// clipped to the rounded outer shell top corners.
    pub fn contains_header(&self, lx: f32, ly: f32) -> bool {
        self.header_rect.contains(lx, ly) && self.contains_rounded_shell(lx, ly)
    }

    /// Returns `true` iff `(lx, ly)` should reveal / hold open the outer hover chrome shell
    /// (strictly inside the top outer header OR the `<= 5pt` top bezel trigger lip above `screen_rect.y`).
    pub fn is_in_reveal_trigger(&self, lx: f32, ly: f32) -> bool {
        self.contains_header(lx, ly) || self.top_trigger_lip.contains(lx, ly)
    }

    /// Returns `true` iff `(lx, ly)` hovers the top-left traffic-light button cluster (to display
    /// macOS SDF `"x"` and `"-"` hover glyphs inside active buttons).
    pub fn is_hovering_traffic_lights(&self, lx: f32, ly: f32) -> bool {
        self.traffic_light_cluster_rect.contains(lx, ly) && self.contains_rounded_shell(lx, ly)
    }

    /// Hit-tests the external top outer header strip. Returns `None` for any coordinate outside
    /// `header_rect` (and therefore ALWAYS returns `None` for every pixel inside the phone screen).
    pub fn hit_test_header(&self, lx: f32, ly: f32) -> Option<HeaderAction> {
        if !self.contains_header(lx, ly) {
            return None;
        }
        if self
            .close_button
            .contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP)
        {
            return Some(HeaderAction::CloseWindow);
        }
        if self
            .minimize_button
            .contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP)
        {
            return Some(HeaderAction::MinimizeWindow);
        }
        if self
            .zoom_button
            .contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP)
        {
            return Some(HeaderAction::DisabledZoom);
        }
        Some(HeaderAction::DragWindow)
    }
}

/// Complete logical layout for one independent floating phone window (or waiting placeholder):
/// its optional single phone tile plus the external outer hover chrome.
#[derive(Debug, Clone)]
pub struct WindowLayout {
    pub tile: Option<TileLayout>,
    pub chrome: OuterChromeLayout,
}

impl WindowLayout {
    /// Returns the tile layout as a 0- or 1-element slice for cursor/hit-test helpers.
    pub fn tile_slice(&self) -> &[TileLayout] {
        self.tile.as_slice()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
    pub approval_pill_rect: Rect,
    pub bezel_radius: f32,
    pub screen_radius: f32,
    pub device_width: u32,
    pub device_height: u32,
    pub is_desktop: bool,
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

    /// Hit-tests the on-demand translucent bottom approval pill when this phone window has an active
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
    // Clamp local offsets to `[0, half_size]` so 1-ULP float rounding on exact rect edges
    // (`py == r.y` or `px == r.x`) never falsely rejects flat boundary pixels.
    let lx = (px - (r.x + half_w)).abs().min(half_w);
    let ly = (py - (r.y + half_h)).abs().min(half_h);
    let qx = (lx - (half_w - rad)).max(0.0);
    let qy = (ly - (half_h - rad)).max(0.0);
    if qx == 0.0 || qy == 0.0 {
        return true;
    }
    qx * qx + qy * qy <= rad * rad + 1e-3
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileHit {
    pub device_id: String,
    pub device_x: i32,
    pub device_y: i32,
    pub in_screen: bool,
}

/// Computes the maximum usable logical work area `(max_w, max_h)` bounded inside the host
/// monitor so floating phone windows never overflow off-screen.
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
    let max_h = (mon_h * 0.80).clamp(300.0, 860.0).min(mon_h);
    (max_w, max_h)
}

/// Computes the ideal tight native window logical size `(width, height)` for a single independent
/// phone window (or the 0-device waiting placeholder when `spec` is `None`), reserving the
/// invisible `36pt` top outer header gutter and `8pt` left/right/bottom margins while matching
/// the phone's exact aspect ratio.
pub fn compute_ideal_window_size(
    spec: Option<&TileSpec>,
    monitor_logical_w: f32,
    monitor_logical_h: f32,
) -> (f32, f32) {
    let (max_w, max_h) = monitor_work_area_bounds(monitor_logical_w, monitor_logical_h);
    let chrome_w = OUTER_SHELL_MARGIN * 2.0;
    let chrome_h = OUTER_HEADER_HEIGHT + OUTER_SHELL_MARGIN;
    let pad_x = chrome_w + BEZEL_PAD * 2.0;
    let pad_y = chrome_h + BEZEL_PAD * 2.0;

    let (dw, dh) = match spec {
        Some(s) => (s.device_width.max(1) as f32, s.device_height.max(1) as f32),
        None => (1170.0, 2532.0),
    };
    let (sw, sh) = fit_aspect(
        (max_w - pad_x).max(160.0),
        (max_h - pad_y).max(240.0),
        dw,
        dh,
    );
    (
        (sw + pad_x).round().clamp(240.0_f32.min(max_w), max_w),
        (sh + pad_y).round().clamp(300.0_f32.min(max_h), max_h),
    )
}

/// Planned logical outer top-left position `(x, y)` for a floating phone window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlacement {
    pub x: f32,
    pub y: f32,
}

impl WindowPlacement {
    pub fn rect(self, w: f32, h: f32) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            w,
            h,
        }
    }
}

/// Pure, deterministic auto-staggered window placement planner for `1..=15+` independent
/// floating phone windows on any monitor work area.
///
/// Placement strategy:
/// 1. First phone lands at a clean centered-left vertical-center default inside `work_area`.
/// 2. Subsequent phones place side-by-side to the right with a clean `20pt` (`WINDOW_HORIZONTAL_GAP`)
///    gap and strictly ZERO overlap while fitting inside the monitor width.
/// 3. Once the primary row overflows monitor width, additional phones wrap cleanly into staggered
///    cascade waves (`+28pt` X/Y step, safely bounded inside `work_area`) so `2..=15` phones NEVER
///    blindly stack on top of each other and every window's top header remains accessible.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlacementPlanner {
    pub work_area: Rect,
    pub horizontal_gap: f32,
    pub cascade_step_x: f32,
    pub cascade_step_y: f32,
}

impl WindowPlacementPlanner {
    pub fn for_monitor(origin_x: f32, origin_y: f32, logical_w: f32, logical_h: f32) -> Self {
        let w = if logical_w.is_finite() && logical_w > 320.0 {
            logical_w
        } else {
            1440.0
        };
        let h = if logical_h.is_finite() && logical_h > 320.0 {
            logical_h
        } else {
            900.0
        };
        let ox = if origin_x.is_finite() { origin_x } else { 0.0 };
        let oy = if origin_y.is_finite() { origin_y } else { 0.0 };
        Self {
            work_area: Rect { x: ox, y: oy, w, h },
            horizontal_gap: WINDOW_HORIZONTAL_GAP,
            cascade_step_x: WINDOW_CASCADE_STEP_X,
            cascade_step_y: WINDOW_CASCADE_STEP_Y,
        }
    }

    /// Plans the next window's logical `(x, y)` outer position given `(win_w, win_h)` and the
    /// logical rects of all currently open floating phone windows.
    pub fn plan_next(&self, win_w: f32, win_h: f32, existing_windows: &[Rect]) -> WindowPlacement {
        let area = self.work_area;
        let eff_w = win_w.clamp(1.0, area.w);
        let eff_h = win_h.clamp(1.0, area.h);

        let slack_x = (area.w - eff_w).max(0.0);
        let slack_y = (area.h - eff_h).max(0.0);
        let edge_margin_x = (area.w * 0.04).clamp(16.0, 48.0).min(slack_x * 0.5);
        let top_margin = (area.h * 0.04).clamp(24.0, 44.0).min(slack_y * 0.5);
        let bottom_margin = (area.h * 0.03).clamp(12.0, 32.0).min(slack_y * 0.5);

        let min_x = area.x + edge_margin_x;
        let max_x = (area.right() - eff_w - edge_margin_x).max(min_x);
        let min_y = area.y + top_margin;
        let max_y = (area.bottom() - eff_h - bottom_margin).max(min_y);

        // Neat centered-left default for Phone 1, leaving generous room to place Phone 2..N
        // side-by-side to the right with a clean ~20pt gap.
        let base_x = (area.x + area.w * 0.08).clamp(min_x, max_x).round();
        let base_y = (area.y + (area.h - eff_h) * 0.5)
            .clamp(min_y, max_y)
            .round();

        // Phase 1: Side-by-side along the primary row with strictly ZERO overlap.
        let mut cursor_x = base_x;
        let mut safety = 0usize;
        while cursor_x <= max_x + 0.5 && safety < 64 {
            safety += 1;
            let cand = Rect {
                x: cursor_x.min(max_x),
                y: base_y,
                w: eff_w,
                h: eff_h,
            };
            if let Some(blocker) = existing_windows.iter().find(|r| r.intersects(cand)) {
                let next_x = (blocker.right() + self.horizontal_gap).round();
                if next_x <= cursor_x {
                    break;
                }
                cursor_x = next_x;
            } else {
                return WindowPlacement {
                    x: cand.x,
                    y: cand.y,
                };
            }
        }

        // Phase 2: Primary row overflowed monitor width -> wrap cleanly into staggered cascade
        // waves strictly inside `[min_x..=max_x] x [min_y..=max_y]`, guaranteeing every spawned
        // window has a distinct top-left origin separated from all open windows!
        let col_stride = (eff_w + self.horizontal_gap).max(self.cascade_step_x);
        let avail_x = (max_x - min_x).max(0.0);
        let avail_y = (max_y - min_y).max(0.0);
        let min_origin_sep = (self.cascade_step_x.min(self.cascade_step_y) * 0.72).max(16.0);

        let is_distinct_origin = |x: f32, y: f32, threshold: f32| -> bool {
            existing_windows
                .iter()
                .all(|r| (r.x - x).abs().max((r.y - y).abs()) >= threshold)
        };

        for sep_scale in [1.0_f32, 0.65_f32] {
            let threshold = min_origin_sep * sep_scale;
            for wave in 1..=48usize {
                let wave_f = wave as f32;
                let wave_y = if avail_y >= 1.0 {
                    let span = avail_y + self.cascade_step_y;
                    let wrapped =
                        ((base_y - min_y) + wave_f * self.cascade_step_y).rem_euclid(span);
                    (min_y + wrapped.min(avail_y)).round().clamp(min_y, max_y)
                } else {
                    base_y
                };

                let wave_start_x = if avail_x >= 1.0 {
                    let shift = ((base_x - min_x) + wave_f * self.cascade_step_x)
                        .rem_euclid((col_stride).min(avail_x).max(1.0));
                    (min_x + shift).round().clamp(min_x, max_x)
                } else {
                    min_x
                };

                let mut col_x = wave_start_x;
                for _col in 0..16usize {
                    if col_x > max_x + 0.5 {
                        break;
                    }
                    let cx = col_x.min(max_x).round();
                    if is_distinct_origin(cx, wave_y, threshold) {
                        return WindowPlacement { x: cx, y: wave_y };
                    }
                    col_x += col_stride;
                }
            }
        }

        // Deterministic fallback if monitor is extremely tiny: pick the candidate inside bounds
        // maximizing minimum distance to all existing window origins.
        let mut best = WindowPlacement {
            x: base_x,
            y: base_y,
        };
        let mut best_dist = -1.0_f32;
        for gy in 0..=8 {
            let ty = gy as f32 / 8.0;
            let cy = (min_y + avail_y * ty).round();
            for gx in 0..=8 {
                let tx = gx as f32 / 8.0;
                let cx = (min_x + avail_x * tx).round();
                let min_d = existing_windows
                    .iter()
                    .map(|r| (r.x - cx).hypot(r.y - cy))
                    .fold(f32::INFINITY, f32::min);
                if min_d > best_dist {
                    best_dist = min_d;
                    best = WindowPlacement { x: cx, y: cy };
                }
            }
        }
        best
    }
}

/// Computes the complete logical layout for ONE independent floating phone window (or 0-device
/// waiting placeholder when `spec` is `None`).
pub fn compute_window_layout(
    viewport_w: f32,
    viewport_h: f32,
    spec: Option<&TileSpec>,
) -> WindowLayout {
    if viewport_w <= 1.0 || viewport_h <= 1.0 {
        return WindowLayout {
            tile: None,
            chrome: build_empty_outer_chrome(viewport_w.max(0.0), viewport_h.max(0.0)),
        };
    }

    let Some(spec) = spec else {
        return WindowLayout {
            tile: None,
            chrome: build_empty_outer_chrome(viewport_w, viewport_h),
        };
    };

    let header_h = OUTER_HEADER_HEIGHT.min((viewport_h * 0.25).max(0.0));
    let avail_w = (viewport_w - OUTER_SHELL_MARGIN * 2.0).max(32.0);
    let avail_h = (viewport_h - header_h - OUTER_SHELL_MARGIN).max(32.0);

    let dev_w = spec.device_width.max(1);
    let dev_h = spec.device_height.max(1);
    let (screen_w, screen_h) = fit_aspect(
        (avail_w - BEZEL_PAD * 2.0).max(16.0),
        (avail_h - BEZEL_PAD * 2.0).max(16.0),
        dev_w as f32,
        dev_h as f32,
    );

    let bezel_w = screen_w + BEZEL_PAD * 2.0;
    let bezel_h = screen_h + BEZEL_PAD * 2.0;
    let bezel_x = OUTER_SHELL_MARGIN + ((avail_w - bezel_w) * 0.5).max(0.0);
    let bezel_y = header_h + ((avail_h - bezel_h) * 0.5).max(0.0);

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

    // Sleek on-demand bottom rounded-glass approval pill (ONLY rendered/hit-tested when
    // THIS phone window has an active pending high-risk approval; zero idle chrome!).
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
        (8.0, 8.0 + BEZEL_PAD * 0.7)
    } else {
        let sr = (screen_w.min(screen_h) * 0.12).clamp(10.0, 42.0);
        (sr, sr + BEZEL_PAD)
    };

    let tile = TileLayout {
        device_id: spec.device_id.clone(),
        bezel_rect,
        screen_rect,
        approval_pill_rect,
        bezel_radius,
        screen_radius,
        device_width: dev_w,
        device_height: dev_h,
        is_desktop: spec.is_desktop,
    };

    let chrome = build_outer_chrome_for_tile(viewport_w, viewport_h, header_h, &tile);
    WindowLayout {
        tile: Some(tile),
        chrome,
    }
}

fn build_empty_outer_chrome(viewport_w: f32, viewport_h: f32) -> OuterChromeLayout {
    let header_h = OUTER_HEADER_HEIGHT.min((viewport_h * 0.25).max(0.0));
    let shell_rect = Rect {
        x: 0.0,
        y: 0.0,
        w: viewport_w,
        h: viewport_h,
    };
    let placeholder_w = (viewport_w - OUTER_SHELL_MARGIN * 2.0).max(48.0);
    let placeholder_h = (viewport_h - header_h - OUTER_SHELL_MARGIN).max(80.0);
    let placeholder_radius = (placeholder_w.min(placeholder_h) * 0.13).clamp(14.0, 44.0);
    let shell_radius = (placeholder_radius + OUTER_SHELL_MARGIN)
        .min(shell_rect.w * 0.22)
        .min(shell_rect.h * 0.22)
        .clamp(12.0, 46.0);
    let header_rect = Rect {
        x: shell_rect.x,
        y: shell_rect.y,
        w: shell_rect.w,
        h: header_h,
    };
    let top_trigger_lip = Rect {
        x: shell_rect.x + OUTER_SHELL_MARGIN,
        y: header_rect.bottom(),
        w: (shell_rect.w - OUTER_SHELL_MARGIN * 2.0).max(0.0),
        h: OUTER_TOP_TRIGGER_LIP.min(placeholder_h * 0.2),
    };
    let (close_button, minimize_button, zoom_button, traffic_light_cluster_rect) =
        compute_traffic_lights(shell_rect, shell_radius, header_rect);

    OuterChromeLayout {
        shell_rect,
        shell_radius,
        header_rect,
        top_trigger_lip,
        close_button,
        minimize_button,
        zoom_button,
        traffic_light_cluster_rect,
    }
}

fn build_outer_chrome_for_tile(
    viewport_w: f32,
    viewport_h: f32,
    header_h: f32,
    tile: &TileLayout,
) -> OuterChromeLayout {
    let shell_x = (tile.bezel_rect.x - OUTER_SHELL_MARGIN).max(0.0);
    let shell_y = (tile.bezel_rect.y - header_h).max(0.0);
    let shell_r = (tile.bezel_rect.right() + OUTER_SHELL_MARGIN).min(viewport_w);
    let shell_b = (tile.bezel_rect.bottom() + OUTER_SHELL_MARGIN).min(viewport_h);
    let shell_rect = Rect {
        x: shell_x,
        y: shell_y,
        w: (shell_r - shell_x).max(0.0),
        h: (shell_b - shell_y).max(0.0),
    };

    // Concentric outer corner radius matching the phone bezel radius + outer shell margin,
    // clamped cleanly so top-left traffic lights always sit comfortably inside the corner arc.
    let shell_radius = (tile.bezel_radius + OUTER_SHELL_MARGIN)
        .min(shell_rect.w * 0.22)
        .min(shell_rect.h * 0.22)
        .clamp(12.0, 46.0);

    // Strictly above the phone's bezel_rect.y (and therefore >= BEZEL_PAD above screen_rect.y).
    let header_rect = Rect {
        x: shell_rect.x,
        y: shell_rect.y,
        w: shell_rect.w,
        h: (tile.bezel_rect.y - shell_rect.y).max(0.0),
    };

    // Subtle top-edge trigger lip along the top bezel rim, strictly above screen_rect.y.
    let safe_lip_h =
        OUTER_TOP_TRIGGER_LIP.min((tile.screen_rect.y - tile.bezel_rect.y - 0.5).max(0.0));
    let top_trigger_lip = Rect {
        x: tile.bezel_rect.x,
        y: tile.bezel_rect.y,
        w: tile.bezel_rect.w,
        h: safe_lip_h,
    };

    let (close_button, minimize_button, zoom_button, traffic_light_cluster_rect) =
        compute_traffic_lights(shell_rect, shell_radius, header_rect);

    OuterChromeLayout {
        shell_rect,
        shell_radius,
        header_rect,
        top_trigger_lip,
        close_button,
        minimize_button,
        zoom_button,
        traffic_light_cluster_rect,
    }
}

/// Computes the 3 macOS traffic light circles (12pt diameter, 20pt center-to-center spacing,
/// vertically centered in the 36pt outer header) with concentric corner-arc clearance.
fn compute_traffic_lights(
    shell_rect: Rect,
    shell_radius: f32,
    header_rect: Rect,
) -> (CircleButton, CircleButton, CircleButton, Rect) {
    let cy_local = header_rect.h * 0.5;
    let r = shell_radius;
    let corner_inset = if r > cy_local {
        let dy = r - cy_local;
        let safe_arc_r = (r - TRAFFIC_LIGHT_RADIUS - 5.0).max(0.0);
        if safe_arc_r > dy {
            r - (safe_arc_r * safe_arc_r - dy * dy).sqrt()
        } else {
            r
        }
    } else {
        TRAFFIC_LIGHT_MIN_LEFT_INSET
    };

    let max_inset =
        (shell_rect.w - TRAFFIC_LIGHT_SPACING * 2.0 - TRAFFIC_LIGHT_RADIUS - 6.0).max(8.0);
    let left_inset = corner_inset
        .max(TRAFFIC_LIGHT_MIN_LEFT_INSET)
        .min(max_inset);

    let red_cx = shell_rect.x + left_inset;
    let cy = header_rect.y + cy_local;

    let close_button = CircleButton {
        cx: red_cx,
        cy,
        radius: TRAFFIC_LIGHT_RADIUS,
    };
    let minimize_button = CircleButton {
        cx: red_cx + TRAFFIC_LIGHT_SPACING,
        cy,
        radius: TRAFFIC_LIGHT_RADIUS,
    };
    let zoom_button = CircleButton {
        cx: red_cx + TRAFFIC_LIGHT_SPACING * 2.0,
        cy,
        radius: TRAFFIC_LIGHT_RADIUS,
    };

    let pad = 2.0;
    let cluster_y = (cy - TRAFFIC_LIGHT_RADIUS - pad).max(header_rect.y);
    let cluster_b = (cy + TRAFFIC_LIGHT_RADIUS + pad).min(header_rect.bottom());
    let cluster = Rect {
        x: (close_button.cx - TRAFFIC_LIGHT_RADIUS - pad).max(shell_rect.x),
        y: cluster_y,
        w: (zoom_button.cx + TRAFFIC_LIGHT_RADIUS + pad)
            - (close_button.cx - TRAFFIC_LIGHT_RADIUS - pad).max(shell_rect.x),
        h: (cluster_b - cluster_y).max(0.0),
    };

    (close_button, minimize_button, zoom_button, cluster)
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

/// Maps logical cursor coordinates inside a phone tile's screen rect to device pixel space.
pub fn map_logical_to_device(tile: &TileLayout, logical_x: f32, logical_y: f32) -> (i32, i32) {
    let nx = ((logical_x - tile.screen_rect.x) / tile.screen_rect.w.max(1.0)).clamp(0.0, 1.0);
    let ny = ((logical_y - tile.screen_rect.y) / tile.screen_rect.h.max(1.0)).clamp(0.0, 1.0);
    let max_x = tile.device_width.saturating_sub(1) as f32;
    let max_y = tile.device_height.saturating_sub(1) as f32;
    ((nx * max_x).round() as i32, (ny * max_y).round() as i32)
}

/// Hit-tests physical cursor coordinates (winit `CursorMoved` / `MouseInput`) against a single
/// phone window's tile layout.
pub fn hit_test_physical(
    tile: Option<&TileLayout>,
    phys_x: f64,
    phys_y: f64,
    scale_factor: f64,
) -> Option<TileHit> {
    let tile = tile?;
    let (lx, ly) = physical_to_logical(phys_x, phys_y, scale_factor);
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
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_phone(id: &str, w: u32, h: u32) -> TileSpec {
        TileSpec {
            device_id: id.to_string(),
            device_width: w,
            device_height: h,
            is_desktop: false,
        }
    }

    #[test]
    fn ideal_window_size_matches_single_phone_aspect_and_reserves_outer_chrome() {
        let iphone = sample_phone("ios:12pro", 1170, 2532);
        let (w, h) = compute_ideal_window_size(Some(&iphone), 1440.0, 900.0);
        assert!(h <= 900.0 * 0.82, "window height {h} exceeds 82% of 900pt");
        assert!(w < h, "portrait iPhone window must be portrait ({w}x{h})");

        let wl = compute_window_layout(w, h, Some(&iphone));
        let tile = wl.tile.as_ref().expect("single phone tile");
        let chrome = &wl.chrome;

        // Exact 36pt top outer header strictly above the phone bezel and 8pt left/right/bottom margins.
        assert!((chrome.header_rect.h - OUTER_HEADER_HEIGHT).abs() < 0.5);
        assert!((tile.bezel_rect.y - OUTER_HEADER_HEIGHT).abs() < 0.5);
        assert!((tile.bezel_rect.x - OUTER_SHELL_MARGIN).abs() < 1.0);
        assert!(((w - tile.bezel_rect.right()) - OUTER_SHELL_MARGIN).abs() < 1.0);
        assert!(((h - tile.bezel_rect.bottom()) - OUTER_SHELL_MARGIN).abs() < 1.0);

        let expected_aspect = 1170.0 / 2532.0;
        let actual_aspect = tile.screen_rect.w / tile.screen_rect.h;
        assert!(
            (actual_aspect - expected_aspect).abs() < 0.01,
            "aspect mismatch: {actual_aspect} vs {expected_aspect}"
        );

        // Landscape rotation resizes cleanly to landscape window with identical outer margins.
        let landscape = sample_phone("ios:12pro", 2532, 1170);
        let (lw, lh) = compute_ideal_window_size(Some(&landscape), 1440.0, 900.0);
        assert!(lw > lh, "rotated phone must be landscape ({lw}x{lh})");
        assert!(lw <= 1440.0 * 0.90 && lh <= 900.0 * 0.82);

        // Waiting placeholder (None) matches default portrait iPhone proportions.
        let (pw, ph) = compute_ideal_window_size(None, 1440.0, 900.0);
        assert_eq!((pw, ph), (w, h));
    }

    #[test]
    fn outer_chrome_and_traffic_lights_have_zero_overlap_with_phone_screen_across_devices_and_dpis()
    {
        let devices = [
            sample_phone("ios:12pro", 1170, 2532),
            sample_phone("android:pixel", 1080, 2400),
            sample_phone("harmony:mate", 1260, 2720),
            sample_phone("android:landscape", 2400, 1080),
            TileSpec {
                device_id: "desktop:mac".to_string(),
                device_width: 1440,
                device_height: 900,
                is_desktop: true,
            },
        ];

        for spec in &devices {
            for &(mon_w, mon_h) in &[(1440.0_f32, 900.0_f32), (1920.0, 1080.0), (1280.0, 720.0)] {
                let (vw, vh) = compute_ideal_window_size(Some(spec), mon_w, mon_h);
                let wl = compute_window_layout(vw, vh, Some(spec));
                let tile = wl.tile.as_ref().expect("phone tile");
                let chrome = &wl.chrome;

                // Exact macOS traffic-light geometry (12pt diameter, 20pt spacing, centered in 36pt header).
                assert_eq!(chrome.close_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
                assert_eq!(chrome.minimize_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
                assert_eq!(chrome.zoom_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
                assert!(
                    ((chrome.minimize_button.cx - chrome.close_button.cx) - TRAFFIC_LIGHT_SPACING)
                        .abs()
                        < 1e-4
                );
                assert!(
                    ((chrome.zoom_button.cx - chrome.minimize_button.cx) - TRAFFIC_LIGHT_SPACING)
                        .abs()
                        < 1e-4
                );
                let expected_cy = chrome.header_rect.y + chrome.header_rect.h * 0.5;
                assert!((chrome.close_button.cy - expected_cy).abs() < 1e-4);
                assert!((chrome.minimize_button.cy - expected_cy).abs() < 1e-4);
                assert!((chrome.zoom_button.cy - expected_cy).abs() < 1e-4);

                for btn in [
                    chrome.close_button,
                    chrome.minimize_button,
                    chrome.zoom_button,
                ] {
                    assert!(chrome.contains_rounded_shell(btn.cx, btn.cy));
                    assert!(
                        chrome.header_rect.contains(btn.cx, btn.cy - btn.radius)
                            && chrome.header_rect.contains(btn.cx, btn.cy + btn.radius)
                    );
                    assert!(!btn.bounding_rect().intersects(tile.screen_rect));
                }

                // Strictly ZERO overlap between outer chrome and phone screen_rect.
                assert!(!chrome.header_rect.intersects(tile.screen_rect));
                assert!(!chrome.header_rect.intersects(tile.bezel_rect));
                assert!(!chrome.top_trigger_lip.intersects(tile.screen_rect));
                assert!(
                    !chrome
                        .traffic_light_cluster_rect
                        .intersects(tile.screen_rect)
                );

                // Verify at 1x, 2x, and 3x physical DPI that the very top pixel of the phone screen
                // NEVER hits the outer header and ALWAYS hits the phone screen at device_y == 0!
                let top_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
                let top_y = tile.screen_rect.y;
                for &scale in &[1.0_f64, 2.0_f64, 3.0_f64] {
                    let (lx, ly) =
                        physical_to_logical(top_cx as f64 * scale, top_y as f64 * scale, scale);
                    assert_eq!(chrome.hit_test_header(lx, ly), None);
                    assert!(!chrome.is_in_reveal_trigger(lx, ly));
                    let hit = hit_test_physical(
                        Some(tile),
                        top_cx as f64 * scale,
                        top_y as f64 * scale,
                        scale,
                    )
                    .expect("top pixel must hit phone screen");
                    assert_eq!(hit.device_id, tile.device_id);
                    assert!(hit.in_screen);
                    assert_eq!(hit.device_y, 0);
                }
            }
        }
    }

    #[test]
    fn header_hit_test_routes_traffic_lights_and_drag_handle_without_tile_close_dots() {
        let iphone = sample_phone("ios:12pro", 1170, 2532);
        let (vw, vh) = compute_ideal_window_size(Some(&iphone), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&iphone));
        let chrome = &wl.chrome;

        assert_eq!(
            chrome.hit_test_header(chrome.close_button.cx, chrome.close_button.cy),
            Some(HeaderAction::CloseWindow)
        );
        assert_eq!(
            chrome.hit_test_header(chrome.minimize_button.cx, chrome.minimize_button.cy),
            Some(HeaderAction::MinimizeWindow)
        );
        assert_eq!(
            chrome.hit_test_header(chrome.zoom_button.cx, chrome.zoom_button.cy),
            Some(HeaderAction::DisabledZoom)
        );
        assert!(chrome.is_hovering_traffic_lights(chrome.close_button.cx, chrome.close_button.cy));
        assert!(
            chrome.is_hovering_traffic_lights(chrome.minimize_button.cx, chrome.minimize_button.cy)
        );

        // Open header drag space to the right of traffic lights -> DragWindow.
        let drag_x = chrome.zoom_button.cx + 40.0;
        let drag_y = chrome.header_rect.y + chrome.header_rect.h * 0.5;
        assert_eq!(
            chrome.hit_test_header(drag_x, drag_y),
            Some(HeaderAction::DragWindow)
        );
        assert!(!chrome.is_hovering_traffic_lights(drag_x, drag_y));

        // Empty waiting placeholder still provides valid traffic lights & drag handle.
        let empty = compute_window_layout(340.0, 720.0, None);
        assert!(empty.tile.is_none());
        assert_eq!(
            empty
                .chrome
                .hit_test_header(empty.chrome.close_button.cx, empty.chrome.close_button.cy),
            Some(HeaderAction::CloseWindow)
        );
        assert_eq!(
            empty.chrome.hit_test_header(
                empty.chrome.minimize_button.cx,
                empty.chrome.minimize_button.cy
            ),
            Some(HeaderAction::MinimizeWindow)
        );
    }

    #[test]
    fn window_placement_planner_places_1_2_5_15_phones_non_overlapping_and_staggered() {
        let iphone = sample_phone("ios:phone", 1170, 2532);

        for &(mon_w, mon_h) in &[(1440.0_f32, 900.0_f32), (1920.0_f32, 1080.0_f32)] {
            let planner = WindowPlacementPlanner::for_monitor(0.0, 0.0, mon_w, mon_h);
            let (win_w, win_h) = compute_ideal_window_size(Some(&iphone), mon_w, mon_h);

            for &count in &[1usize, 2, 5, 15] {
                let mut placed: Vec<Rect> = Vec::with_capacity(count);
                for _ in 0..count {
                    let pos = planner.plan_next(win_w, win_h, &placed);
                    let rect = pos.rect(win_w, win_h);

                    // Every window fits completely inside monitor work area bounds!
                    assert!(
                        rect.x >= planner.work_area.x - 0.5
                            && rect.right() <= planner.work_area.right() + 0.5,
                        "mon={mon_w}x{mon_h} count={count}: x out of bounds: {rect:?}"
                    );
                    assert!(
                        rect.y >= planner.work_area.y - 0.5
                            && rect.bottom() <= planner.work_area.bottom() + 0.5,
                        "mon={mon_w}x{mon_h} count={count}: y out of bounds: {rect:?}"
                    );
                    placed.push(rect);
                }

                // 1 phone: neat centered-left horizontal position and vertically centered.
                assert!(
                    placed[0].x >= 16.0 && placed[0].x < mon_w * 0.25,
                    "mon={mon_w}x{mon_h}: phone 1 expected centered-left, got x={}",
                    placed[0].x
                );

                // 2 phones: strictly side-by-side non-overlapping with exact ~20pt gap!
                if count >= 2 {
                    assert!(
                        !placed[0].intersects(placed[1]),
                        "mon={mon_w}x{mon_h}: phone 1 and 2 must not overlap: {:?} vs {:?}",
                        placed[0],
                        placed[1]
                    );
                    assert!(
                        (placed[1].x - (placed[0].right() + WINDOW_HORIZONTAL_GAP)).abs() <= 1.0,
                        "mon={mon_w}x{mon_h}: expected ~20pt gap, got {}",
                        placed[1].x - placed[0].right()
                    );
                    assert_eq!(
                        placed[0].y, placed[1].y,
                        "mon={mon_w}x{mon_h}: first two phones should align on primary row"
                    );
                }

                // On 1920x1080, first 4 phones all fit side-by-side with zero overlap!
                if mon_w >= 1900.0 && count >= 5 {
                    for i in 0..4 {
                        for j in (i + 1)..4 {
                            assert!(
                                !placed[i].intersects(placed[j]),
                                "1920x1080: primary row phones {i} and {j} overlapped"
                            );
                        }
                    }
                }

                // Across ALL pairs up to 15 phones, ZERO windows ever blindly stack on top of
                // each other: every pair maintains clear staggered top-left separation!
                for i in 0..placed.len() {
                    for j in (i + 1)..placed.len() {
                        let sep = (placed[i].x - placed[j].x)
                            .abs()
                            .max((placed[i].y - placed[j].y).abs());
                        assert!(
                            sep >= 14.0,
                            "mon={mon_w}x{mon_h} count={count}: windows {i} {:?} and {j} {:?} stacked too closely (sep={sep})",
                            placed[i],
                            placed[j]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn window_placement_planner_respects_secondary_monitor_origin_and_reuses_closed_slot() {
        let planner = WindowPlacementPlanner::for_monitor(1440.0, 0.0, 1920.0, 1080.0);
        let iphone = sample_phone("ios:phone", 1170, 2532);
        let (w, h) = compute_ideal_window_size(Some(&iphone), 1920.0, 1080.0);

        let p0 = planner.plan_next(w, h, &[]);
        assert!(p0.x >= 1440.0 && p0.x + w <= 1440.0 + 1920.0);
        let r0 = p0.rect(w, h);

        let p1 = planner.plan_next(w, h, &[r0]);
        let r1 = p1.rect(w, h);
        assert!(!r0.intersects(r1));
        assert!((r1.x - (r0.right() + WINDOW_HORIZONTAL_GAP)).abs() <= 1.0);

        let p2 = planner.plan_next(w, h, &[r0, r1]);
        let r2 = p2.rect(w, h);
        assert!(!r0.intersects(r2) && !r1.intersects(r2));

        // If Phone 2 (middle slot) is closed and a fresh phone connects, planner neatly reuses
        // the free middle slot without overlapping Phone 1 or Phone 3!
        let p_reused = planner.plan_next(w, h, &[r0, r2]);
        let r_reused = p_reused.rect(w, h);
        assert!(!r0.intersects(r_reused) && !r2.intersects(r_reused));
        assert_eq!(r_reused, r1);
    }

    #[test]
    fn hidpi_coordinate_mapping_exact_across_1x_2x_and_1_5x() {
        let spec = sample_phone("mock-phone-01", 360, 640);
        let wl = compute_window_layout(400.0, 720.0, Some(&spec));
        let t = wl.tile.as_ref().expect("single phone tile");

        let cx_logical = t.screen_rect.x + t.screen_rect.w * 0.5;
        let cy_logical = t.screen_rect.y + t.screen_rect.h * 0.5;

        for &scale in &[1.0_f64, 2.0_f64, 1.5_f64] {
            let hit = hit_test_physical(
                Some(t),
                cx_logical as f64 * scale,
                cy_logical as f64 * scale,
                scale,
            )
            .expect("center hit");
            assert_eq!(hit.device_id, "mock-phone-01");
            assert!(hit.in_screen);
            assert!((hit.device_x - 180).abs() <= 1);
            assert!((hit.device_y - 320).abs() <= 1);

            // Top-left corner of screen maps to (0, 0)
            let tl = hit_test_physical(
                Some(t),
                t.screen_rect.x as f64 * scale,
                t.screen_rect.y as f64 * scale,
                scale,
            )
            .expect("top-left hit");
            assert_eq!((tl.device_x, tl.device_y), (0, 0));

            // Bottom-right corner of screen maps to (359, 639)
            let br = hit_test_physical(
                Some(t),
                (t.screen_rect.right() as f64 - 0.01) * scale,
                (t.screen_rect.bottom() as f64 - 0.01) * scale,
                scale,
            )
            .expect("bottom-right hit");
            assert_eq!((br.device_x, br.device_y), (359, 639));
        }
    }

    #[test]
    fn approval_pill_hit_testing_distinguishes_approve_dismiss_body_and_outside() {
        let spec = sample_phone("ios:phone-1", 1170, 2532);
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));
        let tile = wl.tile.as_ref().expect("phone tile");
        let r = tile.approval_pill_rect;

        assert!(r.x >= tile.screen_rect.x && r.right() <= tile.screen_rect.right() + 0.5);
        assert!(r.y >= tile.screen_rect.y && r.bottom() <= tile.screen_rect.bottom() + 0.5);

        let (ax, ay) = tile.approval_approve_center();
        assert_eq!(
            tile.hit_test_approval_pill(ax, ay),
            Some(ApprovalPillAction::Approve)
        );

        let (dx, dy) = tile.approval_dismiss_center();
        assert_eq!(
            tile.hit_test_approval_pill(dx, dy),
            Some(ApprovalPillAction::Dismiss)
        );

        let body_x = r.x + r.h * 0.5;
        let body_y = r.y + r.h * 0.5;
        assert_eq!(
            tile.hit_test_approval_pill(body_x, body_y),
            Some(ApprovalPillAction::ConsumeOnly)
        );

        let screen_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let screen_cy = tile.screen_rect.y + tile.screen_rect.h * 0.35;
        assert_eq!(tile.hit_test_approval_pill(screen_cx, screen_cy), None);
    }
}
