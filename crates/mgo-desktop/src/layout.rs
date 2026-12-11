//! Independent per-phone floating window geometry, single-frame bloom-on-hover chrome
//! (authentic Apple iPhone Mirroring style), smart auto-staggered multi-window placement, and
//! HiDPI-aware hit-testing.
//!
//! Geometry model (ZERO black border in idle, ONE single blooming frame on hover!):
//! - Every connected phone owns its OWN independent frameless transparent floating window (NEVER
//!   wrapping multiple phones inside one shared box).
//! - Permanent inner bezel thickness is strictly `0.0pt` (`BEZEL_PAD == 0.0`):
//!   - Top reserves `36.0pt` (`OUTER_HEADER_HEIGHT` / `TOP_HEADER_HEIGHT`) transparent space
//!     strictly above `screen_rect` (`screen_rect.y == 36.0`).
//!   - Left, right, and bottom reserve `6.0pt` (`FRAME_PAD == OUTER_SHELL_MARGIN == 6.0`)
//!     transparent outer space around `screen_rect` (`screen_rect.x == 6.0`,
//!     `screen_rect.w == window_w - 12.0`, `screen_rect.h == window_h - 42.0`).
//!   - `screen_rect` is 100% stationary — the live phone display NEVER moves a single pixel!
//! - When idle (`hover_progress == 0.0`), ZERO dark bezel or frame is drawn around `screen_rect`:
//!   only the pure rounded phone display floats cleanly on the desktop (with platform-accurate
//!   `screen_radius`: iOS ~34–38pt, Android/HarmonyOS ~18–22pt, Desktop ~14pt). Clicking anywhere
//!   inside `screen_rect` (including the very top status bar / Dynamic Island pixel
//!   `y == screen_rect.y == 36.0`) ALWAYS dispatches to the phone.
//! - When hovering ONLY this window's top 36pt header band (`y < 36.0`, strictly above
//!   `screen_rect`), ONE single unified dark obsidian frame smoothly blooms outward & upward from
//!   `screen_rect` (`left: 6 -> 0`, `right: w-6 -> w`, `top: 36 -> 0`, `bottom: h-6 -> h`), its
//!   top corners interpolate from `screen_radius` to a crisp `12.0pt` macOS rounded square, its
//!   bottom corners expand concentrically (`screen_radius + 6.0 * p`), and the 3 macOS traffic
//!   lights fade in cleanly strictly inside the revealed 36pt top bar (`y < 36.0`).

use mgo_core::Platform;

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

/// Top transparent header space strictly above `screen_rect` in logical points (`36.0pt`).
pub const OUTER_HEADER_HEIGHT: f32 = 36.0;
/// Alias for `OUTER_HEADER_HEIGHT` (`36.0pt` top hover header cap strictly above `screen_rect`).
pub const TOP_HEADER_HEIGHT: f32 = OUTER_HEADER_HEIGHT;
/// Sleek modest dark border thickness around left, right, and bottom of `screen_rect` that ONLY
/// blooms into view when hovered (`6.0pt`; `0.0pt` in idle state — pure floating rounded display!).
pub const FRAME_PAD: f32 = 6.0;
/// Left, right, and bottom transparent outer padding reserved for the hover-bloom frame (`6.0pt`).
pub const OUTER_SHELL_MARGIN: f32 = FRAME_PAD;
/// Crisp macOS standard titlebar top corner radius when the single frame blooms upward on top
/// hover (`12.0pt`). Intentionally small and independent of the phone display corner radius so
/// the revealed top bar stays clean and never crowds the top-left red close button.
pub const OUTER_SHELL_TOP_RADIUS: f32 = 12.0;
/// Hover trigger stays strictly in `y < 36.0` above `screen_rect` (`0.0pt` lip into screen).
pub const OUTER_TOP_TRIGGER_LIP: f32 = 0.0;
/// Permanent idle inner bezel thickness around the phone display (`0.0pt` — ZERO black bezel in
/// idle and ZERO double-layered nested box in hover!).
pub const BEZEL_PAD: f32 = 0.0;
/// Authentic macOS traffic-light button diameter (`12.0pt`).
pub const TRAFFIC_LIGHT_DIAMETER: f32 = 12.0;
/// Authentic macOS traffic-light button radius (`6.0pt`).
pub const TRAFFIC_LIGHT_RADIUS: f32 = TRAFFIC_LIGHT_DIAMETER * 0.5;
/// Center-to-center spacing between adjacent macOS traffic lights (`20.0pt`).
pub const TRAFFIC_LIGHT_SPACING: f32 = 20.0;
/// Top-right navigation button logical hit-box width & height (`24.0 x 24.0pt`), vertically
/// centered inside the 36pt top hover header bar (`y = 18.0pt`).
pub const TOP_NAV_BUTTON_SIZE: f32 = 24.0;
/// Center-to-center spacing between adjacent top-right navigation buttons (`28.0pt`).
pub const TOP_NAV_BUTTON_SPACING: f32 = 28.0;
/// Rightmost top-right navigation button (`AppSwitch`) horizontal center inset from the outer
/// shell right edge (`20.0pt`).
pub const TOP_NAV_RIGHT_INSET: f32 = 20.0;
/// Clean horizontal gap between adjacent independent floating phone windows in logical points.
pub const WINDOW_HORIZONTAL_GAP: f32 = 20.0;
/// Horizontal cascade step when spawning additional windows after a row overflows monitor width.
pub const WINDOW_CASCADE_STEP_X: f32 = 28.0;
/// Vertical cascade step when spawning additional windows after a row overflows monitor width.
pub const WINDOW_CASCADE_STEP_Y: f32 = 28.0;

/// Authentic Apple iPhone display corner radius fallback ratio (`~0.112 * screen_w`, ~34–38pt)
/// used ONLY when `Platform::Ios` lacks an exact hardware ProductType / runner measurement.
const IOS_SCREEN_CORNER_RATIO: f32 = 0.112;
const IOS_SCREEN_CORNER_MIN: f32 = 10.0;
const IOS_SCREEN_CORNER_MAX: f32 = 38.0;

/// First traffic-light (red close) horizontal center inset from the outer shell left edge (`19.0pt`),
/// giving generous 13pt left / 12pt top / 12pt bottom macOS breathing room away from the crisp 12pt
/// top-left outer shell corner.
const TRAFFIC_LIGHT_MIN_LEFT_INSET: f32 = 19.0;
const TRAFFIC_LIGHT_HIT_SLOP: f32 = 1.0;

/// Independent per-corner rounded-rectangle radii in logical points.
///
/// Matches the WGSL `sd_rounded_box_4r` convention via [`CornerRadii::to_wgsl_vec4`], where
/// `r = vec4<f32>(top_right, bottom_right, top_left, bottom_left)` in Y-down screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CornerRadii {
    pub const fn uniform(r: f32) -> Self {
        Self {
            top_left: r,
            top_right: r,
            bottom_right: r,
            bottom_left: r,
        }
    }

    pub const fn symmetric_vertical(top: f32, bottom: f32) -> Self {
        Self {
            top_left: top,
            top_right: top,
            bottom_right: bottom,
            bottom_left: bottom,
        }
    }

    pub const fn from_tl_tr_br_bl(radii: [f32; 4]) -> Self {
        Self {
            top_left: radii[0],
            top_right: radii[1],
            bottom_right: radii[2],
            bottom_left: radii[3],
        }
    }

    pub const fn to_tl_tr_br_bl(self) -> [f32; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }

    pub fn max_radius(self) -> f32 {
        self.top_left
            .max(self.top_right)
            .max(self.bottom_right)
            .max(self.bottom_left)
    }

    /// Encodes corners in the exact Inigo Quilez WGSL `sd_rounded_box_4r` vector order:
    /// `[top_right, bottom_right, top_left, bottom_left]`.
    pub const fn to_wgsl_vec4(self) -> [f32; 4] {
        [
            self.top_right,
            self.bottom_right,
            self.top_left,
            self.bottom_left,
        ]
    }
}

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

/// Interactive top-right navigation buttons inside the 36pt top hover header bar,
/// ordered strictly FROM RIGHT TO LEFT:
/// 1. Rightmost: [`TopNavButton::AppSwitch`] (切换多任务, layered cards icon) -> `"AppSwitch"`
/// 2. 2nd from right: [`TopNavButton::Home`] (回到主屏幕, 3x3 app grid icon) -> `"Home"`
/// 3. 3rd from right: [`TopNavButton::Back`] (返回, minimalist left chevron `<` icon) -> `"Back"`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TopNavButton {
    Back,
    Home,
    AppSwitch,
}

impl TopNavButton {
    /// Canonical key name dispatched via `Action::Key` / `HumanInputEvent::KeyPress`.
    pub const fn action_key(self) -> &'static str {
        match self {
            Self::Back => "Back",
            Self::Home => "Home",
            Self::AppSwitch => "AppSwitch",
        }
    }

    /// Encodes the hovered top-right nav button index for `QUAD_WGSL` Mode 7 (`0.0` = none).
    pub const fn wgsl_index(self) -> f32 {
        match self {
            Self::Back => 1.0,
            Self::Home => 2.0,
            Self::AppSwitch => 3.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderAction {
    /// Red macOS traffic light: closes ONLY this phone window.
    CloseWindow,
    /// Yellow macOS traffic light: minimizes ONLY this phone window.
    MinimizeWindow,
    /// 3rd macOS traffic light: toggles per-window Always-on-Top pin state.
    TogglePin,
    /// Top-right navigation button (right-to-left: AppSwitch, Home, Back).
    NavButton(TopNavButton),
    /// Remaining top outer header drag handle (`window.drag_window()`).
    DragWindow,
}

/// Animated single unified hover-bloom frame silhouette at a given `hover_progress` (`0.0..=1.0`).
///
/// - `hover_progress == 0.0` (idle): collapses flush to `screen_rect` (`x=6, y=36, w=window_w-12,
///   h=window_h-42`) with uniform `screen_radius` on all 4 corners and alpha `0.0` (completely
///   invisible -> ZERO black border in idle!).
/// - `hover_progress == 1.0` (hover-revealed): blooms outward & upward into ONE unified dark
///   obsidian frame spanning `(0, 0, window_w, window_h)` with crisp `12.0pt` top corners and
///   concentric `screen_radius + 6.0pt` bottom corners (`ZERO` second nested inner bezel!).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnifiedBezelGeometry {
    pub rect: Rect,
    pub radii: CornerRadii,
    /// Height of the revealed top header bar strictly above `screen_rect.y` (`0.0..=36.0pt`).
    pub extended_cap_h: f32,
}

/// Geometry of the single bloom-on-hover frame & top traffic-light header bar for one independent
/// floating phone window.
///
/// When revealed (`hover_progress == 1.0`), this single unified frame spans `shell_rect`
/// (`x=0, y=0, w=window_w, h=window_h`) with asymmetric vertical corners:
/// - Top-left & top-right: crisp macOS titlebar radius (`<= 12.0pt`).
/// - Bottom-left & bottom-right: concentric `screen_radius + FRAME_PAD` (`+6.0pt`), ZERO nested
///   inner bezel box!
///
/// Every header rect and traffic-light button sits strictly above `screen_rect.y` (`y < 36.0`)
/// and has ZERO pixel intersection with `screen_rect`.
#[derive(Debug, Clone, PartialEq)]
pub struct OuterChromeLayout {
    pub shell_rect: Rect,
    pub shell_radii: CornerRadii,
    pub bezel_rect: Rect,
    pub bezel_radii: CornerRadii,
    pub header_rect: Rect,
    pub top_trigger_lip: Rect,
    pub close_button: CircleButton,
    pub minimize_button: CircleButton,
    pub pin_button: CircleButton,
    pub traffic_light_cluster_rect: Rect,
    /// 3rd-from-right top header button: Back (`<`) at `cx = shell_right - 76pt`.
    pub back_button: Rect,
    /// 2nd-from-right top header button: Home (`3x3` app grid) at `cx = shell_right - 48pt`.
    pub home_button: Rect,
    /// Rightmost top header button: App Switcher (layered cards) at `cx = shell_right - 20pt`.
    pub app_switch_button: Rect,
}

impl OuterChromeLayout {
    /// Returns the top corner radius when fully extended (`top_left == top_right <= 12.0pt`).
    pub fn top_corner_radius(&self) -> f32 {
        self.shell_radii.top_left
    }

    /// Returns the bottom-left corner radius when fully bloomed (`screen_bl + FRAME_PAD`).
    pub fn bottom_corner_radius(&self) -> f32 {
        self.shell_radii.bottom_left
    }

    /// Computes the single unified bloom-on-hover frame rectangle and 4-corner radii at
    /// `hover_progress` (`0.0` = collapsed flush into `screen_rect` with exact `screen_radii`
    /// and `fill_alpha == 0.0` + subtle translucent white hairline, `1.0` = smoothly bloomed
    /// outward `+6pt` sides/bottom & `+36pt` top to `(0, 0, w, h)`).
    pub fn unified_bezel_at(&self, hover_progress: f32) -> UnifiedBezelGeometry {
        let p = hover_progress.clamp(0.0, 1.0);
        let frame_left = self.bezel_rect.x + (self.shell_rect.x - self.bezel_rect.x) * p;
        let frame_right =
            self.bezel_rect.right() + (self.shell_rect.right() - self.bezel_rect.right()) * p;
        let frame_top = self.bezel_rect.y + (self.shell_rect.y - self.bezel_rect.y) * p;
        let frame_bottom =
            self.bezel_rect.bottom() + (self.shell_rect.bottom() - self.bezel_rect.bottom()) * p;

        let frame_w = (frame_right - frame_left).max(0.0);
        let frame_h = (frame_bottom - frame_top).max(0.0);
        let extended_cap_h = (self.bezel_rect.y - frame_top).max(0.0);

        let lerp = |a: f32, b: f32| a + (b - a) * p;
        let radii = CornerRadii {
            top_left: lerp(self.bezel_radii.top_left, self.shell_radii.top_left),
            top_right: lerp(self.bezel_radii.top_right, self.shell_radii.top_right),
            bottom_right: lerp(self.bezel_radii.bottom_right, self.shell_radii.bottom_right),
            bottom_left: lerp(self.bezel_radii.bottom_left, self.shell_radii.bottom_left),
        };

        UnifiedBezelGeometry {
            rect: Rect {
                x: frame_left,
                y: frame_top,
                w: frame_w,
                h: frame_h,
            },
            radii,
            extended_cap_h,
        }
    }

    /// Returns `true` iff `(lx, ly)` lies inside the asymmetric 4-corner rounded outer shell silhouette.
    pub fn contains_rounded_shell(&self, lx: f32, ly: f32) -> bool {
        point_in_rounded_rect_4r(self.shell_rect, self.shell_radii, lx, ly)
    }

    /// Returns `true` iff `(lx, ly)` lies strictly inside the external top header strip
    /// (`y < header_rect.bottom()`, strictly above `screen_rect.y == 36.0`) clipped to the
    /// rounded outer shell top corners.
    pub fn contains_header(&self, lx: f32, ly: f32) -> bool {
        self.header_rect.w > 0.0
            && self.header_rect.h > 0.0
            && lx >= self.header_rect.x
            && lx <= self.header_rect.right()
            && ly >= self.header_rect.y
            && ly < self.header_rect.bottom()
            && self.contains_rounded_shell(lx, ly)
    }

    /// Returns `true` iff `(lx, ly)` should reveal / hold open the hover-bloom frame
    /// (strictly inside `y < 36.0` above `screen_rect`).
    pub fn is_in_reveal_trigger(&self, lx: f32, ly: f32) -> bool {
        if self.contains_header(lx, ly) {
            return true;
        }
        self.top_trigger_lip.w > 0.0
            && self.top_trigger_lip.h > 0.0
            && lx >= self.top_trigger_lip.x
            && lx <= self.top_trigger_lip.right()
            && ly >= self.top_trigger_lip.y
            && ly < self.top_trigger_lip.bottom()
    }

    /// Returns `true` iff `(lx, ly)` hovers the top-left traffic-light button cluster (to display
    /// macOS SDF `"x"`, `"-"`, and pushpin hover glyphs inside the 3 dots).
    pub fn is_hovering_traffic_lights(&self, lx: f32, ly: f32) -> bool {
        self.traffic_light_cluster_rect.contains(lx, ly) && self.contains_rounded_shell(lx, ly)
    }

    /// Returns the logical hit-box rectangle for a top-right navigation button.
    pub fn nav_button_rect(&self, button: TopNavButton) -> Rect {
        match button {
            TopNavButton::Back => self.back_button,
            TopNavButton::Home => self.home_button,
            TopNavButton::AppSwitch => self.app_switch_button,
        }
    }

    /// Hit-tests the 3 top-right navigation buttons strictly inside the 36pt top header bar
    /// (right-to-left: `AppSwitch`, `Home`, `Back`).
    pub fn hit_test_nav_button(&self, lx: f32, ly: f32) -> Option<TopNavButton> {
        if !self.contains_header(lx, ly) {
            return None;
        }
        if self.app_switch_button.w > 0.0
            && self.app_switch_button.h > 0.0
            && self.app_switch_button.contains(lx, ly)
        {
            return Some(TopNavButton::AppSwitch);
        }
        if self.home_button.w > 0.0 && self.home_button.h > 0.0 && self.home_button.contains(lx, ly)
        {
            return Some(TopNavButton::Home);
        }
        if self.back_button.w > 0.0 && self.back_button.h > 0.0 && self.back_button.contains(lx, ly)
        {
            return Some(TopNavButton::Back);
        }
        None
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
            .pin_button
            .contains_with_slop(lx, ly, TRAFFIC_LIGHT_HIT_SLOP)
        {
            return Some(HeaderAction::TogglePin);
        }
        if let Some(nav) = self.hit_test_nav_button(lx, ly) {
            return Some(HeaderAction::NavButton(nav));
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

#[derive(Debug, Clone, PartialEq)]
pub struct TileSpec {
    pub device_id: String,
    pub device_width: u32,
    pub device_height: u32,
    pub platform: Option<Platform>,
    pub is_desktop: bool,
    /// Optional hardware display corner radii `[top_left, top_right, bottom_right, bottom_left]`
    /// in physical device pixels (`0.0` = exact square corner, `None` = unknown).
    pub display_corner_radii_px: Option<[f32; 4]>,
}

#[derive(Debug, Clone)]
pub struct TileLayout {
    pub device_id: String,
    pub bezel_rect: Rect,
    pub screen_rect: Rect,
    pub approval_pill_rect: Rect,
    pub bezel_radii: CornerRadii,
    pub screen_radii: CornerRadii,
    pub device_width: u32,
    pub device_height: u32,
    pub platform: Option<Platform>,
    pub is_desktop: bool,
    pub display_corner_radii_px: Option<[f32; 4]>,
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
        point_in_rounded_rect_4r(self.bezel_rect, self.bezel_radii, px, py)
    }

    /// Returns true if `(px, py)` falls inside this tile's visible rounded phone screen.
    pub fn contains_rounded_screen(&self, px: f32, py: f32) -> bool {
        point_in_rounded_rect_4r(self.screen_rect, self.screen_radii, px, py)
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

/// Exact CPU mirror of Inigo Quilez's WGSL `sd_rounded_box_4r` in Y-down screen coordinates
/// (`py < 0` is top, `py > 0` is bottom), using `r = [top_right, bottom_right, top_left, bottom_left]`.
///
/// Negative values lie inside the rounded rectangle, `0.0` lies on the exact boundary, and
/// positive values lie outside.
pub fn sd_rounded_box_4r(px: f32, py: f32, half_w: f32, half_h: f32, radii: CornerRadii) -> f32 {
    let max_r = half_w.min(half_h).max(0.0);
    let r = radii.to_wgsl_vec4();
    let (rx_top, rx_bottom) = if px > 0.0 { (r[0], r[1]) } else { (r[2], r[3]) };
    let rad = (if py > 0.0 { rx_bottom } else { rx_top }).clamp(0.0, max_r);
    let qx = px.abs() - half_w + rad;
    let qy = py.abs() - half_h + rad;
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    inside + outside - rad
}

/// Signed-distance 4-corner rounded-rectangle containment check matching `sd_rounded_box_4r`
/// in `renderer.rs`.
pub fn point_in_rounded_rect_4r(r: Rect, radii: CornerRadii, px: f32, py: f32) -> bool {
    if !r.contains(px, py) {
        return false;
    }
    let half_w = r.w * 0.5;
    let half_h = r.h * 0.5;
    // Clamp local offsets to `[-half_size, half_size]` so 1-ULP float rounding on exact rect edges
    // (`py == r.y` or `px == r.x`) never falsely rejects flat boundary pixels.
    let lx = (px - (r.x + half_w)).clamp(-half_w, half_w);
    let ly = (py - (r.y + half_h)).clamp(-half_h, half_h);
    sd_rounded_box_4r(lx, ly, half_w, half_h, radii) <= 1e-3
}

/// Signed-distance uniform rounded-rectangle containment check matching `sd_rounded_box` in `renderer.rs`.
pub fn point_in_rounded_rect(r: Rect, radius: f32, px: f32, py: f32) -> bool {
    point_in_rounded_rect_4r(r, CornerRadii::uniform(radius), px, py)
}

/// Computes exact hardware-proportional 4-corner display radii in logical points:
/// - When `display_corner_radii_px` is `Some([tl, tr, br, bl])` and `device_width_px > 0`, scales
///   every corner proportionally by `screen_w / device_width_px` clamped to `[0.0, max_safe_r]`.
///   - iPhone 12 Pro (`142px` on `1170px` at `311pt`): `37.7pt` exact Apple curve.
///   - Smartisan OE106 / OPPO PDYM20 (`0px`): `0.0pt` exact crisp square corners (ZERO clipping!).
///   - Android 12+ reporting `96px` on `1080px` at `300pt`: `26.7pt` exact hardware curve.
/// - When `display_corner_radii_px` is `None`:
///   - Android / HarmonyOS / Desktop / unknown: strict `0.0pt` zero-clipping safe default!
///   - iOS (`!is_desktop`): fallback to Apple standard proportional display curve only when
///     ProductType / runner measurement was unavailable.
pub fn compute_screen_corner_radii(
    screen_w: f32,
    screen_h: f32,
    device_width_px: u32,
    platform: Option<Platform>,
    is_desktop: bool,
    display_corner_radii_px: Option<[f32; 4]>,
) -> CornerRadii {
    let short_edge = screen_w.min(screen_h).max(0.0);
    let max_safe_r = (short_edge * 0.35).max(0.0);

    if let Some(px_radii) = display_corner_radii_px
        && device_width_px > 0
        && screen_w > 0.0
    {
        let scale = screen_w / (device_width_px as f32);
        let scaled = px_radii.map(|r_px| {
            let clean = if r_px.is_finite() && r_px > 0.0 {
                r_px
            } else {
                0.0
            };
            (clean * scale).clamp(0.0, max_safe_r)
        });
        return CornerRadii::from_tl_tr_br_bl(scaled);
    }

    if !is_desktop && matches!(platform, Some(Platform::Ios)) {
        let max_fallback = (short_edge * 0.25).max(0.0);
        let r = (short_edge * IOS_SCREEN_CORNER_RATIO)
            .clamp(
                IOS_SCREEN_CORNER_MIN.min(max_fallback),
                IOS_SCREEN_CORNER_MAX,
            )
            .min(max_fallback);
        return CornerRadii::uniform(r);
    }

    // Strict zero-clipping safe default for Android, HarmonyOS, Desktop, and unknown platforms!
    CornerRadii::uniform(0.0)
}

/// Computes the 0-device waiting placeholder display silhouette `(rect, radii)` inside the
/// transparent hover-bloom margins (`x=6, y=36, w=viewport_w-12, h=viewport_h-42`) so `layout.rs`
/// and `renderer.rs` stay geometrically identical.
pub fn placeholder_bezel_geometry(viewport_w: f32, viewport_h: f32) -> (Rect, CornerRadii) {
    let header_h = OUTER_HEADER_HEIGHT.min((viewport_h * 0.25).max(0.0));
    let bw = (viewport_w - OUTER_SHELL_MARGIN * 2.0).max(0.0);
    let bh = (viewport_h - header_h - OUTER_SHELL_MARGIN).max(0.0);
    let screen_radii = compute_screen_corner_radii(
        (bw - BEZEL_PAD * 2.0).max(16.0),
        (bh - BEZEL_PAD * 2.0).max(16.0),
        1170,
        Some(Platform::Ios),
        false,
        None,
    );
    let cap = bw.min(bh) * 0.5;
    let bezel_radii = CornerRadii::from_tl_tr_br_bl(
        screen_radii
            .to_tl_tr_br_bl()
            .map(|r| (r + BEZEL_PAD).min(cap)),
    );
    (
        Rect {
            x: OUTER_SHELL_MARGIN,
            y: header_h,
            w: bw,
            h: bh,
        },
        bezel_radii,
    )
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
/// phone window (or the 0-device waiting placeholder when `spec` is `None`), reserving transparent
/// outer padding (`36pt` top header + `6pt` left/right/bottom hover-bloom frame margin, with `0pt`
/// permanent idle inner bezel) while matching the phone's exact aspect ratio.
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
    let bezel_rect = Rect {
        x: OUTER_SHELL_MARGIN,
        y: header_h,
        w: (viewport_w - OUTER_SHELL_MARGIN * 2.0).max(0.0),
        h: (viewport_h - header_h - OUTER_SHELL_MARGIN).max(0.0),
    };

    let dev_w = spec.device_width.max(1);
    let dev_h = spec.device_height.max(1);
    // Stationary zero-bezel display (`BEZEL_PAD == 0.0`): fills `bezel_rect` exact edge-to-edge
    // (`x = FRAME_PAD (6.0)`, `y = TOP_HEADER_HEIGHT (36.0)`, `w = viewport_w - 12.0`,
    // `h = viewport_h - 42.0`) with zero permanent dark bezel and zero sub-pixel letterbox gap!
    let screen_rect = Rect {
        x: bezel_rect.x + BEZEL_PAD,
        y: bezel_rect.y + BEZEL_PAD,
        w: (bezel_rect.w - BEZEL_PAD * 2.0).max(0.0),
        h: (bezel_rect.h - BEZEL_PAD * 2.0).max(0.0),
    };
    let screen_w = screen_rect.w;
    let screen_h = screen_rect.h;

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

    // Hardware-exact per-corner inner display corner radii + smoothly concentric single bloom frame.
    let screen_radii = compute_screen_corner_radii(
        screen_w,
        screen_h,
        dev_w,
        spec.platform,
        spec.is_desktop,
        spec.display_corner_radii_px,
    );
    let bezel_cap = bezel_rect.w.min(bezel_rect.h) * 0.5;
    let bezel_radii = CornerRadii::from_tl_tr_br_bl(
        screen_radii
            .to_tl_tr_br_bl()
            .map(|r| (r + BEZEL_PAD).min(bezel_cap)),
    );

    let tile = TileLayout {
        device_id: spec.device_id.clone(),
        bezel_rect,
        screen_rect,
        approval_pill_rect,
        bezel_radii,
        screen_radii,
        device_width: dev_w,
        device_height: dev_h,
        platform: spec.platform,
        is_desktop: spec.is_desktop,
        display_corner_radii_px: spec.display_corner_radii_px,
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
    let (placeholder_rect, placeholder_bezel_radii) =
        placeholder_bezel_geometry(viewport_w, viewport_h);
    let shell_radii = compute_outer_shell_radii(shell_rect, placeholder_bezel_radii);
    let header_rect = Rect {
        x: shell_rect.x,
        y: shell_rect.y,
        w: shell_rect.w,
        h: header_h,
    };
    let top_trigger_lip = Rect {
        x: placeholder_rect.x,
        y: placeholder_rect.y,
        w: placeholder_rect.w,
        h: OUTER_TOP_TRIGGER_LIP.min(placeholder_rect.h * 0.2),
    };
    let (close_button, minimize_button, pin_button, traffic_light_cluster_rect) =
        compute_traffic_lights(shell_rect, shell_radii.top_left, header_rect);
    let zero = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    OuterChromeLayout {
        shell_rect,
        shell_radii,
        bezel_rect: placeholder_rect,
        bezel_radii: placeholder_bezel_radii,
        header_rect,
        top_trigger_lip,
        close_button,
        minimize_button,
        pin_button,
        traffic_light_cluster_rect,
        back_button: zero,
        home_button: zero,
        app_switch_button: zero,
    }
}

fn build_outer_chrome_for_tile(
    viewport_w: f32,
    viewport_h: f32,
    header_h: f32,
    tile: &TileLayout,
) -> OuterChromeLayout {
    // Single unified hover-bloom frame spanning `(0, 0, window_w, window_h)` when fully revealed
    // (`+FRAME_PAD` left/right/bottom, `+OUTER_HEADER_HEIGHT` top around stationary `screen_rect`).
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

    // Fully bloomed unified frame corners:
    // - Top-left & top-right: crisp macOS 12.0pt small rounded square.
    // - Bottom-left & bottom-right: concentric `screen_bl + FRAME_PAD` & `screen_br + FRAME_PAD` (`+6.0pt`).
    let shell_radii = compute_outer_shell_radii(shell_rect, tile.bezel_radii);

    // Strictly above `screen_rect.y` (`y in [0.0, 36.0)` -> ZERO overlap with phone screen!).
    let header_rect = Rect {
        x: shell_rect.x,
        y: shell_rect.y,
        w: shell_rect.w,
        h: (tile.bezel_rect.y - shell_rect.y).max(0.0),
    };

    // With `BEZEL_PAD == 0.0`, `top_trigger_lip` has zero height so hover trigger stays strictly
    // in `y < 36.0` above `screen_rect`.
    let safe_lip_h =
        OUTER_TOP_TRIGGER_LIP.min((tile.screen_rect.y - tile.bezel_rect.y - 0.5).max(0.0));
    let top_trigger_lip = Rect {
        x: tile.bezel_rect.x,
        y: tile.bezel_rect.y,
        w: tile.bezel_rect.w,
        h: safe_lip_h,
    };

    let (close_button, minimize_button, pin_button, traffic_light_cluster_rect) =
        compute_traffic_lights(shell_rect, shell_radii.top_left, header_rect);
    let (back_button, home_button, app_switch_button) =
        compute_top_nav_buttons(shell_rect, header_rect, traffic_light_cluster_rect);

    OuterChromeLayout {
        shell_rect,
        shell_radii,
        bezel_rect: tile.bezel_rect,
        bezel_radii: tile.bezel_radii,
        header_rect,
        top_trigger_lip,
        close_button,
        minimize_button,
        pin_button,
        traffic_light_cluster_rect,
        back_button,
        home_button,
        app_switch_button,
    }
}

/// Computes fully-extended 4-corner radii for the single unified hover-bloom frame:
/// - Top corners: crisp macOS standard titlebar radius (`OUTER_SHELL_TOP_RADIUS = 12.0pt`).
/// - Bottom corners: concentric `screen_bl + FRAME_PAD` & `screen_br + FRAME_PAD` (`+6.0pt`),
///   so square `0pt` screens (e.g. Smartisan OE106) cleanly get crisp `6.0pt` bottom corners!
fn compute_outer_shell_radii(shell_rect: Rect, bezel_radii: CornerRadii) -> CornerRadii {
    let top_cap = (shell_rect.w * 0.25).min(shell_rect.h * 0.25).max(0.0);
    let top_radius = OUTER_SHELL_TOP_RADIUS.min(top_cap);
    let bottom_cap = (shell_rect.w * 0.5)
        .min((shell_rect.h - top_radius).max(0.0))
        .max(0.0);
    let bottom_left = (bezel_radii.bottom_left + OUTER_SHELL_MARGIN).min(bottom_cap);
    let bottom_right = (bezel_radii.bottom_right + OUTER_SHELL_MARGIN).min(bottom_cap);
    CornerRadii {
        top_left: top_radius,
        top_right: top_radius,
        bottom_right,
        bottom_left,
    }
}

/// Computes the 3 macOS traffic light circles (12pt diameter, 20pt center-to-center spacing,
/// vertically centered in the 36pt outer header) comfortably inside the crisp 12pt top-left corner.
fn compute_traffic_lights(
    shell_rect: Rect,
    top_left_radius: f32,
    header_rect: Rect,
) -> (CircleButton, CircleButton, CircleButton, Rect) {
    let cy_local = header_rect.h * 0.5;
    let r = top_left_radius;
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
    let pin_button = CircleButton {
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
        w: (pin_button.cx + TRAFFIC_LIGHT_RADIUS + pad)
            - (close_button.cx - TRAFFIC_LIGHT_RADIUS - pad).max(shell_rect.x),
        h: (cluster_b - cluster_y).max(0.0),
    };

    (close_button, minimize_button, pin_button, cluster)
}

/// Computes the 3 top-right navigation button hit-boxes strictly inside the 36pt top hover header
/// bar (`y < 36.0`), ordered FROM RIGHT TO LEFT:
/// 1. `app_switch_button`: `cx = shell_right - 20pt` (rightmost)
/// 2. `home_button`: `cx = shell_right - 48pt` (2nd from right)
/// 3. `back_button`: `cx = shell_right - 76pt` (3rd from right)
///
/// Guarantees ZERO overlap with `traffic_light_cluster_rect` and `screen_rect`.
fn compute_top_nav_buttons(
    shell_rect: Rect,
    header_rect: Rect,
    traffic_light_cluster_rect: Rect,
) -> (Rect, Rect, Rect) {
    let zero = Rect {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };
    if header_rect.h < 8.0 || shell_rect.w < 160.0 {
        return (zero, zero, zero);
    }

    let btn_w = TOP_NAV_BUTTON_SIZE;
    let btn_h = TOP_NAV_BUTTON_SIZE.min(header_rect.h);
    let half_w = btn_w * 0.5;
    let half_h = btn_h * 0.5;
    let cy = header_rect.y + header_rect.h * 0.5;
    let y = (cy - half_h).max(header_rect.y);

    let app_switch_cx = shell_rect.right() - TOP_NAV_RIGHT_INSET;
    let home_cx = app_switch_cx - TOP_NAV_BUTTON_SPACING;
    let back_cx = home_cx - TOP_NAV_BUTTON_SPACING;

    // Fail closed if an extremely degenerate window width would crowd the left traffic lights.
    if back_cx - half_w <= traffic_light_cluster_rect.right() + 4.0 {
        return (zero, zero, zero);
    }

    let make_rect = |cx: f32| Rect {
        x: cx - half_w,
        y,
        w: btn_w,
        h: btn_h,
    };

    (
        make_rect(back_cx),
        make_rect(home_cx),
        make_rect(app_switch_cx),
    )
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
        let platform = if id.starts_with("ios:") {
            Some(Platform::Ios)
        } else if id.starts_with("android:") {
            Some(Platform::Android)
        } else if id.starts_with("harmony:") {
            Some(Platform::HarmonyOs)
        } else {
            Some(Platform::Android)
        };
        TileSpec {
            device_id: id.to_string(),
            device_width: w,
            device_height: h,
            platform,
            is_desktop: false,
            display_corner_radii_px: None,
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

        // Exact 36pt top transparent header space + 6pt left/right/bottom hover-bloom padding
        // around stationary zero-bezel `screen_rect` (`BEZEL_PAD == 0.0`, `FRAME_PAD == 6.0`).
        assert_eq!(BEZEL_PAD, 0.0);
        assert_eq!(FRAME_PAD, 6.0);
        assert_eq!(OUTER_SHELL_MARGIN, 6.0);
        assert_eq!(TOP_HEADER_HEIGHT, 36.0);
        assert!((chrome.header_rect.h - OUTER_HEADER_HEIGHT).abs() < 1e-4);
        assert!((tile.screen_rect.x - FRAME_PAD).abs() < 1e-4);
        assert!((tile.screen_rect.y - OUTER_HEADER_HEIGHT).abs() < 1e-4);
        assert!((tile.screen_rect.w - (w - FRAME_PAD * 2.0)).abs() < 1e-4);
        assert!((tile.screen_rect.h - (h - OUTER_HEADER_HEIGHT - FRAME_PAD)).abs() < 1e-4);
        assert!((tile.screen_rect.right() - (w - FRAME_PAD)).abs() < 1e-4);
        assert!((tile.screen_rect.bottom() - (h - FRAME_PAD)).abs() < 1e-4);
        assert_eq!(tile.bezel_rect, tile.screen_rect);
        assert_eq!(tile.bezel_radii, tile.screen_radii);
        assert_eq!(chrome.shell_rect.x, 0.0);
        assert_eq!(chrome.shell_rect.y, 0.0);
        assert!((chrome.shell_rect.w - w).abs() < 1e-4);
        assert!((chrome.shell_rect.h - h).abs() < 1e-4);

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
                platform: Some(Platform::Macos),
                is_desktop: true,
                display_corner_radii_px: None,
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
                assert_eq!(chrome.pin_button.radius * 2.0, TRAFFIC_LIGHT_DIAMETER);
                assert!(
                    ((chrome.minimize_button.cx - chrome.close_button.cx) - TRAFFIC_LIGHT_SPACING)
                        .abs()
                        < 1e-4
                );
                assert!(
                    ((chrome.pin_button.cx - chrome.minimize_button.cx) - TRAFFIC_LIGHT_SPACING)
                        .abs()
                        < 1e-4
                );
                let expected_cy = chrome.header_rect.y + chrome.header_rect.h * 0.5;
                assert!((chrome.close_button.cy - expected_cy).abs() < 1e-4);
                assert!((chrome.minimize_button.cy - expected_cy).abs() < 1e-4);
                assert!((chrome.pin_button.cy - expected_cy).abs() < 1e-4);

                for btn in [
                    chrome.close_button,
                    chrome.minimize_button,
                    chrome.pin_button,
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
            chrome.hit_test_header(chrome.pin_button.cx, chrome.pin_button.cy),
            Some(HeaderAction::TogglePin)
        );
        assert!(chrome.is_hovering_traffic_lights(chrome.close_button.cx, chrome.close_button.cy));
        assert!(
            chrome.is_hovering_traffic_lights(chrome.minimize_button.cx, chrome.minimize_button.cy)
        );
        assert!(chrome.is_hovering_traffic_lights(chrome.pin_button.cx, chrome.pin_button.cy));

        // Open header drag space between left traffic lights and right nav buttons -> DragWindow.
        let drag_x = (chrome.traffic_light_cluster_rect.right() + chrome.back_button.x) * 0.5;
        let drag_y = chrome.header_rect.y + chrome.header_rect.h * 0.5;
        assert_eq!(
            chrome.hit_test_header(drag_x, drag_y),
            Some(HeaderAction::DragWindow)
        );
        assert!(!chrome.is_hovering_traffic_lights(drag_x, drag_y));

        // Top-right nav buttons hit-test strictly RIGHT-TO-LEFT: AppSwitch -> Home -> Back.
        for (btn, rect, key) in [
            (
                TopNavButton::AppSwitch,
                chrome.app_switch_button,
                "AppSwitch",
            ),
            (TopNavButton::Home, chrome.home_button, "Home"),
            (TopNavButton::Back, chrome.back_button, "Back"),
        ] {
            let cx = rect.x + rect.w * 0.5;
            let cy = rect.y + rect.h * 0.5;
            assert_eq!(btn.action_key(), key);
            assert_eq!(chrome.hit_test_nav_button(cx, cy), Some(btn));
            assert_eq!(
                chrome.hit_test_header(cx, cy),
                Some(HeaderAction::NavButton(btn))
            );
        }

        // Empty waiting placeholder still provides valid traffic lights & drag handle (no dead right buttons).
        let empty = compute_window_layout(340.0, 720.0, None);
        assert!(empty.tile.is_none());
        assert_eq!(empty.chrome.app_switch_button.w, 0.0);
        assert_eq!(
            empty.chrome.hit_test_header(340.0 - 20.0, 18.0),
            Some(HeaderAction::DragWindow)
        );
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
        assert_eq!(
            empty
                .chrome
                .hit_test_header(empty.chrome.pin_button.cx, empty.chrome.pin_button.cy),
            Some(HeaderAction::TogglePin)
        );
    }

    #[test]
    fn top_right_nav_buttons_order_non_overlap_and_narrow_window_safety() {
        let iphone = sample_phone("ios:narrow", 1170, 2532);
        for &(vw, vh) in &[
            (220.0_f32, 480.0_f32),
            (240.0, 520.0),
            (340.0, 720.0),
            (640.0, 360.0),
        ] {
            let wl = compute_window_layout(vw, vh, Some(&iphone));
            let tile = wl.tile.as_ref().expect("phone tile");
            let chrome = &wl.chrome;

            // Exact centers from right to left: w-20 (AppSwitch), w-48 (Home), w-76 (Back), y=18.
            let center_of = |r: Rect| (r.x + r.w * 0.5, r.y + r.h * 0.5);
            let (app_cx, app_cy) = center_of(chrome.app_switch_button);
            let (home_cx, home_cy) = center_of(chrome.home_button);
            let (back_cx, back_cy) = center_of(chrome.back_button);

            assert!((app_cx - (vw - TOP_NAV_RIGHT_INSET)).abs() < 1e-4);
            assert!((home_cx - (vw - TOP_NAV_RIGHT_INSET - TOP_NAV_BUTTON_SPACING)).abs() < 1e-4);
            assert!(
                (back_cx - (vw - TOP_NAV_RIGHT_INSET - TOP_NAV_BUTTON_SPACING * 2.0)).abs() < 1e-4
            );
            assert!((app_cy - 18.0).abs() < 1e-4);
            assert!((home_cy - 18.0).abs() < 1e-4);
            assert!((back_cy - 18.0).abs() < 1e-4);

            // Strict right-to-left ordering: AppSwitch > Home > Back.
            assert!(app_cx > home_cx && home_cx > back_cx);

            // Strictly non-overlapping with left traffic lights, with each other, and with screen_rect.
            assert!(
                !chrome
                    .traffic_light_cluster_rect
                    .intersects(chrome.back_button)
            );
            assert!(!chrome.back_button.intersects(chrome.home_button));
            assert!(!chrome.home_button.intersects(chrome.app_switch_button));
            assert!(
                chrome.back_button.x > chrome.traffic_light_cluster_rect.right() + 30.0,
                "narrow window {vw}pt must keep generous middle drag handle between left dots and right nav"
            );

            for nav_rect in [
                chrome.back_button,
                chrome.home_button,
                chrome.app_switch_button,
            ] {
                assert_eq!(nav_rect.w, TOP_NAV_BUTTON_SIZE);
                assert_eq!(nav_rect.h, TOP_NAV_BUTTON_SIZE);
                assert!(nav_rect.bottom() < tile.screen_rect.y);
                assert!(!nav_rect.intersects(tile.screen_rect));
                assert!(chrome.contains_rounded_shell(
                    nav_rect.x + nav_rect.w * 0.5,
                    nav_rect.y + nav_rect.h * 0.5
                ));
            }

            // Middle empty space between left 3 dots and right 3 nav buttons acts as DragWindow.
            let mid_drag_x =
                (chrome.traffic_light_cluster_rect.right() + chrome.back_button.x) * 0.5;
            assert_eq!(
                chrome.hit_test_header(mid_drag_x, 18.0),
                Some(HeaderAction::DragWindow)
            );
        }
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

    #[test]
    fn outer_shell_has_asymmetric_crisp_top_and_concentric_bottom_corners_across_platforms() {
        let cases = [
            TileSpec {
                display_corner_radii_px: Some([142.0; 4]),
                ..sample_phone("ios:12pro", 1170, 2532)
            },
            TileSpec {
                display_corner_radii_px: Some([165.0; 4]),
                ..sample_phone("ios:16promax", 1290, 2796)
            },
            TileSpec {
                display_corner_radii_px: Some([0.0; 4]),
                ..sample_phone("android:oppo", 1080, 2400)
            },
            TileSpec {
                display_corner_radii_px: Some([0.0; 4]),
                ..sample_phone("android:smartisan", 1080, 2160)
            },
            TileSpec {
                display_corner_radii_px: Some([120.0, 120.0, 96.0, 96.0]),
                ..sample_phone("android:pixel", 1080, 2400)
            },
            sample_phone("harmony:mate", 1260, 2720),
            TileSpec {
                device_id: "desktop:mac".to_string(),
                device_width: 1440,
                device_height: 900,
                platform: Some(Platform::Macos),
                is_desktop: true,
                display_corner_radii_px: None,
            },
        ];

        for spec in &cases {
            for &(mon_w, mon_h) in &[(1440.0_f32, 900.0_f32), (1920.0, 1080.0), (1280.0, 720.0)] {
                let (vw, vh) = compute_ideal_window_size(Some(spec), mon_w, mon_h);
                let wl = compute_window_layout(vw, vh, Some(spec));
                let tile = wl.tile.as_ref().expect("tile");
                let r = wl.chrome.shell_radii;

                // Top-left & top-right corners MUST be small crisp macOS titlebar corners <= 12.0pt,
                // completely independent of the phone display corner radius!
                assert_eq!(r.top_left, r.top_right);
                assert!(
                    (10.0..=12.0).contains(&r.top_left),
                    "{} on {mon_w}x{mon_h}: expected top corner in [10, 12], got {}",
                    spec.device_id,
                    r.top_left
                );
                assert_eq!(wl.chrome.top_corner_radius(), r.top_left);

                // Bottom-left & bottom-right corners MUST be smoothly concentric with the phone
                // screen (`screen_bl + FRAME_PAD`, `screen_br + FRAME_PAD`, `BEZEL_PAD == 0.0`!).
                assert_eq!(BEZEL_PAD, 0.0);
                assert_eq!(FRAME_PAD, 6.0);
                assert_eq!(OUTER_SHELL_MARGIN, FRAME_PAD);
                assert!(
                    (r.bottom_left - (tile.screen_radii.bottom_left + FRAME_PAD)).abs() < 1e-3,
                    "{} on {mon_w}x{mon_h}: bottom_left {} != screen_bl + FRAME_PAD ({})",
                    spec.device_id,
                    r.bottom_left,
                    tile.screen_radii.bottom_left + FRAME_PAD
                );
                assert!(
                    (r.bottom_right - (tile.screen_radii.bottom_right + FRAME_PAD)).abs() < 1e-3,
                    "{} on {mon_w}x{mon_h}: bottom_right {} != screen_br + FRAME_PAD ({})",
                    spec.device_id,
                    r.bottom_right,
                    tile.screen_radii.bottom_right + FRAME_PAD
                );

                // Verify WGSL vector order: [top_right, bottom_right, top_left, bottom_left].
                assert_eq!(
                    r.to_wgsl_vec4(),
                    [r.top_right, r.bottom_right, r.top_left, r.bottom_left]
                );
            }
        }
    }

    #[test]
    fn single_unified_frame_blooms_outward_and_upward_from_stationary_zero_bezel_screen() {
        let cases: [Option<TileSpec>; 5] = [
            Some(TileSpec {
                display_corner_radii_px: Some([165.0; 4]),
                ..sample_phone("ios:15pro", 1179, 2556)
            }),
            Some(TileSpec {
                display_corner_radii_px: Some([0.0; 4]),
                ..sample_phone("android:smartisan", 1080, 2160)
            }),
            Some(TileSpec {
                display_corner_radii_px: Some([120.0, 120.0, 84.0, 84.0]),
                ..sample_phone("harmony:mate", 1260, 2720)
            }),
            Some(TileSpec {
                device_id: "desktop:mac".to_string(),
                device_width: 1440,
                device_height: 900,
                platform: Some(Platform::Macos),
                is_desktop: true,
                display_corner_radii_px: None,
            }),
            None, // 0-device waiting placeholder
        ];

        assert_eq!(BEZEL_PAD, 0.0);
        assert_eq!(FRAME_PAD, 6.0);
        assert_eq!(OUTER_SHELL_MARGIN, 6.0);
        assert_eq!(OUTER_TOP_TRIGGER_LIP, 0.0);
        for spec in &cases {
            let (vw, vh) = compute_ideal_window_size(spec.as_ref(), 1440.0, 900.0);
            let wl = compute_window_layout(vw, vh, spec.as_ref());
            let chrome = &wl.chrome;

            // Stationary screen / placeholder sits cleanly inside (6, 36, vw - 12, vh - 42).
            assert!((chrome.bezel_rect.x - FRAME_PAD).abs() < 1e-4);
            assert!((chrome.bezel_rect.y - OUTER_HEADER_HEIGHT).abs() < 1e-4);
            assert!((chrome.bezel_rect.w - (vw - FRAME_PAD * 2.0)).abs() < 1e-4);
            assert!((chrome.bezel_rect.h - (vh - OUTER_HEADER_HEIGHT - FRAME_PAD)).abs() < 1e-4);
            assert!((chrome.bezel_rect.right() - (vw - FRAME_PAD)).abs() < 1e-4);
            assert!((chrome.bezel_rect.bottom() - (vh - FRAME_PAD)).abs() < 1e-4);

            // At progress == 0.0 (idle): frame rect == screen_rect with exact 4-corner screen_radii!
            let idle = chrome.unified_bezel_at(0.0);
            assert_eq!(idle.rect, chrome.bezel_rect);
            assert_eq!(idle.radii, chrome.bezel_radii);
            assert_eq!(idle.extended_cap_h, 0.0);

            // Mid-flight interpolation (0.25, 0.5, 0.75): smoothly blooms outward on all 4 sides!
            for p in [0.25_f32, 0.5, 0.75] {
                let mid = chrome.unified_bezel_at(p);
                let expected_left = FRAME_PAD * (1.0 - p);
                let expected_right = vw - FRAME_PAD * (1.0 - p);
                let expected_top = OUTER_HEADER_HEIGHT * (1.0 - p);
                let expected_bottom = vh - FRAME_PAD * (1.0 - p);
                let expected_tl = chrome.bezel_radii.top_left
                    + (OUTER_SHELL_TOP_RADIUS - chrome.bezel_radii.top_left) * p;
                let expected_tr = chrome.bezel_radii.top_right
                    + (OUTER_SHELL_TOP_RADIUS - chrome.bezel_radii.top_right) * p;
                let expected_bl = chrome.bezel_radii.bottom_left + FRAME_PAD * p;
                let expected_br = chrome.bezel_radii.bottom_right + FRAME_PAD * p;
                assert!((mid.rect.x - expected_left).abs() < 1e-4);
                assert!((mid.rect.right() - expected_right).abs() < 1e-4);
                assert!((mid.rect.y - expected_top).abs() < 1e-4);
                assert!((mid.rect.bottom() - expected_bottom).abs() < 1e-4);
                assert!((mid.extended_cap_h - (OUTER_HEADER_HEIGHT * p)).abs() < 1e-4);
                assert!((mid.radii.top_left - expected_tl).abs() < 1e-4);
                assert!((mid.radii.top_right - expected_tr).abs() < 1e-4);
                assert!((mid.radii.bottom_left - expected_bl).abs() < 1e-4);
                assert!((mid.radii.bottom_right - expected_br).abs() < 1e-4);
            }

            // At progress == 1.0 (fully bloomed): spans exact (0, 0, vw, vh) with 12.0pt top
            // corners and concentric `screen_bottom_r + 6.0pt` bottom corners!
            let full = chrome.unified_bezel_at(1.0);
            assert_eq!(full.rect.x, 0.0);
            assert_eq!(full.rect.y, 0.0);
            assert!((full.rect.w - vw).abs() < 1e-4);
            assert!((full.rect.h - vh).abs() < 1e-4);
            assert!((full.rect.bottom() - vh).abs() < 1e-4);
            assert!((full.extended_cap_h - OUTER_HEADER_HEIGHT).abs() < 1e-4);
            assert!((full.radii.top_left - OUTER_SHELL_TOP_RADIUS).abs() < 1e-4);
            assert!((full.radii.top_right - OUTER_SHELL_TOP_RADIUS).abs() < 1e-4);
            assert!(
                (full.radii.bottom_left - (chrome.bezel_radii.bottom_left + FRAME_PAD)).abs()
                    < 1e-4
            );
            assert!(
                (full.radii.bottom_right - (chrome.bezel_radii.bottom_right + FRAME_PAD)).abs()
                    < 1e-4
            );

            // Hover trigger stays strictly in `y < 36.0` (never triggers on `y == 36.0`!).
            let cx = vw * 0.5;
            assert!(chrome.is_in_reveal_trigger(cx, OUTER_HEADER_HEIGHT - 0.5));
            assert!(!chrome.is_in_reveal_trigger(cx, OUTER_HEADER_HEIGHT));
            assert!(!chrome.contains_header(cx, OUTER_HEADER_HEIGHT));
            assert_eq!(chrome.hit_test_header(cx, OUTER_HEADER_HEIGHT), None);

            // Screen rect stays stationary at exact (6, 36, vw - 12, vh - 42) with zero overlap.
            if let Some(tile) = wl.tile.as_ref() {
                assert_eq!(tile.screen_rect, chrome.bezel_rect);
                assert_eq!(tile.screen_radii, chrome.bezel_radii);
                assert!(!chrome.header_rect.intersects(tile.screen_rect));
                assert!(
                    !chrome
                        .traffic_light_cluster_rect
                        .intersects(tile.screen_rect)
                );
            }
        }
    }

    #[test]
    fn hardware_proportional_screen_radii_scaling_and_zero_clipping_defaults() {
        // 1. iPhone 12 Pro (iPhone13,3: 142px @ 1170x2532 -> 142/1170 * screen_w ≈ 37.7pt at 311pt)
        let iphone_12_pro = TileSpec {
            device_id: "ios:12pro".to_string(),
            device_width: 1170,
            device_height: 2532,
            platform: Some(Platform::Ios),
            is_desktop: false,
            display_corner_radii_px: Some([142.0; 4]),
        };
        let (iw, ih) = compute_ideal_window_size(Some(&iphone_12_pro), 1440.0, 900.0);
        let ios_tile = compute_window_layout(iw, ih, Some(&iphone_12_pro))
            .tile
            .unwrap();
        let expected_ios = 142.0 * (ios_tile.screen_rect.w / 1170.0);
        assert!((ios_tile.screen_radii.top_left - expected_ios).abs() < 1e-3);
        assert!((37.0..=39.0).contains(&ios_tile.screen_radii.top_left));

        // 2. Smartisan OE106 (0px @ 1080x2160): exact 0.0pt square corners — ZERO status bar or
        //    battery icon clipping even 1pt from every display corner!
        let smartisan = TileSpec {
            device_id: "android:e946743d".to_string(),
            device_width: 1080,
            device_height: 2160,
            platform: Some(Platform::Android),
            is_desktop: false,
            display_corner_radii_px: Some([0.0; 4]),
        };
        let (sw, sh) = compute_ideal_window_size(Some(&smartisan), 1440.0, 900.0);
        let smartisan_wl = compute_window_layout(sw, sh, Some(&smartisan));
        let smartisan_tile = smartisan_wl.tile.as_ref().unwrap();
        assert_eq!(smartisan_tile.screen_radii, CornerRadii::uniform(0.0));
        let sr = smartisan_tile.screen_rect;
        // Exact extreme corners (1pt inset) remain 100% unclipped!
        assert!(smartisan_tile.contains_rounded_screen(sr.x + 1.0, sr.y + 1.0));
        assert!(smartisan_tile.contains_rounded_screen(sr.right() - 1.0, sr.y + 1.0));
        assert!(smartisan_tile.contains_rounded_screen(sr.x + 1.0, sr.bottom() - 1.0));
        assert!(smartisan_tile.contains_rounded_screen(sr.right() - 1.0, sr.bottom() - 1.0));
        // Hover frame for a 0pt square screen cleanly gets 12.0pt top corners & 6.0pt bottom corners!
        assert_eq!(
            smartisan_wl.chrome.shell_radii.top_left,
            OUTER_SHELL_TOP_RADIUS
        );
        assert_eq!(
            smartisan_wl.chrome.shell_radii.top_right,
            OUTER_SHELL_TOP_RADIUS
        );
        assert_eq!(smartisan_wl.chrome.shell_radii.bottom_left, FRAME_PAD);
        assert_eq!(smartisan_wl.chrome.shell_radii.bottom_right, FRAME_PAD);

        // 3. Android 12+ phone reporting 96px on 1080px at screen_w=300pt -> exact 26.67pt!
        let r_android = compute_screen_corner_radii(
            300.0,
            666.0,
            1080,
            Some(Platform::Android),
            false,
            Some([96.0, 96.0, 72.0, 72.0]),
        );
        assert!((r_android.top_left - (96.0 * 300.0 / 1080.0)).abs() < 1e-4);
        assert!((r_android.top_right - (96.0 * 300.0 / 1080.0)).abs() < 1e-4);
        assert!((r_android.bottom_right - (72.0 * 300.0 / 1080.0)).abs() < 1e-4);
        assert!((r_android.bottom_left - (72.0 * 300.0 / 1080.0)).abs() < 1e-4);

        // 4. Strict zero-clipping fallback when display_corner_radii_px is None:
        //    Android / HarmonyOS / Desktop / unknown -> 0.0pt; iOS -> Apple standard fallback.
        assert_eq!(
            compute_screen_corner_radii(300.0, 666.0, 1080, Some(Platform::Android), false, None),
            CornerRadii::uniform(0.0)
        );
        assert_eq!(
            compute_screen_corner_radii(300.0, 666.0, 1260, Some(Platform::HarmonyOs), false, None),
            CornerRadii::uniform(0.0)
        );
        assert_eq!(
            compute_screen_corner_radii(640.0, 400.0, 1440, Some(Platform::Macos), true, None),
            CornerRadii::uniform(0.0)
        );
        assert_eq!(
            compute_screen_corner_radii(300.0, 666.0, 1080, None, false, None),
            CornerRadii::uniform(0.0)
        );
        let ios_fallback =
            compute_screen_corner_radii(311.0, 673.0, 1170, Some(Platform::Ios), false, None);
        assert!((34.0..=38.0).contains(&ios_fallback.top_left));
    }

    #[test]
    fn traffic_light_has_generous_clearance_from_crisp_12pt_top_left_corner() {
        for spec in [
            sample_phone("ios:15pro", 1179, 2556),
            sample_phone("android:oppo", 1080, 2412),
        ] {
            let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
            let wl = compute_window_layout(vw, vh, Some(&spec));
            let chrome = &wl.chrome;
            let red = chrome.close_button;

            let local_cx = red.cx - chrome.shell_rect.x;
            let local_cy = red.cy - chrome.shell_rect.y;
            assert!(
                (18.0..=20.0).contains(&local_cx),
                "red button center x={local_cx} should sit comfortably in 18..=20pt"
            );
            assert!(
                (local_cy - 18.0).abs() < 0.25,
                "red button center y={local_cy} should sit vertically centered at 18pt"
            );

            // Exact SDF distance from red dot center to outer shell boundary MUST be <= -18.0pt
            // (so the 6pt-radius dot has >= 12.0pt clearance all around from shell edges & corner!).
            let half_w = chrome.shell_rect.w * 0.5;
            let half_h = chrome.shell_rect.h * 0.5;
            let sd_center = sd_rounded_box_4r(
                local_cx - half_w,
                local_cy - half_h,
                half_w,
                half_h,
                chrome.shell_radii,
            );
            let rim_clearance = -sd_center - red.radius;
            assert!(
                rim_clearance >= 11.9,
                "{}: red dot clearance to top-left corner/edge was only {rim_clearance}pt",
                spec.device_id
            );

            // Even the top-left-most point on the red button's circumference lies strictly inside
            // the shell with generous margin away from the 12pt corner curve!
            let diag = red.radius * std::f32::consts::FRAC_1_SQRT_2;
            let sd_tl_rim = sd_rounded_box_4r(
                (local_cx - diag) - half_w,
                (local_cy - diag) - half_h,
                half_w,
                half_h,
                chrome.shell_radii,
            );
            assert!(
                sd_tl_rim <= -12.0,
                "{}: red dot top-left rim must sit >= 12pt inside 12pt corner, got sd={sd_tl_rim}",
                spec.device_id
            );
        }
    }

    #[test]
    fn sd_rounded_box_4r_handles_each_quadrant_independently_and_continuously() {
        let half_w = 160.0_f32;
        let half_h = 340.0_f32;
        // Distinct radius on every single corner to prove zero quadrant mixups!
        let radii = CornerRadii {
            top_left: 10.0,
            top_right: 14.0,
            bottom_right: 36.0,
            bottom_left: 48.0,
        };
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: half_w * 2.0,
            h: half_h * 2.0,
        };

        // For each corner with radius R, the 45-degree boundary point sits at inset
        // d = R * (1 - 1/sqrt(2)) from both corner edges:
        // - Just inside (d + 1.0) -> sd < 0 (inside)
        // - Just outside (d - 1.0) -> sd > 0 (outside)
        let diag_inset = |r: f32| r * (1.0 - std::f32::consts::FRAC_1_SQRT_2);

        // Top-left (R = 10)
        let d_tl = diag_inset(radii.top_left);
        assert!(point_in_rounded_rect_4r(
            rect,
            radii,
            d_tl + 1.0,
            d_tl + 1.0
        ));
        assert!(!point_in_rounded_rect_4r(
            rect,
            radii,
            d_tl - 1.0,
            d_tl - 1.0
        ));

        // Top-right (R = 14)
        let d_tr = diag_inset(radii.top_right);
        assert!(point_in_rounded_rect_4r(
            rect,
            radii,
            rect.w - (d_tr + 1.0),
            d_tr + 1.0
        ));
        assert!(!point_in_rounded_rect_4r(
            rect,
            radii,
            rect.w - (d_tr - 1.0),
            d_tr - 1.0
        ));

        // Bottom-right (R = 36)
        let d_br = diag_inset(radii.bottom_right);
        assert!(point_in_rounded_rect_4r(
            rect,
            radii,
            rect.w - (d_br + 1.0),
            rect.h - (d_br + 1.0)
        ));
        assert!(!point_in_rounded_rect_4r(
            rect,
            radii,
            rect.w - (d_br - 1.0),
            rect.h - (d_br - 1.0)
        ));

        // Bottom-left (R = 48)
        let d_bl = diag_inset(radii.bottom_left);
        assert!(point_in_rounded_rect_4r(
            rect,
            radii,
            d_bl + 1.0,
            rect.h - (d_bl + 1.0)
        ));
        assert!(!point_in_rounded_rect_4r(
            rect,
            radii,
            d_bl - 1.0,
            rect.h - (d_bl - 1.0)
        ));

        // Continuity across py == 0 (left & right vertical hairline border seam check!):
        // At 1.0pt inside the left edge across py = -0.01 and py = +0.01, sd must match -1.0pt exactly!
        let sd_left_above = sd_rounded_box_4r(-half_w + 1.0, -0.01, half_w, half_h, radii);
        let sd_left_below = sd_rounded_box_4r(-half_w + 1.0, 0.01, half_w, half_h, radii);
        assert!((sd_left_above - (-1.0)).abs() < 1e-4);
        assert!((sd_left_below - (-1.0)).abs() < 1e-4);

        let sd_right_above = sd_rounded_box_4r(half_w - 1.0, -0.01, half_w, half_h, radii);
        let sd_right_below = sd_rounded_box_4r(half_w - 1.0, 0.01, half_w, half_h, radii);
        assert!((sd_right_above - (-1.0)).abs() < 1e-4);
        assert!((sd_right_below - (-1.0)).abs() < 1e-4);
    }
}
