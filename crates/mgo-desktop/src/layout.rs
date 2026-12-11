//! Responsive multi-device tile layout, authentic macOS iPhone Mirroring outer hover-chrome
//! geometry, tight window auto-sizing, and HiDPI-aware coordinate mapping.
//!
//! Geometry model:
//! - The frameless transparent window reserves a completely invisible outer gutter around the
//!   floating rounded phone bezel(s):
//!   - Top outer header gutter: `OUTER_HEADER_HEIGHT` (`36.0` logical pt) strictly ABOVE the
//!     phone bezel(s) — ZERO pixel overlap with any phone video screen.
//!   - Left / Right / Bottom outer shell margin: `OUTER_SHELL_MARGIN` (`8.0` logical pt).
//! - When idle (`hover_chrome_alpha == 0.0`), only the pure floating rounded phone bezel(s) are
//!   visible; clicking anywhere inside a phone's `screen_rect` (including the very top status bar /
//!   Dynamic Island pixel `y == screen_rect.y`) ALWAYS dispatches to the phone.
//! - When hovering the top outer header (or the subtle `OUTER_TOP_TRIGGER_LIP` strictly along the
//!   top bezel rim above `screen_rect.y`), the dark translucent rounded outer shell and external
//!   macOS traffic lights smoothly animate in around the phone(s) without overlapping a single
//!   pixel of any phone screen.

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

/// Top outer header gutter strictly above the phone bezel(s) in logical points.
pub const OUTER_HEADER_HEIGHT: f32 = 36.0;
/// Left, right, and bottom outer shell margin around the phone bezel(s) in logical points.
pub const OUTER_SHELL_MARGIN: f32 = 8.0;
/// Subtle top-edge reveal/hysteresis lip along the top bezel rim strictly ABOVE `screen_rect.y`.
/// Strictly smaller than `BEZEL_PAD` (`6.0pt`) so it NEVER intersects any phone screen pixel.
pub const OUTER_TOP_TRIGGER_LIP: f32 = 5.0;
/// Metallic phone bezel thickness around each phone display in logical points.
pub const BEZEL_PAD: f32 = 6.0;
/// Gap between adjacent tiles in multi-device grid mode in logical points.
pub const TILE_GAP: f32 = 14.0;
/// Authentic macOS traffic-light button diameter (`12.0pt`).
pub const TRAFFIC_LIGHT_DIAMETER: f32 = 12.0;
/// Authentic macOS traffic-light button radius (`6.0pt`).
pub const TRAFFIC_LIGHT_RADIUS: f32 = TRAFFIC_LIGHT_DIAMETER * 0.5;
/// Center-to-center spacing between adjacent macOS traffic lights (`20.0pt`).
pub const TRAFFIC_LIGHT_SPACING: f32 = 20.0;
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

#[derive(Debug, Clone, PartialEq)]
pub struct TileCloseButton {
    pub device_id: String,
    pub button: CircleButton,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderAction {
    CloseWindow,
    MinimizeWindow,
    /// Authentic Apple iPhone Mirroring muted grey disabled-zoom dot (non-interactive).
    DisabledZoom,
    /// Per-tile close button placed strictly in the outer top header above a tile.
    CloseTile(String),
    /// Remaining top outer header drag handle (`window.drag_window()`).
    DragWindow,
}

/// Geometry of the external macOS iPhone Mirroring hover shell & top traffic-light header.
///
/// Every header rect and button is guaranteed to sit strictly above all phone bezels and
/// have ZERO pixel intersection with any tile's `screen_rect`.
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
    pub tile_close_buttons: Vec<TileCloseButton>,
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

    /// Returns the index of the hovered multi-device per-tile close button, if any.
    pub fn hovered_tile_close_index(&self, lx: f32, ly: f32) -> Option<usize> {
        if !self.contains_header(lx, ly) {
            return None;
        }
        self.tile_close_buttons
            .iter()
            .position(|b| b.button.contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP))
    }

    /// Hit-tests the external top outer header strip. Returns `None` for any coordinate outside
    /// `header_rect` (and therefore ALWAYS returns `None` for every pixel inside every phone screen).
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
        for tile_btn in &self.tile_close_buttons {
            if tile_btn
                .button
                .contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP)
            {
                return Some(HeaderAction::CloseTile(tile_btn.device_id.clone()));
            }
        }
        Some(HeaderAction::DragWindow)
    }
}

/// Complete logical window layout: all mirrored device tiles plus the external outer hover chrome.
#[derive(Debug, Clone)]
pub struct WindowLayout {
    pub tiles: Vec<TileLayout>,
    pub chrome: OuterChromeLayout,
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
    let max_h = (mon_h * 0.80).clamp(300.0, 860.0).min(mon_h);
    (max_w, max_h)
}

/// Computes the ideal tight native window logical size `(width, height)` for the active devices,
/// reserving the invisible `36pt` top outer header gutter and `8pt` left/right/bottom margins
/// while dynamically fitting inside the host monitor work area.
pub fn compute_ideal_window_size(
    specs: &[TileSpec],
    monitor_logical_w: f32,
    monitor_logical_h: f32,
) -> (f32, f32) {
    let (max_w, max_h) = monitor_work_area_bounds(monitor_logical_w, monitor_logical_h);
    let chrome_w = OUTER_SHELL_MARGIN * 2.0;
    let chrome_h = OUTER_HEADER_HEIGHT + OUTER_SHELL_MARGIN;

    if specs.is_empty() {
        let pad_x = chrome_w + BEZEL_PAD * 2.0;
        let pad_y = chrome_h + BEZEL_PAD * 2.0;
        let (sw, sh) = fit_aspect(
            (max_w - pad_x).max(160.0),
            (max_h - pad_y).max(240.0),
            1170.0,
            2532.0,
        );
        return (
            (sw + pad_x).round().min(max_w),
            (sh + pad_y).round().min(max_h),
        );
    }

    if specs.len() == 1 {
        let s = &specs[0];
        let dw = s.device_width.max(1) as f32;
        let dh = s.device_height.max(1) as f32;
        let pad_x = chrome_w + BEZEL_PAD * 2.0;
        let pad_y = chrome_h + BEZEL_PAD * 2.0;
        let (sw, sh) = fit_aspect(
            (max_w - pad_x).max(160.0),
            (max_h - pad_y).max(240.0),
            dw,
            dh,
        );
        return (
            (sw + pad_x).round().clamp(240.0, max_w),
            (sh + pad_y).round().clamp(300.0, max_h),
        );
    }

    // Multi-device: pick the grid shape `cols in 1..=n` that maximizes rendered screen area inside
    // the content box below the 36pt outer header, then tight-wrap to exact bezel + outer margins.
    let n = specs.len();
    let avail_w = (max_w - chrome_w).max(64.0);
    let avail_h = (max_h - chrome_h).max(64.0);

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
                (cell_w - BEZEL_PAD * 2.0).max(16.0),
                (cell_h - BEZEL_PAD * 2.0).max(16.0),
                s.device_width.max(1) as f32,
                s.device_height.max(1) as f32,
            );
            total_area += sw * sh;
            max_bezel_w = max_bezel_w.max(sw + BEZEL_PAD * 2.0);
            max_bezel_h = max_bezel_h.max(sh + BEZEL_PAD * 2.0);
        }

        if total_area > best_area {
            best_area = total_area;
            let win_w = (max_bezel_w * cols as f32 + gap_w + chrome_w)
                .min(max_w)
                .round()
                .max(260.0_f32.min(max_w));
            let win_h = (max_bezel_h * rows as f32 + gap_h + chrome_h)
                .min(max_h)
                .round()
                .max(300.0_f32.min(max_h));
            best_win = (win_w, win_h);
        }
    }

    best_win
}

/// Computes the complete window layout (tile grid + external outer hover chrome shell) in logical
/// points for `0..=15+` devices.
pub fn compute_window_layout(viewport_w: f32, viewport_h: f32, specs: &[TileSpec]) -> WindowLayout {
    if viewport_w <= 1.0 || viewport_h <= 1.0 {
        return WindowLayout {
            tiles: Vec::new(),
            chrome: build_empty_outer_chrome(viewport_w.max(0.0), viewport_h.max(0.0)),
        };
    }

    if specs.is_empty() {
        return WindowLayout {
            tiles: Vec::new(),
            chrome: build_empty_outer_chrome(viewport_w, viewport_h),
        };
    }

    let n = specs.len();
    let header_h = OUTER_HEADER_HEIGHT.min((viewport_h * 0.25).max(0.0));
    let avail_w = (viewport_w - OUTER_SHELL_MARGIN * 2.0).max(32.0);
    let avail_h = (viewport_h - header_h - OUTER_SHELL_MARGIN).max(32.0);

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
    let origin_x = OUTER_SHELL_MARGIN + ((avail_w - grid_w) * 0.5).max(0.0);
    let origin_y = header_h + ((avail_h - grid_h) * 0.5).max(0.0);

    let mut tiles = Vec::with_capacity(n);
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
            (8.0, 8.0 + BEZEL_PAD * 0.7)
        } else {
            let sr = (screen_w.min(screen_h) * 0.12).clamp(10.0, 42.0);
            (sr, sr + BEZEL_PAD)
        };

        tiles.push(TileLayout {
            device_id: spec.device_id.clone(),
            bezel_rect,
            screen_rect,
            approval_pill_rect,
            bezel_radius,
            screen_radius,
            device_width: dev_w,
            device_height: dev_h,
            is_desktop: spec.is_desktop,
        });
    }

    let chrome = build_outer_chrome_for_tiles(viewport_w, viewport_h, header_h, rows, &tiles);
    WindowLayout { tiles, chrome }
}

/// Computes responsive grid tile layouts in logical pixels for `1..=15+` devices.
pub fn compute_grid_layout(
    viewport_w: f32,
    viewport_h: f32,
    specs: &[TileSpec],
) -> Vec<TileLayout> {
    compute_window_layout(viewport_w, viewport_h, specs).tiles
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
        tile_close_buttons: Vec::new(),
    }
}

fn build_outer_chrome_for_tiles(
    viewport_w: f32,
    viewport_h: f32,
    header_h: f32,
    rows: usize,
    tiles: &[TileLayout],
) -> OuterChromeLayout {
    let mut min_bezel_x = f32::INFINITY;
    let mut max_bezel_r = f32::NEG_INFINITY;
    let mut min_bezel_y = f32::INFINITY;
    let mut max_bezel_b = f32::NEG_INFINITY;
    let mut min_screen_y = f32::INFINITY;
    let mut max_bezel_radius = 16.0f32;

    for tile in tiles {
        min_bezel_x = min_bezel_x.min(tile.bezel_rect.x);
        max_bezel_r = max_bezel_r.max(tile.bezel_rect.right());
        min_bezel_y = min_bezel_y.min(tile.bezel_rect.y);
        max_bezel_b = max_bezel_b.max(tile.bezel_rect.bottom());
        min_screen_y = min_screen_y.min(tile.screen_rect.y);
        max_bezel_radius = max_bezel_radius.max(tile.bezel_radius);
    }

    let shell_x = (min_bezel_x - OUTER_SHELL_MARGIN).max(0.0);
    let shell_y = (min_bezel_y - header_h).max(0.0);
    let shell_r = (max_bezel_r + OUTER_SHELL_MARGIN).min(viewport_w);
    let shell_b = (max_bezel_b + OUTER_SHELL_MARGIN).min(viewport_h);
    let shell_rect = Rect {
        x: shell_x,
        y: shell_y,
        w: (shell_r - shell_x).max(0.0),
        h: (shell_b - shell_y).max(0.0),
    };

    // Concentric outer corner radius matching the phone bezel radius + outer shell margin,
    // clamped cleanly so top-left traffic lights always sit comfortably inside the corner arc.
    let shell_radius = (max_bezel_radius + OUTER_SHELL_MARGIN)
        .min(shell_rect.w * 0.22)
        .min(shell_rect.h * 0.22)
        .clamp(12.0, 46.0);

    // Strictly above every tile's bezel_rect.y (and therefore >= BEZEL_PAD above screen_rect.y).
    let header_rect = Rect {
        x: shell_rect.x,
        y: shell_rect.y,
        w: shell_rect.w,
        h: (min_bezel_y - shell_rect.y).max(0.0),
    };

    // Subtle top-edge trigger lip along the top bezel rim, strictly above every screen_rect.y.
    let safe_lip_h = OUTER_TOP_TRIGGER_LIP.min((min_screen_y - min_bezel_y - 0.5).max(0.0));
    let top_trigger_lip = Rect {
        x: min_bezel_x,
        y: min_bezel_y,
        w: (max_bezel_r - min_bezel_x).max(0.0),
        h: safe_lip_h,
    };

    let (close_button, minimize_button, zoom_button, traffic_light_cluster_rect) =
        compute_traffic_lights(shell_rect, shell_radius, header_rect);

    // Multi-device single-row grids (>= 2 phones side-by-side): place a subtle per-tile close dot
    // strictly inside the external top header directly above each tile's top-right edge (never
    // overlapping the window traffic lights and NEVER inside any phone screen).
    let mut tile_close_buttons = Vec::new();
    if tiles.len() >= 2 && rows == 1 && header_rect.h >= TRAFFIC_LIGHT_DIAMETER + 4.0 {
        let cy = header_rect.y + header_rect.h * 0.5;
        let min_x_after_tl = zoom_button.cx + zoom_button.radius + TRAFFIC_LIGHT_RADIUS + 10.0;
        for tile in tiles {
            let cx = tile.bezel_rect.right() - 14.0;
            let btn = CircleButton {
                cx,
                cy,
                radius: TRAFFIC_LIGHT_RADIUS,
            };
            let fits_horizontally =
                cx >= min_x_after_tl && cx + btn.radius + 4.0 <= shell_rect.right();
            let inside_rounded_top_right = point_in_rounded_rect(
                shell_rect,
                shell_radius,
                cx + btn.radius * 0.75,
                cy - btn.radius * 0.75,
            );
            if fits_horizontally && inside_rounded_top_right {
                tile_close_buttons.push(TileCloseButton {
                    device_id: tile.device_id.clone(),
                    button: btn,
                });
            }
        }
    }

    OuterChromeLayout {
        shell_rect,
        shell_radius,
        header_rect,
        top_trigger_lip,
        close_button,
        minimize_button,
        zoom_button,
        traffic_light_cluster_rect,
        tile_close_buttons,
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
    fn ideal_window_size_reserves_outer_header_and_margins_for_single_and_multi_phone() {
        let iphone = vec![TileSpec {
            device_id: "ios:12pro".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let (w, h) = compute_ideal_window_size(&iphone, 1440.0, 900.0);
        assert!(h <= 900.0 * 0.82, "window height {h} exceeds 82% of 900pt");
        assert!(w < h, "single iPhone window must be portrait ({w}x{h})");

        let wl = compute_window_layout(w, h, &iphone);
        assert_eq!(wl.tiles.len(), 1);
        let tile = &wl.tiles[0];
        let chrome = &wl.chrome;

        // Exact 36pt top outer header strictly above the phone bezel and 8pt left/right/bottom margins.
        assert!((chrome.header_rect.h - OUTER_HEADER_HEIGHT).abs() < 0.5);
        assert!((tile.bezel_rect.y - OUTER_HEADER_HEIGHT).abs() < 0.5);
        assert!((tile.bezel_rect.x - OUTER_SHELL_MARGIN).abs() < 1.0);
        assert!(((w - tile.bezel_rect.right()) - OUTER_SHELL_MARGIN).abs() < 1.0);
        assert!(((h - tile.bezel_rect.bottom()) - OUTER_SHELL_MARGIN).abs() < 1.0);

        // Two phones scale wider cleanly while preserving outer margins.
        let two_phones = vec![iphone[0].clone(), iphone[0].clone()];
        let (w2, h2) = compute_ideal_window_size(&two_phones, 1440.0, 900.0);
        assert!(w2 > w * 1.8 && w2 <= 1440.0 * 0.90);
        assert!(h2 <= 900.0 * 0.82);
    }

    #[test]
    fn outer_chrome_and_traffic_lights_have_zero_overlap_with_any_screen_across_1_to_15_and_dpis() {
        for count in 1..=15 {
            let specs = phone_specs(count);
            let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
            let wl = compute_window_layout(vw, vh, &specs);
            assert_eq!(wl.tiles.len(), count);
            let chrome = &wl.chrome;

            // Verify exact macOS traffic-light geometry (12pt diameter, 20pt center-to-center, centered in 36pt header).
            assert_eq!(chrome.close_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
            assert_eq!(chrome.minimize_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
            assert_eq!(chrome.zoom_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
            assert!(
                ((chrome.minimize_button.cx - chrome.close_button.cx) - TRAFFIC_LIGHT_SPACING)
                    .abs()
                    < 1e-4
            );
            assert!(
                ((chrome.zoom_button.cx - chrome.minimize_button.cx) - TRAFFIC_LIGHT_SPACING).abs()
                    < 1e-4
            );
            let expected_cy = chrome.header_rect.y + chrome.header_rect.h * 0.5;
            assert!((chrome.close_button.cy - expected_cy).abs() < 1e-4);
            assert!((chrome.minimize_button.cy - expected_cy).abs() < 1e-4);
            assert!((chrome.zoom_button.cy - expected_cy).abs() < 1e-4);

            // Traffic light dots sit strictly inside the rounded outer shell contour.
            for btn in [
                chrome.close_button,
                chrome.minimize_button,
                chrome.zoom_button,
            ] {
                assert!(
                    chrome.contains_rounded_shell(btn.cx, btn.cy),
                    "count={count}: traffic light center outside rounded shell"
                );
                assert!(
                    chrome.header_rect.contains(btn.cx, btn.cy - btn.radius)
                        && chrome.header_rect.contains(btn.cx, btn.cy + btn.radius),
                    "count={count}: traffic light escapes header_rect vertically"
                );
            }

            // ZERO pixel intersection between ANY outer chrome element and ANY phone screen_rect
            // across 1x, 2x, and 3x physical DPIs!
            for tile in &wl.tiles {
                assert!(
                    !chrome.header_rect.intersects(tile.screen_rect),
                    "count={count}: header_rect overlapped screen_rect of {}",
                    tile.device_id
                );
                assert!(
                    !chrome.header_rect.intersects(tile.bezel_rect),
                    "count={count}: header_rect overlapped bezel_rect of {}",
                    tile.device_id
                );
                assert!(
                    !chrome.top_trigger_lip.intersects(tile.screen_rect),
                    "count={count}: top_trigger_lip overlapped screen_rect of {}",
                    tile.device_id
                );
                assert!(
                    !chrome
                        .close_button
                        .bounding_rect()
                        .intersects(tile.screen_rect),
                    "count={count}: close_button overlapped screen_rect"
                );
                assert!(
                    !chrome
                        .minimize_button
                        .bounding_rect()
                        .intersects(tile.screen_rect),
                    "count={count}: minimize_button overlapped screen_rect"
                );
                assert!(
                    !chrome
                        .zoom_button
                        .bounding_rect()
                        .intersects(tile.screen_rect),
                    "count={count}: zoom_button overlapped screen_rect"
                );
                assert!(
                    !chrome
                        .traffic_light_cluster_rect
                        .intersects(tile.screen_rect),
                    "count={count}: traffic_light_cluster_rect overlapped screen_rect"
                );

                for tbtn in &chrome.tile_close_buttons {
                    assert!(
                        !tbtn.button.bounding_rect().intersects(tile.screen_rect),
                        "count={count}: tile_close_button overlapped screen_rect"
                    );
                    assert!(
                        chrome.header_rect.contains(tbtn.button.cx, tbtn.button.cy),
                        "count={count}: tile_close_button must stay strictly inside header_rect"
                    );
                }

                // Verify at 1x, 2x, and 3x physical DPI that the very top pixel of every phone screen
                // NEVER hits the outer header and ALWAYS hits the phone screen at device_y == 0!
                let top_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
                let top_y = tile.screen_rect.y;
                for &scale in &[1.0_f64, 2.0_f64, 3.0_f64] {
                    let (lx, ly) =
                        physical_to_logical(top_cx as f64 * scale, top_y as f64 * scale, scale);
                    assert_eq!(
                        chrome.hit_test_header(lx, ly),
                        None,
                        "count={count} scale={scale}: top pixel of screen falsely hit header"
                    );
                    assert!(
                        !chrome.is_in_reveal_trigger(lx, ly),
                        "count={count} scale={scale}: top pixel of screen must not be in reveal trigger"
                    );
                    let hit = hit_test_physical(
                        &wl.tiles,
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
    fn header_hit_test_routes_traffic_lights_drag_and_multi_device_tile_close() {
        let specs = phone_specs(2);
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, &specs);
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

        // Open header drag space between traffic lights and tile close dots -> DragWindow
        let drag_x = chrome.zoom_button.cx + 40.0;
        let drag_y = chrome.header_rect.y + chrome.header_rect.h * 0.5;
        assert_eq!(
            chrome.hit_test_header(drag_x, drag_y),
            Some(HeaderAction::DragWindow)
        );
        assert!(!chrome.is_hovering_traffic_lights(drag_x, drag_y));

        // Multi-device single-row per-tile close buttons sit strictly inside header_rect above each tile.
        assert_eq!(chrome.tile_close_buttons.len(), 2);
        for (idx, tbtn) in chrome.tile_close_buttons.iter().enumerate() {
            assert_eq!(
                chrome.hit_test_header(tbtn.button.cx, tbtn.button.cy),
                Some(HeaderAction::CloseTile(tbtn.device_id.clone()))
            );
            assert_eq!(
                chrome.hovered_tile_close_index(tbtn.button.cx, tbtn.button.cy),
                Some(idx)
            );
        }

        // Empty state still provides valid traffic lights & header drag handle.
        let empty = compute_window_layout(340.0, 720.0, &[]);
        assert!(empty.tiles.is_empty());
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
                assert!(
                    a.bezel_rect.y >= OUTER_HEADER_HEIGHT - 0.5
                        && a.bezel_rect.bottom() <= vh + 0.5
                );

                let expected_aspect = 360.0 / 640.0;
                let actual_aspect = a.screen_rect.w / a.screen_rect.h;
                assert!(
                    (actual_aspect - expected_aspect).abs() < 0.02,
                    "count={count} tile={i} aspect mismatch: {actual_aspect} vs {expected_aspect}"
                );

                for b in &tiles[i + 1..] {
                    assert!(
                        !a.bezel_rect.intersects(b.bezel_rect),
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
                        assert!(
                            !a.bezel_rect.intersects(b.bezel_rect),
                            "overlap at count={count} on {mon_w}x{mon_h}"
                        );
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
