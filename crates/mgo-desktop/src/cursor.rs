//! Apple iPhone Mirroring / iPadOS-style hardware OS touch-point cursor synthesis & state machine.
//!
//! Uses `winit::window::CustomCursor::from_rgba` for 0ms hardware-composited OS cursor swaps
//! (with automatic `CursorIcon::Crosshair` fallback if custom cursors are unsupported):
//! - `Outside`        -> standard OS arrow (`CursorIcon::Default`)
//! - `TopChromeHover` -> standard grab cursor (`CursorIcon::Grab`) on the draggable top bar / bezel
//! - `TopPillButton`  -> pointer hand (`CursorIcon::Pointer`) on Close / Control / Home pill icons
//! - `TouchHover`     -> translucent frosted ~21pt circular touch-point cursor with crisp rim & halo
//! - `TouchPressed`   -> slightly smaller, crisper ~16.5pt active pressed finger-touch circle

use crate::layout::{ApprovalPillAction, PillAction, TileLayout};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Cursor, CursorIcon, CustomCursor};

/// Canvas size in logical points for the synthesized touch-point OS cursors (1x base).
pub const TOUCH_CURSOR_SIZE: u16 = 28;
/// Center hotspot matching the circular touch point at 1x scale.
pub const TOUCH_CURSOR_HOTSPOT: u16 = TOUCH_CURSOR_SIZE / 2;

/// Normalizes a monitor DPI scale factor to a safe finite range `[0.5, 4.0]`.
pub fn sanitize_scale_factor(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

/// Computes the physical pixel canvas dimension & centered hotspot for a given scale factor.
pub fn touch_cursor_pixel_metrics(scale_factor: f64) -> (u16, u16) {
    let sf = sanitize_scale_factor(scale_factor);
    let size = ((TOUCH_CURSOR_SIZE as f64 * sf).round() as u16).clamp(16, 128);
    (size, size / 2)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorState {
    Outside,
    TopChromeHover,
    TopPillButton,
    TouchHover,
    TouchPressed,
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

/// Holds pre-built hardware OS custom cursors scaled to the current monitor DPI.
pub struct MirrorCursors {
    scale_factor: f64,
    touch_hover: Option<CustomCursor>,
    touch_pressed: Option<CustomCursor>,
}

impl MirrorCursors {
    pub fn build(event_loop: &ActiveEventLoop) -> Self {
        Self::build_for_scale(event_loop, 1.0)
    }

    pub fn build_for_scale(event_loop: &ActiveEventLoop, scale_factor: f64) -> Self {
        let sf = sanitize_scale_factor(scale_factor);
        let (touch_hover, touch_pressed) = Self::create_pair(event_loop, sf);
        Self {
            scale_factor: sf,
            touch_hover,
            touch_pressed,
        }
    }

    fn create_pair(
        event_loop: &ActiveEventLoop,
        scale_factor: f64,
    ) -> (Option<CustomCursor>, Option<CustomCursor>) {
        let hover_bmp = generate_touch_cursor_rgba_for_scale(false, scale_factor);
        let pressed_bmp = generate_touch_cursor_rgba_for_scale(true, scale_factor);

        let touch_hover = CustomCursor::from_rgba(
            hover_bmp.rgba,
            hover_bmp.width,
            hover_bmp.height,
            hover_bmp.hotspot_x,
            hover_bmp.hotspot_y,
        )
        .ok()
        .map(|src| event_loop.create_custom_cursor(src));

        let touch_pressed = CustomCursor::from_rgba(
            pressed_bmp.rgba,
            pressed_bmp.width,
            pressed_bmp.height,
            pressed_bmp.hotspot_x,
            pressed_bmp.hotspot_y,
        )
        .ok()
        .map(|src| event_loop.create_custom_cursor(src));

        (touch_hover, touch_pressed)
    }

    pub fn scale_factor(&self) -> f64 {
        self.scale_factor
    }

    /// Regenerates HiDPI touch-point cursors when the monitor scale factor changes meaningfully.
    /// Returns `true` if cursors were rebuilt and the caller should re-apply the active cursor.
    pub fn rebuild_for_scale(
        &mut self,
        event_loop: &ActiveEventLoop,
        new_scale_factor: f64,
    ) -> bool {
        let sf = sanitize_scale_factor(new_scale_factor);
        if (sf - self.scale_factor).abs() <= 0.01 {
            return false;
        }
        let (touch_hover, touch_pressed) = Self::create_pair(event_loop, sf);
        self.scale_factor = sf;
        self.touch_hover = touch_hover;
        self.touch_pressed = touch_pressed;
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
        }
    }
}

/// Generates a 1x anti-aliased straight-alpha RGBA circular Apple iPhone Mirroring touch-point cursor.
pub fn generate_touch_cursor_rgba(pressed: bool) -> TouchCursorBitmap {
    generate_touch_cursor_rgba_for_scale(pressed, 1.0)
}

/// Generates a HiDPI-scaled anti-aliased straight-alpha RGBA circular touch-point cursor for
/// `scale_factor` (e.g. `1.0` -> 28x28, `1.5` -> 42x42, `2.0` -> 56x56).
///
/// Includes:
/// - Soft frosted translucent grey-white fill (`rgba(220,225,235,0.38)` hover; brighter when pressed)
/// - Crisp subtle bright rim (`rgba(255,255,255,0.78)` hover; `0.92` pressed)
/// - Faint dark outer contrast halo so the circle stays clearly legible on both pure white
///   and pure black phone wallpapers.
pub fn generate_touch_cursor_rgba_for_scale(pressed: bool, scale_factor: f64) -> TouchCursorBitmap {
    let sf = sanitize_scale_factor(scale_factor);
    let (size_u16, hotspot) = touch_cursor_pixel_metrics(sf);
    let size = size_u16 as usize;
    let scale = size as f32 / TOUCH_CURSOR_SIZE as f32;
    let center = (size as f32 - 1.0) * 0.5;
    let outer_r: f32 = (if pressed { 8.2 } else { 10.5 }) * scale;
    let rim_w: f32 = (if pressed { 1.35 } else { 1.25 }) * scale;
    let halo_w: f32 = 1.6 * scale;

    let (fill_r, fill_g, fill_b, fill_a) = if pressed {
        (235.0_f32, 240.0_f32, 250.0_f32, 0.56_f32)
    } else {
        (220.0_f32, 225.0_f32, 235.0_f32, 0.38_f32)
    };
    let rim_a: f32 = if pressed { 0.92 } else { 0.78 };
    let halo_a: f32 = if pressed { 0.30 } else { 0.24 };

    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // 1. Subtle outer dark contrast halo (just outside outer_r)
            let halo_cov = if dist > outer_r - 0.5 && dist < outer_r + halo_w {
                let t = ((dist - (outer_r - 0.2)) / halo_w).clamp(0.0, 1.0);
                (1.0 - t) * (1.0 - t) * halo_a
            } else {
                0.0
            };

            // 2. Main translucent frosted disc coverage
            let disc_cov = 1.0 - smoothstep(outer_r - 0.7, outer_r + 0.7, dist);

            // 3. Crisp bright inner rim band along [outer_r - rim_w, outer_r]
            let rim_in = smoothstep(outer_r - rim_w - 0.65, outer_r - rim_w + 0.35, dist);
            let rim_out = 1.0 - smoothstep(outer_r - 0.55, outer_r + 0.55, dist);
            let rim_cov = (rim_in * rim_out).clamp(0.0, 1.0);

            // Composite in premultiplied space: dark halo -> frosted fill -> crisp white rim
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
            pr = 255.0 * ra + pr * (1.0 - ra);
            pg = 255.0 * ra + pg * (1.0 - ra);
            pb = 255.0 * ra + pb * (1.0 - ra);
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
    resolve_cursor_state_with_approvals(layouts, hovered_top_device, dragging_device, &[], lx, ly)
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
            return CursorState::TouchHover;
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

    #[test]
    fn touch_cursor_rgba_has_translucent_center_bright_rim_and_clear_corners() {
        let hover = generate_touch_cursor_rgba(false);
        let pressed = generate_touch_cursor_rgba(true);

        assert_eq!(hover.width, TOUCH_CURSOR_SIZE);
        assert_eq!(hover.height, TOUCH_CURSOR_SIZE);
        assert_eq!(hover.hotspot_x, TOUCH_CURSOR_HOTSPOT);
        assert_eq!(hover.hotspot_y, TOUCH_CURSOR_HOTSPOT);
        assert_eq!(hover.rgba.len(), (TOUCH_CURSOR_SIZE as usize).pow(2) * 4);
        assert_eq!(pressed.rgba.len(), hover.rgba.len());

        let px = |bmp: &TouchCursorBitmap, x: usize, y: usize| -> [u8; 4] {
            let i = (y * bmp.width as usize + x) * 4;
            [
                bmp.rgba[i],
                bmp.rgba[i + 1],
                bmp.rgba[i + 2],
                bmp.rgba[i + 3],
            ]
        };

        // All four outer corners must be completely transparent.
        let last = TOUCH_CURSOR_SIZE as usize - 1;
        for &(cx, cy) in &[(0, 0), (last, 0), (0, last), (last, last)] {
            assert_eq!(
                px(&hover, cx, cy)[3],
                0,
                "hover corner ({cx},{cy}) not clear"
            );
            assert_eq!(
                px(&pressed, cx, cy)[3],
                0,
                "pressed corner ({cx},{cy}) not clear"
            );
        }

        // Center pixel is softly translucent (higher opacity when pressed).
        let c = TOUCH_CURSOR_HOTSPOT as usize;
        let hc = px(&hover, c, c);
        let pc = px(&pressed, c, c);
        assert!(hc[3] >= 80 && hc[3] <= 120, "hover center alpha={}", hc[3]);
        assert!(
            pc[3] > hc[3],
            "pressed alpha {} should exceed hover {}",
            pc[3],
            hc[3]
        );

        // Pressed touch circle must have a strictly smaller non-zero footprint than hover.
        let non_zero = |bmp: &TouchCursorBitmap| -> usize {
            bmp.rgba
                .iter()
                .skip(3)
                .step_by(4)
                .filter(|&&a| a > 20)
                .count()
        };
        assert!(
            non_zero(&pressed) < non_zero(&hover),
            "pressed circle should be smaller than hover circle"
        );

        // Both must validate cleanly with winit's `CustomCursor::from_rgba`.
        assert!(
            CustomCursor::from_rgba(
                hover.rgba.clone(),
                hover.width,
                hover.height,
                hover.hotspot_x,
                hover.hotspot_y
            )
            .is_ok()
        );
        assert!(
            CustomCursor::from_rgba(
                pressed.rgba.clone(),
                pressed.width,
                pressed.height,
                pressed.hotspot_x,
                pressed.hotspot_y
            )
            .is_ok()
        );
    }

    #[test]
    fn cursor_state_transitions_outside_touch_pressed_and_top_chrome() {
        let specs = vec![TileSpec {
            device_id: "ios:test".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let layouts = compute_grid_layout(vw, vh, &specs);
        let tile = &layouts[0];

        // 1. Transparent outer corner outside rounded bezel -> Outside
        assert_eq!(
            resolve_cursor_state(&layouts, None, None, 0.5, 0.5),
            CursorState::Outside
        );

        // 2. Center of live phone screen -> TouchHover
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state(&layouts, None, None, cx, cy),
            CursorState::TouchHover
        );

        // 3. Active pointer press/drag -> TouchPressed
        assert_eq!(
            resolve_cursor_state(&layouts, None, Some("ios:test"), cx, cy),
            CursorState::TouchPressed
        );

        // 4. Hovering top 28pt chrome zone (pill close button vs pill drag handle)
        let close_x = tile.pill_rect.x + tile.pill_rect.h * 0.5;
        let pill_y = tile.pill_rect.y + tile.pill_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, close_x, pill_y),
            CursorState::TopPillButton
        );

        let home_x = tile.pill_rect.right() - tile.pill_rect.h * 0.5;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, home_x, pill_y),
            CursorState::TopPillButton
        );

        let handle_x = tile.pill_rect.x + tile.pill_rect.w * 0.56;
        assert_eq!(
            resolve_cursor_state(&layouts, Some("ios:test"), None, handle_x, pill_y),
            CursorState::TopChromeHover
        );
    }

    #[test]
    fn hidpi_touch_cursor_scales_cleanly_across_1x_1_5x_and_2x() {
        assert_eq!(sanitize_scale_factor(f64::NAN), 1.0);
        assert_eq!(sanitize_scale_factor(0.0), 1.0);
        assert_eq!(sanitize_scale_factor(-2.0), 1.0);
        assert_eq!(sanitize_scale_factor(1.5), 1.5);
        assert_eq!(sanitize_scale_factor(2.0), 2.0);

        let expected = [(1.0_f64, 28u16, 14u16), (1.5, 42, 21), (2.0, 56, 28)];
        let mut prev_hover_nonzero = 0usize;

        for (sf, exp_sz, exp_hot) in expected {
            let hover = generate_touch_cursor_rgba_for_scale(false, sf);
            let pressed = generate_touch_cursor_rgba_for_scale(true, sf);

            assert_eq!(hover.width, exp_sz);
            assert_eq!(hover.height, exp_sz);
            assert_eq!(hover.hotspot_x, exp_hot);
            assert_eq!(hover.hotspot_y, exp_hot);
            assert_eq!(hover.rgba.len(), (exp_sz as usize).pow(2) * 4);
            assert_eq!(pressed.width, exp_sz);
            assert_eq!(pressed.hotspot_x, exp_hot);

            // Outer corners stay completely transparent at every scale factor.
            let last = exp_sz as usize - 1;
            for &(cx, cy) in &[(0, 0), (last, 0), (0, last), (last, last)] {
                let idx = (cy * exp_sz as usize + cx) * 4 + 3;
                assert_eq!(hover.rgba[idx], 0, "sf={sf} hover corner ({cx},{cy})");
                assert_eq!(pressed.rgba[idx], 0, "sf={sf} pressed corner ({cx},{cy})");
            }

            let count_nonzero = |bmp: &TouchCursorBitmap| -> usize {
                bmp.rgba
                    .iter()
                    .skip(3)
                    .step_by(4)
                    .filter(|&&a| a > 20)
                    .count()
            };
            let h_nz = count_nonzero(&hover);
            let p_nz = count_nonzero(&pressed);
            assert!(
                p_nz < h_nz,
                "sf={sf}: pressed footprint ({p_nz}) must be smaller than hover ({h_nz})"
            );
            assert!(
                h_nz > prev_hover_nonzero,
                "sf={sf}: higher DPI cursor must cover more physical pixels"
            );
            prev_hover_nonzero = h_nz;

            assert!(
                CustomCursor::from_rgba(
                    hover.rgba,
                    hover.width,
                    hover.height,
                    hover.hotspot_x,
                    hover.hotspot_y,
                )
                .is_ok()
            );
            assert!(
                CustomCursor::from_rgba(
                    pressed.rgba,
                    pressed.width,
                    pressed.height,
                    pressed.hotspot_x,
                    pressed.hotspot_y,
                )
                .is_ok()
            );
        }
    }
}
