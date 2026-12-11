//! Native Retina analytical SDF touch-point cursor geometry & state machine.
//!
//! ## Why analytical GPU SDF instead of `winit` `CustomCursor::from_rgba`?
//!
//! On macOS (`winit 0.30.13`, `platform_impl/macos/cursor.rs`), `CustomCursor::from_rgba` builds a
//! 1x `NSBitmapImageRep` with `NSImage.size = (width, height)` in logical points. On 2x/3x Retina
//! displays AppKit upscales that 1x bitmap onto 2x/3x physical pixels, introducing unmistakable
//! blur and stair-step aliasing.
//!
//! Instead, when the window is focused and the pointer is strictly inside an interactive phone
//! video viewport (and NOT over the external outer hover chrome shell / top header / traffic lights
//! or an active bottom approval bar), we hide the OS cursor via `Window::set_cursor_visible(false)`
//! and render a mathematically exact analytical SDF touch circle directly in `renderer.rs`
//! (`QUAD_WGSL` mode 5) at native physical framebuffer DPI (e.g. 40px physical diameter at 2x
//! Retina / 60px at 3x Retina for a 20pt logical circle, with 1.0 physical-pixel `smoothstep`
//! anti-aliasing -> zero blur, zero jagged edges).
//!
//! Whenever the pointer is anywhere in the outer hover shell, top header strip, traffic lights,
//! or metallic bezel rim, `os_cursor_visible` is ALWAYS `true` (normal OS arrow cursor) and the
//! GPU SDF touch circle is hidden.
//!
//! ## Verified `winit 0.30.13` `Window::set_cursor_visible` cross-OS semantics
//!
//! Verified directly against `winit-0.30.13` platform implementations:
//! - **macOS** (`macos/window_delegate.rs:1138-1144`, `macos/view.rs:229-240, 870-878`):
//!   `WinitView::set_cursor_visible` compares against `cursor_state.visible` (idempotent) and on
//!   change calls `invalidateCursorRectsForView`, installing a view-scoped `invisible_cursor()` in
//!   `resetCursorRects`. It NEVER uses global ref-counted `NSCursor.hide()`/`unhide()`.
//! - **Windows** (`windows/window.rs:452-468`, `windows/window_state.rs:230-245, 536-541`,
//!   `windows/util.rs:94-100`): updates `CursorFlags::HIDDEN` on the window thread via a channel
//!   and guards Win32 `ShowCursor` behind a process-wide `AtomicBool` so hide counts never leak.
//! - **Linux X11** (`linux/x11/window.rs:1574-1595`): guards with `cursor_visible: Mutex<bool>`
//!   (early-returns on no-op) and swaps between blank `None` cursor and `selected_cursor`.
//! - **Linux Wayland** (`linux/wayland/window/state.rs:964-979`): does NOT deduplicate repeated
//!   calls internally; unconditionally issues `wl_pointer::set_cursor`.
//!
//! Because Wayland lacks internal deduplication and Windows dispatches across a thread channel,
//! `app.rs` tracks `os_cursor_visible: bool` and ONLY invokes `window.set_cursor_visible(next)` on
//! actual state transitions.

use crate::layout::{ApprovalPillAction, OuterChromeLayout, TileLayout};
use winit::window::CursorIcon;

/// Logical outer diameter (pt) for the idle/hover touch circle.
pub const TOUCH_CURSOR_HOVER_DIAMETER_PT: f32 = 20.0;
/// Logical outer diameter (pt) for the active pressed/dragging touch circle.
pub const TOUCH_CURSOR_PRESSED_DIAMETER_PT: f32 = 16.0;
/// Logical outer diameter (pt) for the AI-controlled (busy) touch circle.
pub const TOUCH_CURSOR_BUSY_DIAMETER_PT: f32 = 20.0;

/// Luminous rim stroke width (pt) for hover and AI-busy states.
pub const TOUCH_CURSOR_HOVER_RIM_PT: f32 = 1.0;
/// Luminous rim stroke width (pt) for the tactile pressed/dragging state.
pub const TOUCH_CURSOR_PRESSED_RIM_PT: f32 = 1.2;
/// Luminous rim stroke width (pt) for the AI-busy state.
pub const TOUCH_CURSOR_BUSY_RIM_PT: f32 = 1.0;

/// Soft dark outer drop-shadow feather width (pt) so the touch circle pops on white & dark screens.
pub const TOUCH_CURSOR_SHADOW_FEATHER_PT: f32 = 2.5;

/// Visual style of the GPU-rendered analytical SDF touch-point cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchCursorStyle {
    /// 20.0pt outer diameter frosted white circle with crisp 1.0pt luminous rim & soft shadow.
    Hover,
    /// 16.0pt outer diameter contracted tactile circle with firmer fill & bright 1.2pt rim.
    Pressed,
    /// 20.0pt outer diameter warm amber-gold circle when hovering an AI-controlled tile.
    Busy,
}

impl TouchCursorStyle {
    /// Target outer disc diameter in logical points.
    pub const fn logical_diameter_pt(self) -> f32 {
        match self {
            Self::Hover => TOUCH_CURSOR_HOVER_DIAMETER_PT,
            Self::Pressed => TOUCH_CURSOR_PRESSED_DIAMETER_PT,
            Self::Busy => TOUCH_CURSOR_BUSY_DIAMETER_PT,
        }
    }

    /// Target outer disc radius in logical points (`logical_diameter_pt / 2`).
    pub const fn logical_radius_pt(self) -> f32 {
        self.logical_diameter_pt() * 0.5
    }

    /// Luminous inner/edge rim width in logical points.
    pub const fn rim_width_pt(self) -> f32 {
        match self {
            Self::Hover => TOUCH_CURSOR_HOVER_RIM_PT,
            Self::Pressed => TOUCH_CURSOR_PRESSED_RIM_PT,
            Self::Busy => TOUCH_CURSOR_BUSY_RIM_PT,
        }
    }

    /// Interior fill color in sRGB `(r, g, b)` + alpha.
    pub const fn fill_srgb_rgba(self) -> ([u8; 3], f32) {
        match self {
            Self::Hover => ([255, 255, 255], 0.22),
            Self::Pressed => ([255, 255, 255], 0.38),
            Self::Busy => ([255, 196, 61], 0.20),
        }
    }

    /// Luminous edge rim color in sRGB `(r, g, b)` + alpha.
    pub const fn rim_srgb_rgba(self) -> ([u8; 3], f32) {
        match self {
            Self::Hover => ([255, 255, 255], 0.88),
            Self::Pressed => ([255, 255, 255], 0.95),
            Self::Busy => ([255, 196, 61], 0.92),
        }
    }

    /// Maximum alpha of the soft dark outer contrast drop shadow.
    pub const fn shadow_max_alpha(self) -> f32 {
        match self {
            Self::Hover => 0.24,
            Self::Pressed => 0.26,
            Self::Busy => 0.24,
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

/// Physical-pixel geometry & visual style parameters for rendering the analytical SDF touch circle
/// directly in `QUAD_WGSL` mode 5 at full native display resolution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SdfTouchCursor {
    pub style: TouchCursorStyle,
    /// Exact center in physical framebuffer pixels matching WGSL `@builtin(position).xy`.
    pub center_px: [f32; 2],
    /// Outer disc radius in physical pixels (`logical_radius_pt * scale_factor`).
    pub radius_px: f32,
    /// Luminous rim width in physical pixels (`rim_width_pt * scale_factor`).
    pub rim_width_px: f32,
    /// Outer drop-shadow feather distance in physical pixels (`2.5pt * scale_factor`).
    pub shadow_feather_px: f32,
    /// Maximum alpha of the soft dark outer drop shadow.
    pub shadow_max_alpha: f32,
    /// Sanitized monitor scale factor.
    pub scale_factor: f32,
    /// Interior fill sRGB RGB + alpha.
    pub fill_srgb: ([u8; 3], f32),
    /// Luminous rim sRGB RGB + alpha.
    pub rim_srgb: ([u8; 3], f32),
}

impl SdfTouchCursor {
    /// Builds physical-pixel SDF parameters from raw physical pointer coordinates and monitor DPI.
    pub fn from_physical(
        center_phys: (f64, f64),
        scale_factor: f64,
        style: TouchCursorStyle,
    ) -> Self {
        let sf = sanitize_scale_factor(scale_factor) as f32;
        Self {
            style,
            center_px: [center_phys.0 as f32, center_phys.1 as f32],
            radius_px: style.logical_radius_pt() * sf,
            rim_width_px: style.rim_width_pt() * sf,
            shadow_feather_px: TOUCH_CURSOR_SHADOW_FEATHER_PT * sf,
            shadow_max_alpha: style.shadow_max_alpha(),
            scale_factor: sf,
            fill_srgb: style.fill_srgb_rgba(),
            rim_srgb: style.rim_srgb_rgba(),
        }
    }

    /// Builds physical-pixel SDF parameters from logical point coordinates and monitor DPI.
    pub fn from_logical(
        center_logical: (f32, f32),
        scale_factor: f64,
        style: TouchCursorStyle,
    ) -> Self {
        let sf = sanitize_scale_factor(scale_factor);
        Self::from_physical(
            (center_logical.0 as f64 * sf, center_logical.1 as f64 * sf),
            sf,
            style,
        )
    }

    /// Outer disc diameter in physical framebuffer pixels (`radius_px * 2.0`).
    pub fn diameter_px(&self) -> f32 {
        self.radius_px * 2.0
    }
}

/// High-level pointer interaction state across the frameless mirror window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorState {
    Outside,
    /// Pointer is over the external outer hover shell, top header strip, traffic lights,
    /// or metallic phone bezel rim -> normal OS arrow cursor visible,
    /// GPU SDF touch circle hidden.
    OuterChromeHover,
    /// Pointer is over an active on-demand bottom approval pill Approve / Dismiss button.
    ApprovalButton,
    TouchHover,
    TouchPressed,
    TouchBusy,
}

impl CursorState {
    /// Returns the GPU SDF touch circle style when the pointer is strictly inside an active phone screen.
    pub const fn touch_style(self) -> Option<TouchCursorStyle> {
        match self {
            Self::TouchHover => Some(TouchCursorStyle::Hover),
            Self::TouchPressed => Some(TouchCursorStyle::Pressed),
            Self::TouchBusy => Some(TouchCursorStyle::Busy),
            Self::Outside | Self::OuterChromeHover | Self::ApprovalButton => None,
        }
    }

    /// Returns `true` iff this state renders the analytical GPU SDF touch circle (hiding OS cursor).
    pub const fn uses_gpu_sdf(self) -> bool {
        self.touch_style().is_some()
    }

    /// Returns the native OS cursor icon to apply whenever the OS cursor is visible.
    ///
    /// Authentic macOS iPhone Mirroring keeps the normal OS arrow (`CursorIcon::Default`)
    /// across the outer hover shell, top header strip, and traffic lights; only the on-demand
    /// bottom approval action buttons use `CursorIcon::Pointer`.
    pub const fn os_cursor_icon(self) -> CursorIcon {
        match self {
            Self::ApprovalButton => CursorIcon::Pointer,
            Self::Outside
            | Self::OuterChromeHover
            | Self::TouchHover
            | Self::TouchPressed
            | Self::TouchBusy => CursorIcon::Default,
        }
    }
}

/// Resolved cursor state together with the active tile ID whenever a GPU SDF touch cursor applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCursorTarget {
    pub state: CursorState,
    pub touch_device_id: Option<String>,
}

impl ResolvedCursorTarget {
    pub const fn os(state: CursorState) -> Self {
        Self {
            state,
            touch_device_id: None,
        }
    }

    pub fn touch(state: CursorState, device_id: String) -> Self {
        Self {
            state,
            touch_device_id: Some(device_id),
        }
    }
}

/// Resolves the active cursor state from logical pointer position, tile layouts,
/// optional outer chrome geometry, and active touch drag state.
pub fn resolve_cursor_state(
    layouts: &[TileLayout],
    chrome: Option<&OuterChromeLayout>,
    dragging_device: Option<&str>,
    lx: f32,
    ly: f32,
) -> CursorState {
    resolve_cursor_state_with_context(layouts, chrome, dragging_device, &[], &[], lx, ly)
}

/// Resolves the active cursor state, also accounting for any tiles currently displaying
/// an on-demand high-risk approval pill so Approve/Dismiss buttons show a crisp pointer hand
/// and the pill body never previews a phone touch cursor.
pub fn resolve_cursor_state_with_approvals(
    layouts: &[TileLayout],
    chrome: Option<&OuterChromeLayout>,
    dragging_device: Option<&str>,
    approval_device_ids: &[&str],
    lx: f32,
    ly: f32,
) -> CursorState {
    resolve_cursor_state_with_context(
        layouts,
        chrome,
        dragging_device,
        approval_device_ids,
        &[],
        lx,
        ly,
    )
}

/// Resolves the active cursor state, accounting for external outer chrome, on-demand bottom approval
/// pills, active drag/press state, and AI-controlled (busy) tiles.
pub fn resolve_cursor_state_with_context(
    layouts: &[TileLayout],
    chrome: Option<&OuterChromeLayout>,
    dragging_device: Option<&str>,
    approval_device_ids: &[&str],
    busy_device_ids: &[&str],
    lx: f32,
    ly: f32,
) -> CursorState {
    resolve_cursor_target_with_context(
        layouts,
        chrome,
        dragging_device,
        approval_device_ids,
        busy_device_ids,
        lx,
        ly,
    )
    .state
}

/// Resolves both [`CursorState`] and the active tile `device_id` for GPU SDF touch-circle
/// compositing.
///
/// Guarantees that a GPU SDF touch state (`TouchHover`, `TouchPressed`, `TouchBusy`) is returned
/// **only** when `(lx, ly)` lies strictly inside an active tile's rounded video screen AND not
/// over the external outer header/traffic-lights/bezel AND not over an active bottom approval pill.
/// Clicking or hovering even the very top pixel (`y == screen_rect.y`) of a phone screen ALWAYS
/// resolves to a phone touch state because the outer header sits strictly above all bezels.
pub fn resolve_cursor_target_with_context(
    layouts: &[TileLayout],
    chrome: Option<&OuterChromeLayout>,
    dragging_device: Option<&str>,
    approval_device_ids: &[&str],
    busy_device_ids: &[&str],
    lx: f32,
    ly: f32,
) -> ResolvedCursorTarget {
    if let Some(drag_id) = dragging_device {
        if let Some(tile) = layouts.iter().find(|l| l.device_id == drag_id) {
            if approval_device_ids.contains(&tile.device_id.as_str())
                && let Some(action) = tile.hit_test_approval_pill(lx, ly)
            {
                return ResolvedCursorTarget::os(match action {
                    ApprovalPillAction::Approve | ApprovalPillAction::Dismiss => {
                        CursorState::ApprovalButton
                    }
                    ApprovalPillAction::ConsumeOnly => CursorState::Outside,
                });
            }
            if tile.contains_rounded_screen(lx, ly) {
                return ResolvedCursorTarget::touch(
                    CursorState::TouchPressed,
                    tile.device_id.clone(),
                );
            }
            if tile.contains_rounded_bezel(lx, ly) {
                return ResolvedCursorTarget::os(CursorState::OuterChromeHover);
            }
        }
        return ResolvedCursorTarget::os(CursorState::Outside);
    }

    // External outer top header strip & traffic lights (strictly above all phone bezels).
    if let Some(outer) = chrome
        && outer.contains_header(lx, ly)
    {
        return ResolvedCursorTarget::os(CursorState::OuterChromeHover);
    }

    // On-demand bottom approval pills take precedence over underlying phone screen pixels.
    for tile in layouts {
        if approval_device_ids.contains(&tile.device_id.as_str())
            && let Some(action) = tile.hit_test_approval_pill(lx, ly)
        {
            return ResolvedCursorTarget::os(match action {
                ApprovalPillAction::Approve | ApprovalPillAction::Dismiss => {
                    CursorState::ApprovalButton
                }
                ApprovalPillAction::ConsumeOnly => CursorState::Outside,
            });
        }
    }

    // Strictly inside a tile's rounded phone screen -> GPU SDF touch circle;
    // metallic bezel rim outside screen -> normal OS arrow cursor.
    for tile in layouts {
        if tile.contains_rounded_screen(lx, ly) {
            let state = if busy_device_ids.contains(&tile.device_id.as_str()) {
                CursorState::TouchBusy
            } else {
                CursorState::TouchHover
            };
            return ResolvedCursorTarget::touch(state, tile.device_id.clone());
        }
        if tile.contains_rounded_bezel(lx, ly) {
            return ResolvedCursorTarget::os(CursorState::OuterChromeHover);
        }
    }

    // Extended single-bezel silhouette (e.g. top cap corners) -> normal OS arrow cursor.
    if let Some(outer) = chrome
        && outer.contains_rounded_shell(lx, ly)
    {
        return ResolvedCursorTarget::os(CursorState::OuterChromeHover);
    }

    ResolvedCursorTarget::os(CursorState::Outside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{TileSpec, compute_ideal_window_size, compute_window_layout};
    use mgo_core::Platform;

    #[test]
    fn sanitize_scale_factor_handles_invalid_and_extreme_values() {
        assert_eq!(sanitize_scale_factor(f64::NAN), 1.0);
        assert_eq!(sanitize_scale_factor(f64::INFINITY), 1.0);
        assert_eq!(sanitize_scale_factor(0.0), 1.0);
        assert_eq!(sanitize_scale_factor(-2.0), 1.0);
        assert_eq!(sanitize_scale_factor(0.25), 0.5);
        assert_eq!(sanitize_scale_factor(1.0), 1.0);
        assert_eq!(sanitize_scale_factor(1.5), 1.5);
        assert_eq!(sanitize_scale_factor(2.0), 2.0);
        assert_eq!(sanitize_scale_factor(3.0), 3.0);
        assert_eq!(sanitize_scale_factor(8.0), 4.0);
    }

    #[test]
    fn sdf_cursor_logical_to_physical_math_is_exact_across_1x_1_5x_2x_3x() {
        let logical_pos = (173.25_f32, 360.5_f32);
        let cases = [
            (1.0_f64, 10.0_f32, 8.0_f32, 1.0_f32, 1.2_f32, 2.5_f32),
            (1.5_f64, 15.0_f32, 12.0_f32, 1.5_f32, 1.8_f32, 3.75_f32),
            (2.0_f64, 20.0_f32, 16.0_f32, 2.0_f32, 2.4_f32, 5.0_f32),
            (3.0_f64, 30.0_f32, 24.0_f32, 3.0_f32, 3.6_f32, 7.5_f32),
        ];

        for (sf, exp_hover_r, exp_pressed_r, exp_hover_rim, exp_pressed_rim, exp_shadow) in cases {
            let hover = SdfTouchCursor::from_logical(logical_pos, sf, TouchCursorStyle::Hover);
            let pressed = SdfTouchCursor::from_logical(logical_pos, sf, TouchCursorStyle::Pressed);
            let busy = SdfTouchCursor::from_logical(logical_pos, sf, TouchCursorStyle::Busy);

            let exp_cx = (logical_pos.0 as f64 * sf) as f32;
            let exp_cy = (logical_pos.1 as f64 * sf) as f32;

            // Exact physical pixel center preserved identically across all styles
            for (name, c) in [("hover", hover), ("pressed", pressed), ("busy", busy)] {
                assert!(
                    (c.center_px[0] - exp_cx).abs() < 1e-4
                        && (c.center_px[1] - exp_cy).abs() < 1e-4,
                    "sf={sf} {name}: center mismatch {:?} vs ({exp_cx}, {exp_cy})",
                    c.center_px
                );
                assert!((c.scale_factor - sf as f32).abs() < 1e-6);
                assert!((c.shadow_feather_px - exp_shadow).abs() < 1e-5);
            }

            // Hover & Busy: exact 20.0pt logical diameter -> 20/30/40/60px physical diameter
            assert!((hover.radius_px - exp_hover_r).abs() < 1e-5);
            assert!((hover.diameter_px() - exp_hover_r * 2.0).abs() < 1e-5);
            assert!((hover.rim_width_px - exp_hover_rim).abs() < 1e-5);
            assert_eq!(hover.fill_srgb, ([255, 255, 255], 0.22));
            assert_eq!(hover.rim_srgb, ([255, 255, 255], 0.88));
            assert!((hover.shadow_max_alpha - 0.24).abs() < 1e-6);

            assert!((busy.radius_px - exp_hover_r).abs() < 1e-5);
            assert!((busy.diameter_px() - exp_hover_r * 2.0).abs() < 1e-5);
            assert!((busy.rim_width_px - exp_hover_rim).abs() < 1e-5);
            assert_eq!(busy.fill_srgb, ([255, 196, 61], 0.20));
            assert_eq!(busy.rim_srgb, ([255, 196, 61], 0.92));
            assert!((busy.shadow_max_alpha - 0.24).abs() < 1e-6);

            // Pressed: exact 16.0pt logical diameter -> 16/24/32/48px physical diameter
            assert!((pressed.radius_px - exp_pressed_r).abs() < 1e-5);
            assert!((pressed.diameter_px() - exp_pressed_r * 2.0).abs() < 1e-5);
            assert!((pressed.rim_width_px - exp_pressed_rim).abs() < 1e-5);
            assert_eq!(pressed.fill_srgb, ([255, 255, 255], 0.38));
            assert_eq!(pressed.rim_srgb, ([255, 255, 255], 0.95));
            assert!(pressed.radius_px < hover.radius_px);

            // Direct physical construction produces identical coordinates
            let direct = SdfTouchCursor::from_physical(
                (exp_cx as f64, exp_cy as f64),
                sf,
                TouchCursorStyle::Hover,
            );
            assert_eq!(direct, hover);
        }
    }

    #[test]
    fn cursor_state_transitions_outside_touch_pressed_busy_and_outer_chrome() {
        let specs = [
            TileSpec {
                device_id: "ios:test".to_string(),
                device_width: 1170,
                device_height: 2532,
                platform: Some(Platform::Ios),
                is_desktop: false,
                display_corner_radii_px: Some([142.0; 4]),
            },
            TileSpec {
                device_id: "android:test".to_string(),
                device_width: 1080,
                device_height: 2400,
                platform: Some(Platform::Android),
                is_desktop: false,
                display_corner_radii_px: Some([0.0; 4]),
            },
            TileSpec {
                device_id: "harmony:test".to_string(),
                device_width: 1260,
                device_height: 2720,
                platform: Some(Platform::HarmonyOs),
                is_desktop: false,
                display_corner_radii_px: Some([96.0; 4]),
            },
        ];

        for spec in &specs {
            let (vw, vh) = compute_ideal_window_size(Some(spec), 1440.0, 900.0);
            let wl = compute_window_layout(vw, vh, Some(spec));
            let layouts = wl.tile_slice();
            let tile = wl.tile.as_ref().expect("phone tile");
            let chrome = &wl.chrome;

            // 1. Transparent corner outside rounded outer shell -> Outside (OS Default visible)
            let outside =
                resolve_cursor_target_with_context(layouts, Some(chrome), None, &[], &[], 0.5, 0.5);
            assert_eq!(outside.state, CursorState::Outside);
            assert!(outside.touch_device_id.is_none());
            assert!(!outside.state.uses_gpu_sdf());
            assert_eq!(outside.state.os_cursor_icon(), CursorIcon::Default);

            // 2. Center AND very top pixel (`y == screen_rect.y == 36.0`, status bar / Dynamic
            //    Island) of this independent phone window both resolve to TouchHover (zero
            //    in-screen chrome interference!).
            let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
            for cy in [
                tile.screen_rect.y,
                tile.screen_rect.y + 2.0,
                tile.screen_rect.y + tile.screen_rect.h * 0.5,
            ] {
                let resolved = resolve_cursor_target_with_context(
                    layouts,
                    Some(chrome),
                    None,
                    &[],
                    &[],
                    cx,
                    cy,
                );
                assert_eq!(resolved.state, CursorState::TouchHover);
                assert_eq!(
                    resolved.touch_device_id.as_deref(),
                    Some(tile.device_id.as_str())
                );
                assert!(resolved.state.uses_gpu_sdf());
            }

            // 3. Hovering when AI owns this phone -> TouchBusy.
            let mid_y = tile.screen_rect.y + tile.screen_rect.h * 0.5;
            let busy = resolve_cursor_target_with_context(
                layouts,
                Some(chrome),
                None,
                &[],
                &[tile.device_id.as_str()],
                cx,
                mid_y,
            );
            assert_eq!(busy.state, CursorState::TouchBusy);
            assert_eq!(
                busy.touch_device_id.as_deref(),
                Some(tile.device_id.as_str())
            );

            // 4. Active pointer press/drag inside phone screen -> TouchPressed (even when preempting Busy).
            let pressed = resolve_cursor_target_with_context(
                layouts,
                Some(chrome),
                Some(tile.device_id.as_str()),
                &[],
                &[tile.device_id.as_str()],
                cx,
                mid_y,
            );
            assert_eq!(pressed.state, CursorState::TouchPressed);
            assert_eq!(
                pressed.touch_device_id.as_deref(),
                Some(tile.device_id.as_str())
            );

            // 4b. Dragging outside the rounded screen restores a visible OS cursor.
            let drag_off = resolve_cursor_target_with_context(
                layouts,
                Some(chrome),
                Some(tile.device_id.as_str()),
                &[],
                &[],
                0.5,
                0.5,
            );
            assert_eq!(drag_off.state, CursorState::Outside);
            assert!(drag_off.touch_device_id.is_none());
            assert!(!drag_off.state.uses_gpu_sdf());

            // 5. Hovering external top header (`y < 36.0`), red/yellow/grey traffic lights, and
            //    outer 6pt bloom margin -> ALWAYS normal OS arrow cursor & GPU SDF hidden!
            let header_points = [
                (chrome.close_button.cx, chrome.close_button.cy),
                (chrome.minimize_button.cx, chrome.minimize_button.cy),
                (chrome.zoom_button.cx, chrome.zoom_button.cy),
                (
                    chrome.header_rect.x + chrome.header_rect.w * 0.5,
                    chrome.header_rect.y + chrome.header_rect.h * 0.5,
                ),
                (
                    chrome.header_rect.x + chrome.header_rect.w * 0.5,
                    chrome.header_rect.bottom() - 0.5,
                ),
                (2.0, tile.screen_rect.y + tile.screen_rect.h * 0.5),
            ];
            for (hx, hy) in header_points {
                let res = resolve_cursor_target_with_context(
                    layouts,
                    Some(chrome),
                    None,
                    &[],
                    &[],
                    hx,
                    hy,
                );
                assert_eq!(res.state, CursorState::OuterChromeHover);
                assert!(res.touch_device_id.is_none());
                assert!(!res.state.uses_gpu_sdf());
                assert_eq!(res.state.os_cursor_icon(), CursorIcon::Default);
            }
        }
    }
}
