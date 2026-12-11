//! Apple iPhone Mirroring / iPadOS-style hardware OS touch-point cursor synthesis & state machine.
//!
//! Uses `winit::window::CustomCursor::from_rgba` for 0ms hardware-composited OS cursor swaps
//! (with automatic `CursorIcon::Crosshair` fallback if custom cursors are unsupported):
//! - `Outside`        -> standard OS arrow (`CursorIcon::Default`)
//! - `TopChromeHover` -> standard grab cursor (`CursorIcon::Grab`) on the draggable top bar / bezel
//! - `TopPillButton`  -> pointer hand (`CursorIcon::Pointer`) on Close / Control / Home pill icons
//! - `TouchHover`     -> compact ~20pt frosted translucent circular touch-point cursor with crisp rim
//! - `TouchPressed`   -> gently contracted ~16pt tactile pressed finger-touch circle
//! - `TouchBusy`      -> compact ~20pt soft amber/gold circular cursor when hovering an AI-controlled tile
//!
//! ## Cross-OS `winit 0.30.13` CustomCursor coordinate-space semantics
//!
//! Verified directly against `winit 0.30.13` platform backends:
//! - **macOS** (`winit-0.30.13/src/platform_impl/macos/cursor.rs:31-61`):
//!   `cursor_from_image` creates `NSImage::initWithSize(NSImage::alloc(), NSSize::new(width.into(), height.into()))`
//!   and `NSPoint::new(cursor.hotspot_x as f64, cursor.hotspot_y as f64)`. AppKit interprets
//!   `NSImage.size` and `NSCursor` hotSpot in **logical points** (1:1, NOT divided by `scale_factor`).
//!   Multiplying bitmap dimensions by `scale_factor` (e.g. `2.0` on Retina) literally doubles the
//!   rendered visual cursor diameter! Therefore macOS MUST rasterize at `1.0x` logical points.
//! - **Windows** (`winit-0.30.13/src/platform_impl/windows/icon.rs:200-247`):
//!   `WinCursor::new` passes `width`, `height`, `hotspot_x`, `hotspot_y` directly to
//!   `CreateCompatibleBitmap` and `CreateIconIndirect` in **physical pixels**, so DPI-aware windows
//!   MUST scale cursor pixels by `scale_factor` to maintain one consistent logical visual size.
//! - **Linux X11** (`winit-0.30.13/src/platform_impl/linux/x11/util/cursor.rs:124-153`):
//!   `CustomCursor::new` passes `width`, `height`, `xhot`, `yhot` directly to `XcursorImageCreate`
//!   in **physical pixels**, so HiDPI scaling MUST multiply by `scale_factor`.
//! - **Linux Wayland** (`winit-0.30.13/src/platform_impl/linux/wayland/window/state.rs:778-812`):
//!   `apply_custom_cursor` explicitly converts `(cursor.w, cursor.h)` and `(hotspot_x, hotspot_y)`
//!   via `PhysicalSize::to_logical(scale)` (`wp_viewport::set_destination`) or
//!   `surface.set_buffer_scale(scale)`, so Wayland ALSO expects **physical pixels** scaled by `scale_factor`.

use crate::layout::{ApprovalPillAction, PillAction, TileLayout};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Cursor, CursorIcon, CustomCursor};

/// Canvas size in logical points for the synthesized touch-point OS cursors (1x base).
///
/// 24pt cleanly contains the 20pt outer-diameter hover/busy disc plus its subtle outer contrast
/// halo with zero edge clipping, keeps exact centered hotspots `(w/2, h/2)`, and stays evenly
/// divisible across 1x (24), 1.25x (30), 1.5x (36), 2x (48), and 3x (72) displays.
pub const TOUCH_CURSOR_SIZE: u16 = 24;
/// Center hotspot matching the circular touch point at 1x scale (`w/2, h/2`).
pub const TOUCH_CURSOR_HOTSPOT: u16 = TOUCH_CURSOR_SIZE / 2;
/// Target logical outer diameter (pt) for the idle/hover touch circle.
pub const TOUCH_CURSOR_HOVER_DIAMETER_PT: f32 = 20.0;
/// Target logical outer diameter (pt) for the active pressed/dragging touch circle.
pub const TOUCH_CURSOR_PRESSED_DIAMETER_PT: f32 = 16.0;
/// Target logical outer diameter (pt) for the busy/AI-controlled touch circle.
pub const TOUCH_CURSOR_BUSY_DIAMETER_PT: f32 = 20.0;

/// Coordinate space used by `winit::window::CustomCursor::from_rgba` on a given OS backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorCoordinateSpace {
    /// Width, height, and hotspot are interpreted as logical points (macOS AppKit `NSImage.size`).
    LogicalPoints,
    /// Width, height, and hotspot are interpreted as physical pixels (Windows Win32, Linux X11/Wayland).
    PhysicalPixels,
}

impl CursorCoordinateSpace {
    /// Returns the `winit 0.30.13` cursor coordinate space for the current compilation target.
    pub const fn current_platform() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::LogicalPoints
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::PhysicalPixels
        }
    }
}

/// Visual style of the synthesized circular touch-point cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchCursorStyle {
    /// Compact ~20pt frosted translucent circle when hovering an interactive phone screen.
    Hover,
    /// Gently contracted ~16pt tactile circle while actively pressing or dragging.
    Pressed,
    /// Compact ~20pt soft amber/gold circle when hovering an AI-controlled (busy) phone tile.
    Busy,
}

impl TouchCursorStyle {
    /// Returns the target outer disc diameter in logical points for this cursor style.
    pub const fn logical_diameter_pt(self) -> f32 {
        match self {
            Self::Hover => TOUCH_CURSOR_HOVER_DIAMETER_PT,
            Self::Pressed => TOUCH_CURSOR_PRESSED_DIAMETER_PT,
            Self::Busy => TOUCH_CURSOR_BUSY_DIAMETER_PT,
        }
    }
}

/// Normalizes a monitor DPI scale factor to a safe finite range `[0.5, 4.0]`.
pub fn sanitize_scale_factor(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// Computes the effective bitmap rasterization scale factor for `CustomCursor::from_rgba`.
///
/// - On [`CursorCoordinateSpace::LogicalPoints`] (macOS), always returns `1.0` so Retina 2x/3x
///   displays never bloat the cursor's logical diameter.
/// - On [`CursorCoordinateSpace::PhysicalPixels`] (Windows / Linux), returns the sanitized monitor
///   `scale_factor` so 100%/150%/200%/300% DPI monitors render one identical logical diameter.
pub fn effective_cursor_raster_scale(scale_factor: f64, space: CursorCoordinateSpace) -> f64 {
    match space {
        CursorCoordinateSpace::LogicalPoints => 1.0,
        CursorCoordinateSpace::PhysicalPixels => sanitize_scale_factor(scale_factor),
    }
}

/// Computes `(canvas_size, hotspot)` for `scale_factor` in an explicit [`CursorCoordinateSpace`].
///
/// The returned hotspot is always strictly centered at `(size / 2, size / 2)`.
pub fn touch_cursor_metrics_for_space(
    scale_factor: f64,
    space: CursorCoordinateSpace,
) -> (u16, u16) {
    let eff = effective_cursor_raster_scale(scale_factor, space);
    let size = ((TOUCH_CURSOR_SIZE as f64 * eff).round() as u16).clamp(16, 128);
    (size, size / 2)
}

/// Computes the cursor canvas dimension & centered hotspot `(size, size / 2)` for the current platform.
pub fn touch_cursor_pixel_metrics(scale_factor: f64) -> (u16, u16) {
    touch_cursor_metrics_for_space(scale_factor, CursorCoordinateSpace::current_platform())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorState {
    Outside,
    TopChromeHover,
    TopPillButton,
    TouchHover,
    TouchPressed,
    TouchBusy,
}

/// Generated straight-alpha RGBA cursor image ready for `CustomCursor::from_rgba`.
#[derive(Debug, Clone)]
pub struct TouchCursorBitmap {
    pub width: u16,
    pub height: u16,
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub rgba: Vec<u8>,
}

/// Holds pre-built hardware OS custom cursors scaled accurately for the current OS & monitor DPI.
pub struct MirrorCursors {
    scale_factor: f64,
    raster_scale: f64,
    touch_hover: Option<CustomCursor>,
    touch_pressed: Option<CustomCursor>,
    touch_busy: Option<CustomCursor>,
}

impl MirrorCursors {
    pub fn build(event_loop: &ActiveEventLoop) -> Self {
        Self::build_for_scale(event_loop, 1.0)
    }

    pub fn build_for_scale(event_loop: &ActiveEventLoop, scale_factor: f64) -> Self {
        let sf = sanitize_scale_factor(scale_factor);
        let raster_scale =
            effective_cursor_raster_scale(sf, CursorCoordinateSpace::current_platform());
        let (touch_hover, touch_pressed, touch_busy) = Self::create_set(event_loop, sf);
        Self {
            scale_factor: sf,
            raster_scale,
            touch_hover,
            touch_pressed,
            touch_busy,
        }
    }

    fn create_custom(
        event_loop: &ActiveEventLoop,
        style: TouchCursorStyle,
        scale_factor: f64,
    ) -> Option<CustomCursor> {
        let bmp = generate_touch_cursor_rgba_for_style(style, scale_factor);
        CustomCursor::from_rgba(
            bmp.rgba,
            bmp.width,
            bmp.height,
            bmp.hotspot_x,
            bmp.hotspot_y,
        )
        .ok()
        .map(|src| event_loop.create_custom_cursor(src))
    }

    fn create_set(
        event_loop: &ActiveEventLoop,
        scale_factor: f64,
    ) -> (
        Option<CustomCursor>,
        Option<CustomCursor>,
        Option<CustomCursor>,
    ) {
        (
            Self::create_custom(event_loop, TouchCursorStyle::Hover, scale_factor),
            Self::create_custom(event_loop, TouchCursorStyle::Pressed, scale_factor),
            Self::create_custom(event_loop, TouchCursorStyle::Busy, scale_factor),
        )
    }

    pub fn scale_factor(&self) -> f64 {
        self.scale_factor
    }

    pub fn raster_scale(&self) -> f64 {
        self.raster_scale
    }

    /// Updates cursor state when the monitor scale factor changes (e.g. dragging between 1x and 2x monitors).
    ///
    /// On macOS (`LogicalPoints`), the effective raster scale stays pinned at `1.0`, so moving
    /// between 1x and 2x displays never bloats, shrinks, or flickers the cursor (returns `false`).
    /// On Windows & Linux (`PhysicalPixels`), regenerates the physical-pixel bitmaps whenever the
    /// raster scale changes meaningfully and returns `true` so the caller re-applies the active cursor.
    pub fn rebuild_for_scale(
        &mut self,
        event_loop: &ActiveEventLoop,
        new_scale_factor: f64,
    ) -> bool {
        let sf = sanitize_scale_factor(new_scale_factor);
        self.scale_factor = sf;
        let next_raster =
            effective_cursor_raster_scale(sf, CursorCoordinateSpace::current_platform());
        if (next_raster - self.raster_scale).abs() <= 0.01 {
            return false;
        }
        let (touch_hover, touch_pressed, touch_busy) = Self::create_set(event_loop, sf);
        self.raster_scale = next_raster;
        self.touch_hover = touch_hover;
        self.touch_pressed = touch_pressed;
        self.touch_busy = touch_busy;
        true
    }

    pub fn cursor_for(&self, state: CursorState) -> Cursor {
        match state {
            CursorState::Outside => Cursor::Icon(CursorIcon::Default),
            CursorState::TopChromeHover => Cursor::Icon(CursorIcon::Grab),
            CursorState::TopPillButton => Cursor::Icon(CursorIcon::Pointer),
            CursorState::TouchHover => self
                .touch_hover
                .clone()
                .map(Cursor::Custom)
                .unwrap_or(Cursor::Icon(CursorIcon::Crosshair)),
            CursorState::TouchPressed => self
                .touch_pressed
                .clone()
                .map(Cursor::Custom)
                .unwrap_or(Cursor::Icon(CursorIcon::Crosshair)),
            CursorState::TouchBusy => self
                .touch_busy
                .clone()
                .map(Cursor::Custom)
                .unwrap_or(Cursor::Icon(CursorIcon::Crosshair)),
        }
    }
}

/// Generates a 1x logical-point anti-aliased straight-alpha RGBA Apple iPhone Mirroring touch cursor.
pub fn generate_touch_cursor_rgba(pressed: bool) -> TouchCursorBitmap {
    let style = if pressed {
        TouchCursorStyle::Pressed
    } else {
        TouchCursorStyle::Hover
    };
    generate_touch_cursor_bitmap(style, 1.0, CursorCoordinateSpace::LogicalPoints)
}

/// Generates a platform-appropriate anti-aliased straight-alpha RGBA touch cursor for `scale_factor`.
pub fn generate_touch_cursor_rgba_for_scale(pressed: bool, scale_factor: f64) -> TouchCursorBitmap {
    let style = if pressed {
        TouchCursorStyle::Pressed
    } else {
        TouchCursorStyle::Hover
    };
    generate_touch_cursor_rgba_for_style(style, scale_factor)
}

/// Generates a platform-appropriate anti-aliased straight-alpha RGBA touch cursor for `style` and `scale_factor`.
pub fn generate_touch_cursor_rgba_for_style(
    style: TouchCursorStyle,
    scale_factor: f64,
) -> TouchCursorBitmap {
    generate_touch_cursor_bitmap(
        style,
        scale_factor,
        CursorCoordinateSpace::current_platform(),
    )
}

/// Generates an anti-aliased straight-alpha RGBA circular touch-point cursor for an explicit
/// [`TouchCursorStyle`], `scale_factor`, and [`CursorCoordinateSpace`].
///
/// Visual target across all OSes and displays:
/// - `Hover`: ~20 logical pt outer diameter, soft frosted translucent fill + thin crisp white rim
/// - `Pressed`: ~16 logical pt outer diameter (gentle tactile contraction) + brighter fill & rim
/// - `Busy`: ~20 logical pt outer diameter (identical to `Hover`), soft amber/gold translucent tint
/// - All styles include a faint dark outer contrast halo for legibility on pure white & pure black
///   phone wallpapers, zero edge/corner clipping, and exact centered hotspot `(w/2, h/2)`.
pub fn generate_touch_cursor_bitmap(
    style: TouchCursorStyle,
    scale_factor: f64,
    space: CursorCoordinateSpace,
) -> TouchCursorBitmap {
    let (size_u16, hotspot) = touch_cursor_metrics_for_space(scale_factor, space);
    let size = size_u16 as usize;
    let scale = size as f32 / TOUCH_CURSOR_SIZE as f32;
    let center = (size as f32 - 1.0) * 0.5;
    let outer_r: f32 = (style.logical_diameter_pt() * 0.5) * scale;
    let rim_w: f32 = match style {
        TouchCursorStyle::Hover | TouchCursorStyle::Busy => 1.15,
        TouchCursorStyle::Pressed => 1.25,
    } * scale;
    let halo_w: f32 = 1.2 * scale;

    let (fill_r, fill_g, fill_b, fill_a, rim_r, rim_g, rim_b, rim_a, halo_a) = match style {
        TouchCursorStyle::Hover => (
            220.0_f32, 225.0_f32, 235.0_f32, 0.38_f32, 255.0_f32, 255.0_f32, 255.0_f32, 0.78_f32,
            0.22_f32,
        ),
        TouchCursorStyle::Pressed => (
            235.0_f32, 240.0_f32, 250.0_f32, 0.56_f32, 255.0_f32, 255.0_f32, 255.0_f32, 0.92_f32,
            0.28_f32,
        ),
        TouchCursorStyle::Busy => (
            251.0_f32, 191.0_f32, 36.0_f32, 0.38_f32, 254.0_f32, 240.0_f32, 199.0_f32, 0.84_f32,
            0.24_f32,
        ),
    };

    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // 1. Subtle outer dark contrast halo (just outside outer_r, fits cleanly inside canvas)
            let halo_cov = if dist > outer_r - 0.5 && dist < outer_r + halo_w {
                let t = ((dist - (outer_r - 0.2)) / halo_w).clamp(0.0, 1.0);
                (1.0 - t) * (1.0 - t) * halo_a
            } else {
                0.0
            };

            // 2. Main translucent frosted/tinted disc coverage
            let disc_cov = 1.0 - smoothstep(outer_r - 0.65, outer_r + 0.65, dist);

            // 3. Thin subtle crisp inner rim band along [outer_r - rim_w, outer_r]
            let rim_in = smoothstep(outer_r - rim_w - 0.6, outer_r - rim_w + 0.35, dist);
            let rim_out = 1.0 - smoothstep(outer_r - 0.55, outer_r + 0.55, dist);
            let rim_cov = (rim_in * rim_out).clamp(0.0, 1.0);

            // Composite in premultiplied space: dark halo -> translucent fill -> crisp rim
            let mut pr = 0.0_f32;
            let mut pg = 0.0_f32;
            let mut pb = 0.0_f32;
            let mut pa = halo_cov;

            let fa = fill_a * disc_cov;
            pr = fill_r * fa + pr * (1.0 - fa);
            pg = fill_g * fa + pg * (1.0 - fa);
            pb = fill_b * fa + pb * (1.0 - fa);
            pa = fa + pa * (1.0 - fa);

            let ra = rim_a * rim_cov;
            pr = rim_r * ra + pr * (1.0 - ra);
            pg = rim_g * ra + pg * (1.0 - ra);
            pb = rim_b * ra + pb * (1.0 - ra);
            pa = ra + pa * (1.0 - ra);

            let idx = (y * size + x) * 4;
            if pa > 0.002 {
                rgba[idx] = (pr / pa).clamp(0.0, 255.0).round() as u8;
                rgba[idx + 1] = (pg / pa).clamp(0.0, 255.0).round() as u8;
                rgba[idx + 2] = (pb / pa).clamp(0.0, 255.0).round() as u8;
                rgba[idx + 3] = (pa * 255.0).clamp(0.0, 255.0).round() as u8;
            }
        }
    }

    TouchCursorBitmap {
        width: size_u16,
        height: size_u16,
        hotspot_x: hotspot,
        hotspot_y: hotspot,
        rgba,
    }
}

/// Resolves the active cursor state from logical pointer position, tile layouts,
/// hover-zone state, and active touch drag state.
pub fn resolve_cursor_state(
    layouts: &[TileLayout],
    hovered_top_device: Option<&str>,
    dragging_device: Option<&str>,
    lx: f32,
    ly: f32,
) -> CursorState {
    resolve_cursor_state_with_context(
        layouts,
        hovered_top_device,
        dragging_device,
        &[],
        &[],
        lx,
        ly,
    )
}

/// Resolves the active cursor state, also accounting for any tiles currently displaying
/// an on-demand high-risk approval pill so Approve/Dismiss buttons show a crisp pointer hand
/// and the pill body never previews a phone touch cursor.
pub fn resolve_cursor_state_with_approvals(
    layouts: &[TileLayout],
    hovered_top_device: Option<&str>,
    dragging_device: Option<&str>,
    approval_device_ids: &[&str],
    lx: f32,
    ly: f32,
) -> CursorState {
    resolve_cursor_state_with_context(
        layouts,
        hovered_top_device,
        dragging_device,
        approval_device_ids,
        &[],
        lx,
        ly,
    )
}

/// Resolves the active cursor state, accounting for top hover pills, on-demand bottom approval
/// pills, active drag/press state, and AI-controlled (busy) tiles.
pub fn resolve_cursor_state_with_context(
    layouts: &[TileLayout],
    hovered_top_device: Option<&str>,
    dragging_device: Option<&str>,
    approval_device_ids: &[&str],
    busy_device_ids: &[&str],
    lx: f32,
    ly: f32,
) -> CursorState {
    if dragging_device.is_some() {
        return CursorState::TouchPressed;
    }

    if let Some(hov_id) = hovered_top_device
        && let Some(tile) = layouts.iter().find(|l| l.device_id == hov_id)
    {
        if let Some(action) = tile.hit_test_pill(lx, ly) {
            return match action {
                PillAction::DragWindow => CursorState::TopChromeHover,
                PillAction::Close | PillAction::ToggleControl | PillAction::Home => {
                    CursorState::TopPillButton
                }
            };
        }
        if tile.hover_zone.contains(lx, ly) && tile.contains_rounded_bezel(lx, ly) {
            return CursorState::TopChromeHover;
        }
    }

    for tile in layouts {
        if approval_device_ids.contains(&tile.device_id.as_str())
            && let Some(action) = tile.hit_test_approval_pill(lx, ly)
        {
            return match action {
                ApprovalPillAction::Approve | ApprovalPillAction::Dismiss => {
                    CursorState::TopPillButton
                }
                ApprovalPillAction::ConsumeOnly => CursorState::Outside,
            };
        }
    }

    for tile in layouts {
        if tile.contains_rounded_screen(lx, ly) {
            return if busy_device_ids.contains(&tile.device_id.as_str()) {
                CursorState::TouchBusy
            } else {
                CursorState::TouchHover
            };
        }
        if tile.contains_rounded_bezel(lx, ly) {
            return CursorState::TopChromeHover;
        }
    }

    CursorState::Outside
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{TileSpec, compute_grid_layout, compute_ideal_window_size};

    fn pixel_at(bmp: &TouchCursorBitmap, x: usize, y: usize) -> [u8; 4] {
        let i = (y * bmp.width as usize + x) * 4;
        [
            bmp.rgba[i],
            bmp.rgba[i + 1],
            bmp.rgba[i + 2],
            bmp.rgba[i + 3],
        ]
    }

    /// Measures the rendered horizontal and vertical visual disc diameter (in bitmap pixels)
    /// across pixels with alpha >= 48 (excluding the faint outer contrast halo).
    fn measured_disc_span_px(bmp: &TouchCursorBitmap) -> (usize, usize) {
        let w = bmp.width as usize;
        let h = bmp.height as usize;
        let mut min_x = w;
        let mut max_x = 0usize;
        let mut min_y = h;
        let mut max_y = 0usize;
        for y in 0..h {
            for x in 0..w {
                if pixel_at(bmp, x, y)[3] >= 48 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        (
            max_x.saturating_sub(min_x) + 1,
            max_y.saturating_sub(min_y) + 1,
        )
    }

    fn assert_clear_outer_perimeter(bmp: &TouchCursorBitmap, label: &str) {
        let w = bmp.width as usize;
        let h = bmp.height as usize;
        for x in 0..w {
            assert_eq!(
                pixel_at(bmp, x, 0)[3],
                0,
                "{label}: top edge ({x},0) must be clear"
            );
            assert_eq!(
                pixel_at(bmp, x, h - 1)[3],
                0,
                "{label}: bottom edge ({x},{}) must be clear",
                h - 1
            );
        }
        for y in 0..h {
            assert_eq!(
                pixel_at(bmp, 0, y)[3],
                0,
                "{label}: left edge (0,{y}) must be clear"
            );
            assert_eq!(
                pixel_at(bmp, w - 1, y)[3],
                0,
                "{label}: right edge ({},{y}) must be clear",
                w - 1
            );
        }
    }

    #[test]
    fn touch_cursor_rgba_has_translucent_center_crisp_rim_amber_busy_and_clear_edges() {
        let hover = generate_touch_cursor_rgba(false);
        let pressed = generate_touch_cursor_rgba(true);
        let busy = generate_touch_cursor_bitmap(
            TouchCursorStyle::Busy,
            1.0,
            CursorCoordinateSpace::LogicalPoints,
        );

        for (name, bmp) in [("hover", &hover), ("pressed", &pressed), ("busy", &busy)] {
            assert_eq!(bmp.width, TOUCH_CURSOR_SIZE, "{name} width");
            assert_eq!(bmp.height, TOUCH_CURSOR_SIZE, "{name} height");
            assert_eq!(bmp.hotspot_x, TOUCH_CURSOR_HOTSPOT, "{name} hotspot_x");
            assert_eq!(bmp.hotspot_y, TOUCH_CURSOR_HOTSPOT, "{name} hotspot_y");
            assert_eq!(
                bmp.rgba.len(),
                (TOUCH_CURSOR_SIZE as usize).pow(2) * 4,
                "{name} byte len"
            );
            assert_clear_outer_perimeter(bmp, name);
            assert!(
                CustomCursor::from_rgba(
                    bmp.rgba.clone(),
                    bmp.width,
                    bmp.height,
                    bmp.hotspot_x,
                    bmp.hotspot_y
                )
                .is_ok(),
                "{name} must validate with CustomCursor::from_rgba"
            );
        }

        // Center pixel is softly translucent; pressed is denser; busy carries soft amber/gold tint.
        let c = TOUCH_CURSOR_HOTSPOT as usize;
        let hc = pixel_at(&hover, c, c);
        let pc = pixel_at(&pressed, c, c);
        let bc = pixel_at(&busy, c, c);
        assert!(hc[3] >= 80 && hc[3] <= 120, "hover center alpha={}", hc[3]);
        assert!(
            pc[3] > hc[3],
            "pressed alpha {} should exceed hover {}",
            pc[3],
            hc[3]
        );
        assert_eq!(bc[3], hc[3], "busy center alpha should match idle hover");
        assert!(
            bc[0] > bc[1] && bc[1] > bc[2] && bc[0] >= 230 && bc[2] <= 80,
            "busy center must be soft amber/gold, got rgba={bc:?}"
        );

        // Hover and Busy share the exact same ~20pt outer diameter; Pressed contracts to ~16pt.
        let (hw, hh) = measured_disc_span_px(&hover);
        let (bw, bh) = measured_disc_span_px(&busy);
        let (pw, ph) = measured_disc_span_px(&pressed);
        assert_eq!((hw, hh), (20, 20), "hover disc diameter must be 20pt");
        assert_eq!(
            (bw, bh),
            (hw, hh),
            "busy disc diameter must exactly match hover (20pt)"
        );
        assert_eq!((pw, ph), (16, 16), "pressed disc diameter must be 16pt");
    }

    #[test]
    fn current_platform_cursor_dimensions_and_hotspots_across_1x_2x_3x() {
        assert_eq!(sanitize_scale_factor(f64::NAN), 1.0);
        assert_eq!(sanitize_scale_factor(0.0), 1.0);
        assert_eq!(sanitize_scale_factor(-2.0), 1.0);
        assert_eq!(sanitize_scale_factor(1.5), 1.5);
        assert_eq!(sanitize_scale_factor(2.0), 2.0);
        assert_eq!(sanitize_scale_factor(3.0), 3.0);

        for sf in [1.0_f64, 2.0, 3.0] {
            let (exp_sz, exp_hot) = if cfg!(target_os = "macos") {
                // macOS winit interprets CustomCursor dimensions as logical points (1:1).
                (TOUCH_CURSOR_SIZE, TOUCH_CURSOR_HOTSPOT)
            } else {
                // Windows & Linux winit interpret CustomCursor dimensions as physical pixels.
                let sz = (TOUCH_CURSOR_SIZE as f64 * sf).round() as u16;
                (sz, sz / 2)
            };

            assert_eq!(touch_cursor_pixel_metrics(sf), (exp_sz, exp_hot));

            for style in [
                TouchCursorStyle::Hover,
                TouchCursorStyle::Pressed,
                TouchCursorStyle::Busy,
            ] {
                let bmp = generate_touch_cursor_rgba_for_style(style, sf);
                assert_eq!(bmp.width, exp_sz, "sf={sf} {style:?} width");
                assert_eq!(bmp.height, exp_sz, "sf={sf} {style:?} height");
                assert_eq!(bmp.hotspot_x, exp_hot, "sf={sf} {style:?} hotspot_x");
                assert_eq!(bmp.hotspot_y, exp_hot, "sf={sf} {style:?} hotspot_y");
                assert_eq!(bmp.hotspot_x, bmp.width / 2);
                assert_eq!(bmp.hotspot_y, bmp.height / 2);
                assert_clear_outer_perimeter(&bmp, &format!("current_platform sf={sf} {style:?}"));
                assert!(
                    CustomCursor::from_rgba(
                        bmp.rgba,
                        bmp.width,
                        bmp.height,
                        bmp.hotspot_x,
                        bmp.hotspot_y
                    )
                    .is_ok()
                );
            }
        }
    }

    #[test]
    fn explicit_platform_spaces_prevent_macos_retina_bloat_and_scale_physical_dpi_uniformly() {
        // 1. macOS (LogicalPoints): width/height/hotspot stay pinned at 24x24 / (12,12) at 1x/1.5x/2x/3x
        //    so macOS Retina NEVER doubles the visual cursor to 40pt+!
        for sf in [1.0_f64, 1.5, 2.0, 3.0] {
            assert_eq!(
                effective_cursor_raster_scale(sf, CursorCoordinateSpace::LogicalPoints),
                1.0
            );
            assert_eq!(
                touch_cursor_metrics_for_space(sf, CursorCoordinateSpace::LogicalPoints),
                (24, 12)
            );

            let hover = generate_touch_cursor_bitmap(
                TouchCursorStyle::Hover,
                sf,
                CursorCoordinateSpace::LogicalPoints,
            );
            let busy = generate_touch_cursor_bitmap(
                TouchCursorStyle::Busy,
                sf,
                CursorCoordinateSpace::LogicalPoints,
            );
            let pressed = generate_touch_cursor_bitmap(
                TouchCursorStyle::Pressed,
                sf,
                CursorCoordinateSpace::LogicalPoints,
            );

            // Visual diameter in logical points on macOS == measured bitmap span directly.
            let (hw, hh) = measured_disc_span_px(&hover);
            let (bw, bh) = measured_disc_span_px(&busy);
            let (pw, ph) = measured_disc_span_px(&pressed);
            assert_eq!((hw, hh), (20, 20), "macOS sf={sf}: hover must stay 20pt");
            assert_eq!((bw, bh), (20, 20), "macOS sf={sf}: busy must stay 20pt");
            assert_eq!((pw, ph), (16, 16), "macOS sf={sf}: pressed must stay 16pt");
            assert!(
                hover.width < 32 && hw < 24,
                "macOS Retina sf={sf}: regression guard against giant 40pt+ cursor"
            );
        }

        // 2. Windows / Linux (PhysicalPixels): bitmap scales cleanly to 24/36/48/72px so dividing
        //    by monitor scale_factor always yields the exact same ~20pt (Hover/Busy) & ~16pt (Pressed).
        let expected_phys = [
            (1.0_f64, 24u16, 12u16),
            (1.5, 36, 18),
            (2.0, 48, 24),
            (3.0, 72, 36),
        ];
        for (sf, exp_sz, exp_hot) in expected_phys {
            assert_eq!(
                effective_cursor_raster_scale(sf, CursorCoordinateSpace::PhysicalPixels),
                sf
            );
            assert_eq!(
                touch_cursor_metrics_for_space(sf, CursorCoordinateSpace::PhysicalPixels),
                (exp_sz, exp_hot)
            );

            let hover = generate_touch_cursor_bitmap(
                TouchCursorStyle::Hover,
                sf,
                CursorCoordinateSpace::PhysicalPixels,
            );
            let busy = generate_touch_cursor_bitmap(
                TouchCursorStyle::Busy,
                sf,
                CursorCoordinateSpace::PhysicalPixels,
            );
            let pressed = generate_touch_cursor_bitmap(
                TouchCursorStyle::Pressed,
                sf,
                CursorCoordinateSpace::PhysicalPixels,
            );

            assert_eq!(hover.width, exp_sz);
            assert_eq!(hover.hotspot_x, exp_hot);
            assert_eq!(busy.width, exp_sz);
            assert_eq!(pressed.width, exp_sz);
            assert_clear_outer_perimeter(&hover, &format!("phys sf={sf} hover"));
            assert_clear_outer_perimeter(&busy, &format!("phys sf={sf} busy"));
            assert_clear_outer_perimeter(&pressed, &format!("phys sf={sf} pressed"));

            let (hw, hh) = measured_disc_span_px(&hover);
            let (bw, bh) = measured_disc_span_px(&busy);
            let (pw, ph) = measured_disc_span_px(&pressed);
            assert_eq!((bw, bh), (hw, hh), "phys sf={sf}: busy must match hover");
            assert_eq!(hw, hh);
            assert_eq!(pw, ph);

            let hover_logical_pt = hw as f64 / sf;
            let busy_logical_pt = bw as f64 / sf;
            let pressed_logical_pt = pw as f64 / sf;
            assert!(
                (hover_logical_pt - 20.0).abs() <= 0.75,
                "phys sf={sf}: hover logical diameter={hover_logical_pt:.2}pt"
            );
            assert!(
                (busy_logical_pt - 20.0).abs() <= 0.75,
                "phys sf={sf}: busy logical diameter={busy_logical_pt:.2}pt"
            );
            assert!(
                (pressed_logical_pt - 16.0).abs() <= 0.75,
                "phys sf={sf}: pressed logical diameter={pressed_logical_pt:.2}pt"
            );
            assert!(pressed_logical_pt < hover_logical_pt);
        }
    }

    #[test]
    fn cursor_state_transitions_outside_touch_pressed_busy_and_top_chrome() {
        let specs = vec![
            TileSpec {
                device_id: "ios:test".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "android:test".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
            TileSpec {
                device_id: "harmony:test".to_string(),
                device_width: 1260,
                device_height: 2720,
                is_desktop: false,
            },
        ];
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let layouts = compute_grid_layout(vw, vh, &specs);
        let ios_tile = &layouts[0];
        let android_tile = &layouts[1];
        let harmony_tile = &layouts[2];

        // 1. Transparent outer corner outside rounded bezel -> Outside
        assert_eq!(
            resolve_cursor_state(&layouts, None, None, 0.5, 0.5),
            CursorState::Outside
        );

        // 2. Center of iOS, Android, and HarmonyOS tiles all unify to TouchHover when idle.
        for tile in [ios_tile, android_tile, harmony_tile] {
            let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
            let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
            assert_eq!(
                resolve_cursor_state(&layouts, None, None, cx, cy),
                CursorState::TouchHover
            );
        }

        // 3. Hovering an AI-controlled (busy) Android tile -> TouchBusy; idle iOS tile stays TouchHover.
        let ax = android_tile.screen_rect.x + android_tile.screen_rect.w * 0.5;
        let ay = android_tile.screen_rect.y + android_tile.screen_rect.h * 0.5;
        let ix = ios_tile.screen_rect.x + ios_tile.screen_rect.w * 0.5;
        let iy = ios_tile.screen_rect.y + ios_tile.screen_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state_with_context(&layouts, None, None, &[], &["android:test"], ax, ay),
            CursorState::TouchBusy
        );
        assert_eq!(
            resolve_cursor_state_with_context(&layouts, None, None, &[], &["android:test"], ix, iy),
            CursorState::TouchHover
        );

        // 4. Active pointer press/drag always transitions to TouchPressed (even when preempting Busy).
        assert_eq!(
            resolve_cursor_state_with_context(
                &layouts,
                None,
                Some("android:test"),
                &[],
                &["android:test"],
                ax,
                ay
            ),
            CursorState::TouchPressed
        );

        // 5. Hovering top 28pt chrome zone (pill close button vs pill drag handle)
        let close_x = ios_tile.pill_rect.x + ios_tile.pill_rect.h * 0.5;
        let pill_y = ios_tile.pill_rect.y + ios_tile.pill_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, close_x, pill_y),
            CursorState::TopPillButton
        );

        let home_x = ios_tile.pill_rect.right() - ios_tile.pill_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, home_x, pill_y),
            CursorState::TopPillButton
        );

        let handle_x = ios_tile.pill_rect.x + ios_tile.pill_rect.w * 0.56;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, handle_x, pill_y),
            CursorState::TopChromeHover
        );
    }
}
