//! Pure-Rust `wgpu` minimalist frameless transparent desktop mirror GPU renderer
//! with a shared [`GpuContext`] and lightweight per-window [`SurfaceRenderer`] instances.
//!
//! Architecture:
//! - [`GpuContext`] initializes `wgpu::Instance`, `Adapter`, `Device`, `Queue`, `ShaderModule`,
//!   bind-group layouts, `Sampler`, fallback placeholder texture, and per-`TextureFormat`
//!   `RenderPipeline` cache ONCE lazily when the first window opens.
//! - Each independent floating phone window owns its OWN lightweight [`SurfaceRenderer`]
//!   (`wgpu::Surface<'static>`, `SurfaceConfiguration`, 4 KB uniform ring buffer, and a single
//!   RGBA video texture for that phone), so `1..=15` independent phone windows share ONE GPU
//!   device with minimal VRAM and zero cross-window coupling.
//! - Renders a ZERO-bezel floating rounded phone display in idle state and ONE single unified
//!   bloom-on-hover obsidian frame (authentic Apple iPhone Mirroring style) over a fully
//!   transparent `(0.0, 0.0, 0.0, 0.0)` surface (ZERO double-layered nested box!):
//!   - Idle (`hover_progress == 0.0`): ZERO black bezel/frame around the phone display! Only the
//!     pure rounded live phone screen (`x=6, y=36, w=window_w-12, h=window_h-42`, platform-accurate
//!     `screen_radius`) floats cleanly on the desktop, with ZERO visible top bar, ZERO traffic
//!     lights, and ZERO dark border. A microscopic invisible alpha floor (`0.004 ≈ 1/255`, Mode 6)
//!     is emitted ONLY inside the top 36pt transparent header strip (`y < 36.0`) so macOS AppKit
//!     reliably delivers `CursorMoved` above the phone while keeping left/right/bottom 6pt margins
//!     strictly `alpha = 0.0`.
//!   - Hover-revealed (`hover_progress: 0.0 -> 1.0`): ONE single unified dark obsidian frame
//!     (`fill alpha = 0.94 * p`, single subtle `1.0pt` outer hairline `alpha = 0.14 * p`, ZERO
//!     nested inner box!) smoothly blooms outward (`+6pt` left/right/bottom) & upward (`+36pt` top)
//!     from `screen_rect` to `(0, 0, window_w, window_h)` while its top corners interpolate from
//!     `screen_radius` to a crisp `12.0pt` macOS rounded square, its bottom corners expand
//!     concentrically (`screen_radius + 6.0 * p`), and the 3 Retina SDF macOS traffic lights
//!     (`#FF5F57` close, `#FEBC2E` minimize, `#4A4A4D` disabled-zoom, with `"x"` / `"-"` hover
//!     glyphs) fade in cleanly with `alpha = p` strictly inside the revealed 36pt top bar (`y < 36`)
//!     while `screen_rect` stays 100% stationary.
//!   - On-demand high-risk approval pending on THIS phone window: renders a sleek translucent
//!     rounded-glass bottom SDF vector pill with a crisp green check button (Approve) and subtle X
//!     button (Dismiss).

use crate::client::{
    InputErrorNotice, TileSnapshot, is_input_error_active, is_pending_approval_active,
};
use crate::cursor::SdfTouchCursor;
use crate::decoder::FramePixelFormat;
use crate::layout::{
    OuterChromeLayout, Rect, TRAFFIC_LIGHT_SPACING, TileLayout, TopNavButton, WindowLayout,
};
use crate::toast_text::{RasterizedToastText, format_input_error_notice, rasterize_toast_text};
use bytemuck::{Pod, Zeroable};
use mgo_core::{ControlOwner, now_ms};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;
use winit::window::Window;

/// Each independent phone window draws at most ~6 quads (outer shell, bezel, screen, SDF cursor,
/// optional approval pill, or placeholder dot). 16 slots (4 KB) provides generous headroom per window.
const MAX_QUADS_PER_WINDOW: usize = 16;
const UNIFORM_STRIDE: usize = 256;

/// Microscopic invisible alpha floor (`~1/255`) emitted strictly inside the idle top outer header
/// trigger band (`y < 36.0`) so macOS WindowServer delivers `CursorMoved` over the transparent
/// top gutter while keeping left/right/bottom 6pt margins strictly `alpha = 0.0`.
pub const IDLE_TOP_TRIGGER_ALPHA: f32 = 0.004;
/// Maximum obsidian fill opacity of the single hover-bloom frame at `hover_progress == 1.0`.
pub const HOVER_FRAME_FILL_ALPHA: f32 = 0.94;
/// Ultra-subtle translucent white glass hairline opacity (`rgba(255, 255, 255, 0.075)`) for Idle
/// state at rest (`hover_progress == 0.0`) on THE ONE AND ONLY 1.0pt continuous hairline tracing
/// the outer edge of the unified bloom frame, matching Apple's native macOS iPhone Mirroring
/// whisper-light glass rim.
pub const HOVER_FRAME_BORDER_ALPHA: f32 = 0.075;
/// Gentle hover-expanded translucent white glass hairline opacity (`rgba(255, 255, 255, 0.10)`)
/// for Idle state at `hover_progress == 1.0` so the bloom transition stays silky and understated.
pub const HOVER_FRAME_EXPANDED_BORDER_ALPHA: f32 = 0.10;
/// Subtle outer hairline width in logical points on the single unified bloom frame.
pub const HOVER_FRAME_BORDER_WIDTH: f32 = 1.0;
/// Smooth fade-in duration (ms) for the transient input-error toast pill.
pub const INPUT_ERROR_FADE_IN_MS: u64 = 160;
/// Smooth fade-out duration (ms) preceding `expires_at_ms` for the transient input-error toast pill.
pub const INPUT_ERROR_FADE_OUT_MS: u64 = 280;

const ERROR_PILL_HEIGHT_PT: f32 = 30.0;
const ERROR_PILL_LEFT_PAD_PT: f32 = 10.0;
const ERROR_PILL_BADGE_MAX_R_PT: f32 = 7.5;
const ERROR_PILL_BADGE_TEXT_GAP_PT: f32 = 6.0;
const ERROR_PILL_RIGHT_PAD_PT: f32 = 12.0;

const QUAD_WGSL: &str = r#"
struct QuadUniform {
    rect: vec4<f32>,         // x, y, w, h in logical px
    viewport: vec4<f32>,     // vw, vh, radius, border_width_or_scale
    fill_color: vec4<f32>,   // linear/srgb rgba
    border_color: vec4<f32>, // linear/srgb rgba (mode 4: amber alert; mode 5: cursor rim)
    params: vec4<f32>,       // mode (0=rounded_quad, 1=textured, 2=backdrop, 3=unified_bezel, 4=approval_pill, 5=sdf_cursor, 6=top_hover_hit_floor, 7=top_nav_buttons, 8=input_error_pill), ...
    extra: vec4<f32>,        // mode-specific parameters
    corner_radii: vec4<f32>, // per-corner logical radii: (top_right, bottom_right, top_left, bottom_left)
};

@group(0) @binding(0) var<uniform> u: QuadUniform;
@group(1) @binding(0) var t_diffuse: texture_2d<f32>;
@group(1) @binding(1) var s_diffuse: sampler;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let uv = corners[vid];
    let px = u.rect.x + uv.x * u.rect.z;
    let py = u.rect.y + uv.y * u.rect.w;
    let ndc_x = (px / max(u.viewport.x, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (py / max(u.viewport.y, 1.0)) * 2.0;

    var out: VsOut;
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(r, r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - r;
}

// Exact Inigo Quilez per-corner 4-radius rounded-box SDF in Y-down screen coordinates
// (`p.y < 0.0` is top, `p.y > 0.0` is bottom):
// `r = vec4<f32>(top_right, bottom_right, top_left, bottom_left)`.
fn sd_rounded_box_4r(p: vec2<f32>, b: vec2<f32>, r: vec4<f32>) -> f32 {
    let rx = select(r.zw, r.xy, p.x > 0.0);
    let rad = select(rx.x, rx.y, p.y > 0.0);
    let q = abs(p) - b + vec2<f32>(rad, rad);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - rad;
}

fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let h = clamp(dot(pa, ba) / max(dot(ba, ba), 0.0001), 0.0, 1.0);
    return length(pa - ba * h);
}

// Analytical Retina SDF pushpin angled 45 degrees (head up-right, needle down-left) sized cleanly
// inside the 12pt 3rd macOS traffic-light circle.
fn sd_pushpin(p: vec2<f32>) -> f32 {
    let k = 0.70710678;
    let q = vec2<f32>((p.x + p.y) * k, (p.x - p.y) * k);
    let d_cap = sd_segment(q, vec2<f32>(-1.10, 2.20), vec2<f32>(1.10, 2.20)) - 0.42;
    let d_body = sd_rounded_box(q - vec2<f32>(0.0, 1.25), vec2<f32>(0.72, 0.90), 0.22);
    let d_flange = sd_segment(q, vec2<f32>(-1.55, 0.25), vec2<f32>(1.55, 0.25)) - 0.44;
    let d_needle = sd_segment(q, vec2<f32>(0.0, 0.10), vec2<f32>(0.0, -2.70)) - 0.36;
    return min(min(d_cap, d_body), min(d_flange, d_needle));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let mode = u.params.x;
    if (mode > 1.5 && mode < 2.5) {
        // Clean flat obsidian backdrop.
        return vec4<f32>(u.fill_color.rgb, 1.0);
    }

    let size = u.rect.zw;
    let half_size = size * 0.5;
    let pos = in.uv * size;
    let local = pos - half_size;
    let max_r = min(half_size.x, half_size.y);
    let radius = min(u.viewport.z, max_r);
    let radii = clamp(u.corner_radii, vec4<f32>(0.0), vec4<f32>(max_r));
    let dist = sd_rounded_box_4r(local, half_size, radii);

    if (mode > 2.5 && mode < 3.5) {
        // Mode 3: Single unified dark obsidian frame that smoothly blooms outward & upward from
        // `screen_rect` on top hover (`hover_progress`: 0.0 -> 1.0), traced by ONE subtle 1.0pt
        // outer hairline (ZERO double-border lines or nested inner box!) with Retina SDF macOS
        // traffic lights (Red #FF5F57, Yellow #FEBC2E, Muted Grey #4A4A4D) fading in with
        // `alpha = hover_progress` strictly inside the revealed 36pt top bar (`y < 36.0`).
        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        if (aa <= 0.001) {
            discard;
        }

        let is_srgb = u.params.y > 0.5;
        let chrome_a = clamp(u.params.z, 0.0, 1.0);
        let flags = u.params.w;
        let is_pinned = flags >= 1.5;
        let hover_tl = (flags - select(0.0, 2.0, is_pinned)) > 0.5;
        let border_w = max(u.viewport.z, 0.0);
        let cap_h = u.extra.x;

        // ONE continuous subtle outer hairline tracing this single unified frame smoothly.
        let border_cov = select(
            0.0,
            smoothstep(-border_w - px_aa, -border_w + px_aa, dist),
            border_w > 0.01
        );
        let sheen = (1.0 - in.uv.y) * 0.004;
        let body_rgb = u.fill_color.rgb + vec3<f32>(sheen, sheen, sheen);
        let fill_a = u.fill_color.a;
        let border_a = border_cov * u.border_color.a;
        var alpha = border_a + fill_a * (1.0 - border_a);
        var rgb = select(
            u.border_color.rgb,
            (u.border_color.rgb * border_a + body_rgb * fill_a * (1.0 - border_a)) / max(alpha, 0.0001),
            fill_a > 0.001
        );

        // External macOS traffic lights fade in cleanly (`alpha = hover_progress`) strictly inside
        // the newly revealed top bar (`pos.y <= cap_h`, strictly above `screen_rect.y`).
        if (chrome_a > 0.001 && cap_h > 0.5 && pos.y <= cap_h) {
            let tl_r = 6.0;
            let red_c = vec2<f32>(u.extra.y, u.extra.z);
            let yel_c = vec2<f32>(u.extra.y + u.extra.w, u.extra.z);
            let gry_c = vec2<f32>(u.extra.y + u.extra.w * 2.0, u.extra.z);
            let tl_rgb_blend = clamp(chrome_a / max(alpha, 0.001), 0.0, 1.0);

            // 1. Red Close button (#FF5F57) + subtle darker rim + SDF "x" on traffic-light hover
            let p_red = pos - red_c;
            let d_red = length(p_red) - tl_r;
            let red_cov = 1.0 - smoothstep(-px_aa, px_aa, d_red);
            if (red_cov > 0.001) {
                let red_fill = select(
                    vec3<f32>(1.0, 0.3725, 0.3412),
                    vec3<f32>(1.0, 0.1144, 0.0953),
                    is_srgb
                );
                let red_rim = select(
                    vec3<f32>(0.8784, 0.2667, 0.2431),
                    vec3<f32>(0.7454, 0.0578, 0.0482),
                    is_srgb
                );
                let rim_t = smoothstep(-0.65 - px_aa, -0.65 + px_aa, d_red);
                var dot_rgb = mix(red_fill, red_rim, rim_t * 0.55);
                if (hover_tl) {
                    let arm = 2.65;
                    let stroke = 0.65;
                    let x_d = min(
                        sd_segment(p_red, vec2<f32>(-arm, -arm), vec2<f32>(arm, arm)),
                        sd_segment(p_red, vec2<f32>(arm, -arm), vec2<f32>(-arm, arm))
                    ) - stroke;
                    let x_cov = 1.0 - smoothstep(-px_aa, px_aa, x_d);
                    let glyph_col = select(
                        vec3<f32>(0.30, 0.0, 0.0),
                        vec3<f32>(0.074, 0.0, 0.0),
                        is_srgb
                    );
                    dot_rgb = mix(dot_rgb, glyph_col, x_cov * 0.80);
                }
                rgb = mix(rgb, dot_rgb, red_cov * tl_rgb_blend);
                alpha = max(alpha, red_cov * chrome_a);
            }

            // 2. Yellow Minimize button (#FEBC2E) + subtle darker rim + SDF "-" on traffic-light hover
            let p_yel = pos - yel_c;
            let d_yel = length(p_yel) - tl_r;
            let yel_cov = 1.0 - smoothstep(-px_aa, px_aa, d_yel);
            if (yel_cov > 0.001) {
                let yel_fill = select(
                    vec3<f32>(0.9961, 0.7373, 0.1804),
                    vec3<f32>(0.9911, 0.5029, 0.0273),
                    is_srgb
                );
                let yel_rim = select(
                    vec3<f32>(0.8706, 0.6314, 0.1373),
                    vec3<f32>(0.7305, 0.3564, 0.0168),
                    is_srgb
                );
                let rim_t = smoothstep(-0.65 - px_aa, -0.65 + px_aa, d_yel);
                var dot_rgb = mix(yel_fill, yel_rim, rim_t * 0.55);
                if (hover_tl) {
                    let minus_d = sd_segment(p_yel, vec2<f32>(-3.1, 0.0), vec2<f32>(3.1, 0.0)) - 0.65;
                    let minus_cov = 1.0 - smoothstep(-px_aa, px_aa, minus_d);
                    let glyph_col = select(
                        vec3<f32>(0.416, 0.263, 0.0),
                        vec3<f32>(0.145, 0.056, 0.0),
                        is_srgb
                    );
                    dot_rgb = mix(dot_rgb, glyph_col, minus_cov * 0.80);
                }
                rgb = mix(rgb, dot_rgb, yel_cov * tl_rgb_blend);
                alpha = max(alpha, yel_cov * chrome_a);
            }

            // 3. Per-window Always-on-Top Pin toggle dot:
            //    - Unpinned: muted grey (#4A4A4D) with subtle Retina SDF pushpin on hover
            //    - Pinned: vibrant macOS green (#28C840) with always-visible Retina SDF pushpin
            let p_pin = pos - gry_c;
            let d_pin_dot = length(p_pin) - tl_r;
            let pin_cov = 1.0 - smoothstep(-px_aa, px_aa, d_pin_dot);
            if (pin_cov > 0.001) {
                let rim_t = smoothstep(-0.65 - px_aa, -0.65 + px_aa, d_pin_dot);
                var dot_rgb: vec3<f32>;
                if (is_pinned) {
                    let grn_fill = select(
                        vec3<f32>(0.1569, 0.7843, 0.2510),
                        vec3<f32>(0.0212, 0.5776, 0.0513),
                        is_srgb
                    );
                    let grn_rim = select(
                        vec3<f32>(0.1176, 0.6588, 0.2039),
                        vec3<f32>(0.0130, 0.3916, 0.0343),
                        is_srgb
                    );
                    dot_rgb = mix(grn_fill, grn_rim, rim_t * 0.55);
                } else {
                    let gry_fill = select(
                        vec3<f32>(0.2902, 0.2902, 0.3020),
                        vec3<f32>(0.0685, 0.0685, 0.0742),
                        is_srgb
                    );
                    dot_rgb = mix(gry_fill, vec3<f32>(1.0, 1.0, 1.0), rim_t * 0.08);
                }
                if (is_pinned || hover_tl) {
                    let d_glyph = sd_pushpin(p_pin);
                    let glyph_cov = 1.0 - smoothstep(-px_aa, px_aa, d_glyph);
                    let glyph_col = select(
                        select(
                            vec3<f32>(0.84, 0.86, 0.90),
                            vec3<f32>(0.672, 0.710, 0.787),
                            is_srgb
                        ),
                        select(
                            vec3<f32>(0.0, 0.32, 0.06),
                            vec3<f32>(0.0, 0.084, 0.005),
                            is_srgb
                        ),
                        is_pinned
                    );
                    dot_rgb = mix(dot_rgb, glyph_col, glyph_cov * 0.85);
                }
                rgb = mix(rgb, dot_rgb, pin_cov * tl_rgb_blend);
                alpha = max(alpha, pin_cov * chrome_a);
            }
        }

        let final_alpha = alpha * aa;
        if (final_alpha <= 0.001) {
            discard;
        }
        return vec4<f32>(rgb, final_alpha);
    }

    if (mode > 7.5) {
        // Mode 8: Frosted dark obsidian bottom input-error toast pill with subtle red `!` badge,
        // whisper-subtle frosted glass rim (NO awkward bright red outer box), crisp Retina-sharp
        // rasterized text (`t_diffuse`), and smooth fade-in / fade-out.
        // Sample `t_diffuse` up front in strictly uniform control flow for WGSL/Naga validity.
        let text_origin = vec2<f32>(u.extra.x, u.extra.y);
        let text_size = max(vec2<f32>(u.extra.z, u.extra.w), vec2<f32>(0.001, 0.001));
        let text_uv = (pos - text_origin) / text_size;
        let text_sample = textureSample(
            t_diffuse,
            s_diffuse,
            clamp(text_uv, vec2<f32>(0.0), vec2<f32>(1.0))
        );

        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        let fade_a = clamp(u.params.z, 0.0, 1.0);
        if (aa <= 0.001 || fade_a <= 0.001) {
            discard;
        }
        let is_srgb = u.params.y > 0.5;

        // Frosted dark obsidian pill + whisper-subtle 1.0pt white glass rim.
        let rim_cov = smoothstep(-1.0 - px_aa, -1.0 + px_aa, dist);
        let glass_rim_a = 0.14;
        var rgb = mix(u.fill_color.rgb, vec3<f32>(1.0, 1.0, 1.0), rim_cov * glass_rim_a);
        var alpha = max(u.fill_color.a, rim_cov * glass_rim_a);

        // Subtle red `!` circular badge on left + crisp analytical SDF white exclamation mark.
        let badge_r = min(7.5, half_size.y * 0.54);
        let badge_c = vec2<f32>(-half_size.x + 10.0 + badge_r, 0.0);
        let p_badge = local - badge_c;
        let d_badge = length(p_badge) - badge_r;
        let badge_cov = 1.0 - smoothstep(-px_aa, px_aa, d_badge);
        rgb = mix(rgb, u.border_color.rgb, badge_cov * u.border_color.a);
        alpha = max(alpha, badge_cov * u.border_color.a);

        let d_bar = sd_segment(
            p_badge,
            vec2<f32>(0.0, -badge_r * 0.44),
            vec2<f32>(0.0, badge_r * 0.08)
        ) - max(badge_r * 0.14, 0.80);
        let d_dot = length(p_badge - vec2<f32>(0.0, badge_r * 0.42)) - max(badge_r * 0.15, 0.85);
        let excl_cov = (1.0 - smoothstep(-px_aa, px_aa, min(d_bar, d_dot))) * badge_cov;
        let white_rgb = select(
            vec3<f32>(0.97, 0.97, 0.99),
            vec3<f32>(0.934, 0.934, 0.978),
            is_srgb
        );
        rgb = mix(rgb, white_rgb, excl_cov);

        // Crisp Retina text composited inside its pixel-aligned sub-rect `[extra.xy, extra.zw]`.
        let in_text = u.extra.z > 0.5
            && u.extra.w > 0.5
            && text_uv.x >= 0.0
            && text_uv.x <= 1.0
            && text_uv.y >= 0.0
            && text_uv.y <= 1.0;
        let text_a = select(0.0, text_sample.a, in_text);
        rgb = mix(rgb, white_rgb, text_a);
        alpha = max(alpha, text_a);

        return vec4<f32>(rgb, alpha * aa * fade_a);
    }

    if (mode > 6.5 && mode < 7.5) {
        // Mode 7: Retina analytical WGSL SDF top-right navigation buttons strictly inside the
        // revealed 36pt top hover header bar (right-to-left: AppSwitch, Home, Back), with crisp
        // hover AND pressed highlight feedback.
        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let clip_aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        let chrome_a = clamp(u.params.z, 0.0, 1.0);
        if (clip_aa <= 0.001 || chrome_a <= 0.001) {
            discard;
        }

        let hovered_idx = u.params.w;
        let pressed_idx = u.fill_color.z;
        let back_c = vec2<f32>(u.extra.x, u.extra.w);
        let home_c = vec2<f32>(u.extra.y, u.extra.w);
        let app_c = vec2<f32>(u.extra.z, u.extra.w);
        let pill_half = vec2<f32>(11.0, 11.0);
        let pill_r = 6.0;

        var pill_a = 0.0;
        var glyph_a = 0.0;

        // 1. Back (<) — 3rd from right
        if (u.extra.x > 0.5) {
            let p_back = pos - back_c;
            let is_hov = hovered_idx > 0.5 && hovered_idx < 1.5;
            let is_prs = pressed_idx > 0.5 && pressed_idx < 1.5;
            if (is_hov || is_prs) {
                let d_pill = sd_rounded_box(p_back, pill_half, pill_r);
                let bg_strength = select(0.12, 0.28, is_prs);
                pill_a = max(pill_a, (1.0 - smoothstep(-px_aa, px_aa, d_pill)) * bg_strength);
            }
            let d_chev = min(
                sd_segment(p_back, vec2<f32>(2.1, -4.6), vec2<f32>(-2.5, 0.0)),
                sd_segment(p_back, vec2<f32>(-2.5, 0.0), vec2<f32>(2.1, 4.6))
            ) - 0.78;
            let cov = 1.0 - smoothstep(-px_aa, px_aa, d_chev);
            let intensity = select(select(0.72, 0.98, is_hov), 1.0, is_prs);
            glyph_a = max(glyph_a, cov * intensity);
        }

        // 2. Home (3x3 rounded-square app grid, matching Apple iPhone Mirroring) — 2nd from right
        if (u.extra.y > 0.5) {
            let p_home = pos - home_c;
            let is_hov = hovered_idx > 1.5 && hovered_idx < 2.5;
            let is_prs = pressed_idx > 1.5 && pressed_idx < 2.5;
            if (is_hov || is_prs) {
                let d_pill = sd_rounded_box(p_home, pill_half, pill_r);
                let bg_strength = select(0.12, 0.28, is_prs);
                pill_a = max(pill_a, (1.0 - smoothstep(-px_aa, px_aa, d_pill)) * bg_strength);
            }
            let cell = round(clamp(p_home / 4.0, vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0)));
            let q_home = p_home - cell * 4.0;
            let d_grid = sd_rounded_box(q_home, vec2<f32>(1.15, 1.15), 0.50);
            let cov = 1.0 - smoothstep(-px_aa, px_aa, d_grid);
            let intensity = select(select(0.72, 0.98, is_hov), 1.0, is_prs);
            glyph_a = max(glyph_a, cov * intensity);
        }

        // 3. App Switcher (layered rounded cards, matching Apple iPhone Mirroring) — rightmost
        if (u.extra.z > 0.5) {
            let p_app = pos - app_c;
            let is_hov = hovered_idx > 2.5 && hovered_idx < 3.5;
            let is_prs = pressed_idx > 2.5 && pressed_idx < 3.5;
            if (is_hov || is_prs) {
                let d_pill = sd_rounded_box(p_app, pill_half, pill_r);
                let bg_strength = select(0.12, 0.28, is_prs);
                pill_a = max(pill_a, (1.0 - smoothstep(-px_aa, px_aa, d_pill)) * bg_strength);
            }
            // Front rounded card outline (rightmost card)
            let d_front_fill = sd_rounded_box(p_app - vec2<f32>(2.1, 0.0), vec2<f32>(3.3, 4.9), 1.35);
            let d_front_stroke = abs(d_front_fill) - 0.62;
            let cov_front = 1.0 - smoothstep(-px_aa, px_aa, d_front_stroke);

            // Mid rear card frame peeking to the left, cleanly occluded behind front card
            let d_mid_fill = sd_rounded_box(p_app - vec2<f32>(-0.9, 0.0), vec2<f32>(3.1, 4.1), 1.15);
            let d_mid_stroke = abs(d_mid_fill) - 0.58;
            let mask_out_front = smoothstep(0.55 - px_aa, 0.55 + px_aa, d_front_fill);
            let cov_mid = (1.0 - smoothstep(-px_aa, px_aa, d_mid_stroke)) * mask_out_front;

            // Far rear card frame peeking further left, cleanly occluded behind mid & front cards
            let d_far_fill = sd_rounded_box(p_app - vec2<f32>(-3.4, 0.0), vec2<f32>(2.3, 3.2), 0.95);
            let d_far_stroke = abs(d_far_fill) - 0.52;
            let mask_out_mid = smoothstep(0.55 - px_aa, 0.55 + px_aa, d_mid_fill);
            let cov_far = (1.0 - smoothstep(-px_aa, px_aa, d_far_stroke)) * mask_out_mid * mask_out_front;

            let cov = max(cov_front, max(cov_mid * 0.88, cov_far * 0.72));
            let intensity = select(select(0.72, 0.98, is_hov), 1.0, is_prs);
            glyph_a = max(glyph_a, cov * intensity);
        }

        let out_a = (glyph_a + pill_a * (1.0 - glyph_a)) * chrome_a * clip_aa;
        if (out_a <= 0.001) {
            discard;
        }
        return vec4<f32>(1.0, 1.0, 1.0, out_a);
    }

    if (mode > 5.5 && mode < 6.5) {
        // Mode 6: Microscopic invisible alpha hit floor (~1/255) strictly inside the top 36pt
        // transparent header band so macOS AppKit reliably delivers hover events above the idle
        // phone bezel while keeping sides, bottom, and exterior corners strictly alpha = 0.0.
        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        if (aa <= 0.001) {
            discard;
        }
        return vec4<f32>(0.0, 0.0, 0.0, clamp(u.params.z, 0.0, 1.0) * aa);
    }

    let aa = 1.0 - smoothstep(-0.75, 0.75, dist);
    if (aa <= 0.001) {
        discard;
    }

    if (mode > 4.5 && mode < 5.5) {
        // Mode 5: Native Retina analytical SDF touch-point circle composited strictly inside the
        // rounded phone video viewport (`u.rect` / `u.viewport.z`), evaluated at full physical
        // framebuffer pixel resolution (`in.clip_pos.xy`) with 1.0 physical-pixel smoothstep AA.
        let center_px = vec2<f32>(u.params.y, u.params.z);
        let radius_px = u.params.w;
        let rim_w_px = u.extra.x;
        let shadow_px = u.extra.y;
        let shadow_max_a = u.extra.z;
        let cursor_opacity = u.extra.w;

        let dist_px = length(in.clip_pos.xy - center_px);
        let d_outer = dist_px - radius_px;
        if (d_outer > shadow_px + 1.5) {
            discard;
        }

        // Exact 1.0 physical-pixel smoothstep anti-aliasing at outer circle and inner rim edges.
        let outer_cov = 1.0 - smoothstep(-0.5, 0.5, d_outer);
        let d_inner = dist_px - max(radius_px - rim_w_px, 0.0);
        let inner_cov = 1.0 - smoothstep(-0.5, 0.5, d_inner);
        let rim_cov = clamp(outer_cov - inner_cov, 0.0, 1.0);

        // Soft dark outer drop-shadow halo feathering cleanly outside the disc so the touch circle
        // pops crisply on both bright white and dark phone screens without muddying the interior.
        let shadow_t = clamp(1.0 - max(d_outer, 0.0) / max(shadow_px, 0.001), 0.0, 1.0);
        let outside_cov = 1.0 - outer_cov;
        let shadow_a = shadow_t * shadow_t * shadow_max_a * outside_cov;

        // Disjoint sub-pixel area integration across interior, luminous rim, and outer shadow
        // (inner_cov + rim_cov + outside_cov == 1.0 exactly -> zero seam at rim boundaries).
        let fill_a = u.fill_color.a * inner_cov;
        let rim_a = u.border_color.a * rim_cov;
        let premul_rgb = u.fill_color.rgb * fill_a + u.border_color.rgb * rim_a;
        let out_a = fill_a + rim_a + shadow_a;

        let final_a = out_a * aa * cursor_opacity;
        if (final_a <= 0.001) {
            discard;
        }
        let straight_rgb = premul_rgb / max(out_a, 0.0001);
        return vec4<f32>(straight_rgb, final_a);
    }

    if (mode > 3.5) {
        // Mode 4: Sleek on-demand translucent rounded-glass bottom approval pill:
        // [amber alert dot] [minimal glass bar] [green check Approve] [subtle X Dismiss]
        let pill_border = smoothstep(-1.25, -0.15, dist);
        let rim_rgb = mix(vec3<f32>(0.78, 0.81, 0.88), u.border_color.rgb, 0.25);
        var rgb = mix(u.fill_color.rgb, rim_rgb, pill_border * 0.30);
        var alpha = u.fill_color.a;

        let btn_r = half_size.y * 0.72;

        // 1. Left amber high-risk indicator (soft halo + crisp core dot)
        let alert_c = vec2<f32>(-half_size.x + half_size.y, 0.0);
        let alert_dist = length(local - alert_c);
        let halo_cov = (1.0 - smoothstep(half_size.y * 0.22, half_size.y * 0.56, alert_dist)) * 0.28;
        let core_cov = 1.0 - smoothstep(-0.55, 0.55, alert_dist - half_size.y * 0.28);
        rgb = mix(rgb, u.border_color.rgb, max(halo_cov, core_cov));
        alpha = max(alpha, core_cov);

        // 2. Subtle frosted accent bar between indicator and Approve button when wide enough
        let approve_c = vec2<f32>(half_size.x - half_size.y * 2.70, 0.0);
        let bar_left = alert_c.x + half_size.y * 0.62;
        let bar_right = approve_c.x - btn_r - 6.0;
        let bar_half_w = (bar_right - bar_left) * 0.5;
        if (bar_half_w >= 4.0) {
            let bar_c = vec2<f32>((bar_left + bar_right) * 0.5, 0.0);
            let bar_d = sd_rounded_box(local - bar_c, vec2<f32>(bar_half_w, 1.6), 1.6);
            let bar_cov = (1.0 - smoothstep(-0.55, 0.55, bar_d)) * 0.26;
            rgb = mix(rgb, vec3<f32>(0.88, 0.90, 0.95), bar_cov);
        }

        // 3. Crisp emerald green circular Approve button + razor-sharp white checkmark
        let approve_d = length(local - approve_c) - btn_r;
        let approve_cov = 1.0 - smoothstep(-0.65, 0.65, approve_d);
        let approve_rgb = select(
            vec3<f32>(0.063, 0.725, 0.506),
            vec3<f32>(0.0052, 0.485, 0.219),
            u.params.y > 0.5
        );
        rgb = mix(rgb, approve_rgb, approve_cov);
        alpha = max(alpha, approve_cov);

        let p_chk = local - approve_c;
        let chk_a = vec2<f32>(-0.34, 0.02) * btn_r;
        let chk_b = vec2<f32>(-0.08, 0.28) * btn_r;
        let chk_c = vec2<f32>(0.38, -0.24) * btn_r;
        let chk_stroke = max(btn_r * 0.13, 1.05);
        let chk_d = min(sd_segment(p_chk, chk_a, chk_b), sd_segment(p_chk, chk_b, chk_c)) - chk_stroke;
        let chk_cov = (1.0 - smoothstep(-0.55, 0.55, chk_d)) * approve_cov;
        rgb = mix(rgb, vec3<f32>(0.98, 0.99, 1.0), chk_cov);

        // 4. Subtle frosted circular Dismiss button + crisp light-grey X
        let dismiss_c = vec2<f32>(half_size.x - half_size.y, 0.0);
        let dismiss_d = length(local - dismiss_c) - btn_r;
        let dismiss_cov = 1.0 - smoothstep(-0.65, 0.65, dismiss_d);
        let dismiss_bg = select(
            vec3<f32>(0.26, 0.28, 0.34),
            vec3<f32>(0.055, 0.063, 0.094),
            u.params.y > 0.5
        );
        rgb = mix(rgb, dismiss_bg, dismiss_cov * 0.75);
        alpha = max(alpha, dismiss_cov * 0.88);

        let p_x = local - dismiss_c;
        let x_arm = btn_r * 0.28;
        let x_stroke = max(btn_r * 0.11, 0.95);
        let x_d = min(
            sd_segment(p_x, vec2<f32>(-x_arm, -x_arm), vec2<f32>(x_arm, x_arm)),
            sd_segment(p_x, vec2<f32>(x_arm, -x_arm), vec2<f32>(-x_arm, x_arm))
        ) - x_stroke;
        let x_cov = (1.0 - smoothstep(-0.55, 0.55, x_d)) * 0.88 * dismiss_cov;
        rgb = mix(rgb, vec3<f32>(0.88, 0.90, 0.95), x_cov);

        return vec4<f32>(rgb, alpha * aa * u.params.z);
    }

    if (mode > 0.5) {
        let texel = textureSample(t_diffuse, s_diffuse, in.uv);
        let sf = max(u.extra.x, 1.0);
        let px_aa = 0.5 / sf;
        let screen_aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        if (screen_aa <= 0.001) {
            discard;
        }
        // Optional razor-thin 1.0pt translucent edge accent on active Human/AI/reconnecting
        // control states (`0.0` in idle -> pure floating glass display with ZERO border!).
        let rim_w = max(u.viewport.w, 0.0);
        let rim_cov = select(
            0.0,
            smoothstep(-rim_w - px_aa, -rim_w + px_aa, dist),
            rim_w > 0.01
        );
        let rgb = mix(texel.rgb, u.border_color.rgb, rim_cov * u.border_color.a);
        return vec4<f32>(rgb, texel.a * screen_aa * u.params.z);
    }

    // Mode 0: Sleek dark metallic phone bezel with crisp Retina-AA hairline outer rim (1.0pt idle,
    // 1.25pt active focus accent) and an always-refined subtle 1.0pt inner hairline framing the
    // phone screen edge (softening cleanly from 6% idle to 11% when outer hover chrome is revealed).
    let sf = max(u.extra.x, 1.0);
    let px_aa = 0.5 / sf;
    let bezel_aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
    if (bezel_aa <= 0.001) {
        discard;
    }
    let border_w = max(u.viewport.w, 0.0);
    let border_mix = select(
        0.0,
        smoothstep(-border_w - px_aa, -border_w + px_aa, dist),
        border_w > 0.01
    );
    let sheen = (1.0 - in.uv.y) * 0.004;
    let body_rgb = u.fill_color.rgb + vec3<f32>(sheen, sheen, sheen);
    var rgb = mix(body_rgb, u.border_color.rgb, border_mix * u.border_color.a);

    let bezel_pad = u.params.y;
    let chrome_a = clamp(u.params.w, 0.0, 1.0);
    if (bezel_pad > 0.5) {
        let inner_half = max(half_size - vec2<f32>(bezel_pad, bezel_pad), vec2<f32>(1.0, 1.0));
        let inner_r = max(radius - bezel_pad, 0.0);
        let inner_d = sd_rounded_box(local, inner_half, inner_r);
        let inner_rim = 1.0 - smoothstep(-px_aa, px_aa, abs(inner_d - 0.5) - 0.5);
        let inner_rim_a = mix(0.06, 0.11, chrome_a);
        rgb = mix(rgb, vec3<f32>(1.0, 1.0, 1.0), inner_rim * inner_rim_a);
    }

    let alpha = max(u.fill_color.a, border_mix * u.border_color.a) * bezel_aa * u.params.z;
    return vec4<f32>(rgb, alpha);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct QuadUniform {
    rect: [f32; 4],
    viewport: [f32; 4],
    fill_color: [f32; 4],
    border_color: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
    corner_radii: [f32; 4],
}

/// Parameters controlling the external macOS iPhone Mirroring outer hover chrome shell rendering
/// for ONE independent floating phone window.
#[derive(Debug, Clone, Copy)]
pub struct OuterChromeRenderState<'a> {
    pub layout: &'a OuterChromeLayout,
    pub alpha: f32,
    pub scale_factor: f32,
    pub hovering_traffic_lights: bool,
    pub pinned: bool,
    pub hovered_nav_button: Option<TopNavButton>,
    pub pressed_nav_button: Option<TopNavButton>,
}

struct GpuTextureEntry {
    device_id: String,
    width: u32,
    height: u32,
    pixel_format: FramePixelFormat,
    generation: u64,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Cached GPU texture for the active error toast message so text is rasterized and uploaded ONLY
/// when the message text, available pill width, or HiDPI scale factor actually changes.
struct ToastTextTextureEntry {
    text: String,
    max_text_w_q: u32,
    scale_factor_q: u32,
    logical_width: f32,
    logical_height: f32,
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// Shared GPU resources initialized ONCE lazily on first window creation and reused across all
/// `1..=15` independent phone windows (`SurfaceRenderer` instances).
pub struct GpuContext {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    shader: wgpu::ShaderModule,
    uniform_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    sampler: wgpu::Sampler,
    dummy_tex_bg: wgpu::BindGroup,
    adapter_name: String,
}

impl GpuContext {
    /// Lazily initializes the shared GPU device/queue/shader/sampler and builds the first
    /// window's [`SurfaceRenderer`] in a single step.
    pub fn new_for_window(window: Arc<Window>) -> Result<(Self, SurfaceRenderer), String> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });
        let surface = instance
            .create_surface(window)
            .map_err(|e| format!("create_surface failed: {e}"))?;

        let adapter = pollster::block_on(async {
            match instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: Some(&surface),
                    force_fallback_adapter: false,
                })
                .await
            {
                Ok(a) => Ok(a),
                Err(_) => {
                    instance
                        .request_adapter(&wgpu::RequestAdapterOptions {
                            power_preference: wgpu::PowerPreference::LowPower,
                            compatible_surface: Some(&surface),
                            force_fallback_adapter: true,
                        })
                        .await
                }
            }
        })
        .map_err(|e| format!("no compatible GPU or software fallback adapter found: {e}"))?;

        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?})", info.name, info.backend);
        info!(adapter = %adapter_name, "initialized shared wgpu GpuContext");

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("mgo-desktop-shared-device"),
            required_features: wgpu::Features::empty(),
            required_limits:
                wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mgo-quad-shader"),
            source: wgpu::ShaderSource::Wgsl(QUAD_WGSL.into()),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quad-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<QuadUniform>() as u64
                    ),
                },
                count: None,
            }],
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quad-tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quad-pipeline-layout"),
            bind_group_layouts: &[&uniform_bgl, &tex_bgl],
            push_constant_ranges: &[],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mgo-linear-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // Subtle dark slate placeholder until first video frame arrives.
        let (_dummy_tex, dummy_tex_bg) = create_video_texture(
            &device,
            &queue,
            &tex_bgl,
            &sampler,
            1,
            1,
            FramePixelFormat::Rgba8,
            &[14, 15, 19, 255],
        );

        let mut ctx = Self {
            instance,
            adapter,
            device,
            queue,
            shader,
            uniform_bgl,
            tex_bgl,
            pipeline_layout,
            pipelines: HashMap::new(),
            sampler,
            dummy_tex_bg,
            adapter_name,
        };
        let renderer = ctx.create_surface_renderer_from_surface(surface, width, height)?;
        Ok((ctx, renderer))
    }

    /// Creates a lightweight per-window [`SurfaceRenderer`] sharing this [`GpuContext`]'s
    /// `Device`, `Queue`, `Sampler`, shader, and format-keyed `RenderPipeline` cache.
    pub fn create_surface_renderer(
        &mut self,
        window: Arc<Window>,
    ) -> Result<SurfaceRenderer, String> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let surface = self
            .instance
            .create_surface(window)
            .map_err(|e| format!("create_surface failed: {e}"))?;
        self.create_surface_renderer_from_surface(surface, width, height)
    }

    fn create_surface_renderer_from_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<SurfaceRenderer, String> {
        let caps = surface.get_capabilities(&self.adapter);
        if caps.formats.is_empty() || caps.present_modes.is_empty() {
            return Err("surface reported empty capabilities on shared GPU adapter".to_string());
        }
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let surface_is_srgb = format.is_srgb();
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes[0]
        };

        let alpha_mode = select_transparent_alpha_mode(&caps.alpha_modes);
        info!(
            ?format,
            ?alpha_mode,
            available = ?caps.alpha_modes,
            "configured per-window wgpu surface"
        );

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&self.device, &config);

        self.ensure_pipeline_for_format(format);

        let uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("window-quad-uniform-ring"),
            size: (MAX_QUADS_PER_WINDOW * UNIFORM_STRIDE) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("window-quad-uniform-bg"),
            layout: &self.uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<QuadUniform>() as u64),
                }),
            }],
        });

        Ok(SurfaceRenderer {
            surface,
            config,
            uniform_buf,
            uniform_bg,
            video_texture: None,
            toast_text_texture: None,
            surface_is_srgb,
        })
    }

    fn ensure_pipeline_for_format(&mut self, format: wgpu::TextureFormat) {
        self.pipelines.entry(format).or_insert_with(|| {
            self.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("mgo-quad-pipeline"),
                    layout: Some(&self.pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &self.shader,
                        entry_point: Some("vs_main"),
                        buffers: &[],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &self.shader,
                        entry_point: Some("fs_main"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview: None,
                    cache: None,
                })
        });
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }
}

/// Lightweight per-window GPU surface & video texture renderer backed by a shared [`GpuContext`].
pub struct SurfaceRenderer {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    video_texture: Option<GpuTextureEntry>,
    toast_text_texture: Option<ToastTextTextureEntry>,
    surface_is_srgb: bool,
}

impl SurfaceRenderer {
    pub fn resize(&mut self, ctx: &GpuContext, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&ctx.device, &self.config);
        }
    }

    /// Releases this window's per-device RGBA texture (e.g. when transitioning back to the
    /// waiting placeholder after the last phone is physically unplugged).
    pub fn clear_video_texture(&mut self) {
        self.video_texture = None;
        self.toast_text_texture = None;
    }

    fn color(&self, r: u8, g: u8, b: u8, a: f32) -> [f32; 4] {
        srgb_rgba_for_surface([r, g, b], a, self.surface_is_srgb)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        logical_w: f32,
        logical_h: f32,
        tile: Option<&TileSnapshot>,
        layout: &WindowLayout,
        chrome: OuterChromeRenderState<'_>,
        daemon_connected: bool,
        sdf_cursor: Option<SdfTouchCursor>,
    ) -> Result<(), wgpu::SurfaceError> {
        // Upload newly decoded frame for THIS window's single phone (or drop texture when placeholder).
        if let Some(tile) = tile {
            if let Some(frame) = &tile.latest_frame {
                let needs_recreate = match &self.video_texture {
                    Some(e) => {
                        e.device_id != tile.descriptor.id
                            || e.width != frame.width
                            || e.height != frame.height
                            || e.pixel_format != frame.pixel_format
                    }
                    None => true,
                };
                if needs_recreate {
                    let (tex, bg) = create_video_texture(
                        &ctx.device,
                        &ctx.queue,
                        &ctx.tex_bgl,
                        &ctx.sampler,
                        frame.width.max(1),
                        frame.height.max(1),
                        frame.pixel_format,
                        &frame.rgba,
                    );
                    self.video_texture = Some(GpuTextureEntry {
                        device_id: tile.descriptor.id.clone(),
                        width: frame.width,
                        height: frame.height,
                        pixel_format: frame.pixel_format,
                        generation: tile.frame_generation,
                        texture: tex,
                        bind_group: bg,
                    });
                } else if let Some(entry) = self.video_texture.as_mut()
                    && entry.generation != tile.frame_generation
                {
                    upload_rgba(
                        &ctx.queue,
                        &entry.texture,
                        frame.width,
                        frame.height,
                        &frame.rgba,
                    );
                    entry.generation = tile.frame_generation;
                }
            } else if self
                .video_texture
                .as_ref()
                .is_some_and(|e| e.device_id != tile.descriptor.id)
            {
                self.video_texture = None;
            }
        } else {
            self.video_texture = None;
        }

        enum TexKind {
            Dummy,
            Video,
            ToastText,
        }
        let mut draws: Vec<(QuadUniform, TexKind)> = Vec::with_capacity(8);
        let chrome_alpha = chrome.alpha.clamp(0.0, 1.0);
        let srgb_flag = if self.surface_is_srgb { 1.0 } else { 0.0 };
        let now = now_ms();

        // Surface clears to transparent (0, 0, 0, 0) — ZERO opaque rectangular backdrop and ZERO
        // double-layered outer wrapper around the sides or bottom!
        // 0. Microscopic invisible alpha hit floor (~1/255) strictly inside the top 36pt header
        //    band while idle/animating so macOS AppKit reliably delivers hover events above the phone.
        if chrome_alpha < 0.999
            && chrome.layout.header_rect.w > 1.0
            && chrome.layout.header_rect.h > 0.5
        {
            draws.push((
                build_top_hover_hit_floor_uniform(logical_w, logical_h, chrome),
                TexKind::Dummy,
            ));
        }

        // 1. Zero-bezel idle phone screen + single unified bloom-on-hover dark obsidian frame.
        if let (Some(tile), Some(tile_layout)) = (tile, layout.tile.as_ref()) {
            // 1a. When hovered (`hover_progress > 0.0`), ONE single unified dark obsidian frame
            //     body (`fill alpha = 0.94 * p`, ZERO dark border at idle `p == 0.0`!) smoothly
            //     blooms outward (+6pt sides/bottom) & upward (+36pt top) behind `screen_rect`
            //     with fading macOS traffic lights strictly in `y < 36.0`.
            if chrome_alpha > 0.001
                && chrome.layout.shell_rect.w > 1.0
                && chrome.layout.shell_rect.h > 1.0
            {
                draws.push((
                    build_hover_frame_body_uniform(
                        logical_w,
                        logical_h,
                        chrome,
                        self.surface_is_srgb,
                    ),
                    TexKind::Dummy,
                ));
                if let Some(nav_uniform) = build_top_nav_buttons_uniform(
                    logical_w,
                    logical_h,
                    chrome,
                    self.surface_is_srgb,
                ) {
                    draws.push((nav_uniform, TexKind::Dummy));
                }
            }

            // 1b. Stationary 100% unobstructed live video screen clipped to hardware-exact 4-corner
            //     `screen_radii` (`x = 6, y = 36, w = window_w - 12, h = window_h - 42`; NEVER
            //     moves a single pixel, NEVER draws an inner border of its own, and NEVER clips
            //     square-corner status-bar icons!).
            let screen_tex = if self.video_texture.is_some() {
                TexKind::Video
            } else {
                TexKind::Dummy
            };
            draws.push((
                build_screen_quad_uniform(logical_w, logical_h, tile_layout, chrome.scale_factor),
                screen_tex,
            ));

            // 1c. THE ONE AND ONLY continuous 1.0pt hairline carrying the current ownership/status
            //     color (white Idle, green Human, blue AI, amber Reconnecting) ALWAYS tracing the
            //     exact outer edge of the unified bloom frame across ALL `p in [0.0..=1.0]`:
            //     - At idle (`p == 0.0`): hugs `screen_rect` tightly with exact `screen_radii`!
            //     - On hover (`p: 0.0 -> 1.0`): that exact same single hairline expands seamlessly
            //       outward with the dark border — ZERO inner second border ever!
            if chrome.layout.bezel_rect.w > 1.0 && chrome.layout.bezel_rect.h > 1.0 {
                draws.push((
                    build_hover_frame_hairline_uniform(
                        logical_w,
                        logical_h,
                        chrome,
                        &tile.owner,
                        tile.reconnecting,
                        self.surface_is_srgb,
                    ),
                    TexKind::Dummy,
                ));
            }

            // Native Retina analytical SDF touch-point circle composited strictly inside THIS
            // phone's rounded video viewport (ZERO draw call when cursor is outside/in chrome).
            if let Some(cursor) = sdf_cursor {
                draws.push((
                    build_sdf_cursor_uniform(
                        logical_w,
                        logical_h,
                        tile_layout,
                        cursor,
                        self.surface_is_srgb,
                    ),
                    TexKind::Dummy,
                ));
            }

            // Sleek on-demand translucent rounded-glass bottom approval pill ONLY when THIS phone
            // has an active unexpired pending high-risk approval (ZERO chrome when None!).
            if should_render_approval_pill(tile, now) {
                let pill_r = tile_layout.approval_pill_rect.h * 0.5;
                draws.push((
                    QuadUniform {
                        rect: rect_arr(tile_layout.approval_pill_rect),
                        viewport: [logical_w, logical_h, pill_r, 1.0],
                        fill_color: self.color(18, 20, 26, 0.90),
                        border_color: self.color(245, 158, 11, 1.0),
                        params: [4.0, srgb_flag, 1.0, 0.0],
                        extra: [0.0; 4],
                        corner_radii: [pill_r; 4],
                    },
                    TexKind::Dummy,
                ));
            } else if should_render_input_error_pill(tile, now)
                && let Some(err) = tile.last_input_error.as_ref()
            {
                // Frosted dark obsidian transient error toast pill with subtle red `!` badge and
                // crisp Retina-sharp text (4s TTL, smooth fade-in/fade-out, cached GPU texture).
                let fade_alpha = input_error_fade_alpha(err, now);
                if fade_alpha > 0.001 {
                    let display_text = format_input_error_notice(err);
                    let max_text_w = input_error_pill_max_text_width(tile_layout);
                    let max_text_w_q = max_text_w.floor().max(16.0) as u32;
                    let sf_q = (chrome.scale_factor.clamp(1.0, 4.0) * 100.0).round() as u32;

                    let needs_rasterize = match &self.toast_text_texture {
                        Some(entry) => {
                            entry.text != display_text
                                || entry.max_text_w_q != max_text_w_q
                                || entry.scale_factor_q != sf_q
                        }
                        None => true,
                    };
                    if needs_rasterize {
                        self.toast_text_texture =
                            rasterize_toast_text(&display_text, max_text_w, chrome.scale_factor)
                                .map(|img| {
                                    let (tex, bg) = create_toast_text_texture(
                                        &ctx.device,
                                        &ctx.queue,
                                        &ctx.tex_bgl,
                                        &ctx.sampler,
                                        &img,
                                    );
                                    ToastTextTextureEntry {
                                        text: display_text,
                                        max_text_w_q,
                                        scale_factor_q: sf_q,
                                        logical_width: img.logical_width,
                                        logical_height: img.logical_height,
                                        _texture: tex,
                                        bind_group: bg,
                                    }
                                });
                    }

                    let text_dims = self
                        .toast_text_texture
                        .as_ref()
                        .map(|e| (e.logical_width, e.logical_height));
                    let tex_kind = if text_dims.is_some() {
                        TexKind::ToastText
                    } else {
                        TexKind::Dummy
                    };
                    draws.push((
                        build_input_error_pill_uniform(
                            logical_w,
                            logical_h,
                            tile_layout,
                            chrome.scale_factor,
                            self.surface_is_srgb,
                            fade_alpha,
                            text_dims,
                        ),
                        tex_kind,
                    ));
                }
            }
        } else {
            // 2. Minimalist 0-device waiting placeholder using the exact same single unified
            //    upward-extending phone bezel + rock-solid centered status dot.
            let placeholder_rect = chrome.layout.bezel_rect;
            if placeholder_rect.w > 1.0 && placeholder_rect.h > 1.0 {
                draws.push((
                    build_unified_bezel_uniform(
                        logical_w,
                        logical_h,
                        chrome,
                        self.color(16, 17, 21, 1.0),
                        self.color(120, 124, 134, 0.36),
                        1.0,
                        self.surface_is_srgb,
                    ),
                    TexKind::Dummy,
                ));
            }

            let dot_sz = 8.0f32;
            let dot_r = dot_sz * 0.5;
            let dot_col = if daemon_connected {
                self.color(16, 185, 129, 0.85)
            } else {
                self.color(245, 158, 11, 0.85)
            };
            draws.push((
                QuadUniform {
                    rect: [
                        placeholder_rect.x + (placeholder_rect.w - dot_sz) * 0.5,
                        placeholder_rect.y + (placeholder_rect.h - dot_sz) * 0.5,
                        dot_sz,
                        dot_sz,
                    ],
                    viewport: [logical_w, logical_h, dot_r, 0.0],
                    fill_color: dot_col,
                    border_color: dot_col,
                    params: [0.0, 0.0, 1.0, 0.0],
                    extra: [chrome.scale_factor.max(1.0), 0.0, 0.0, 0.0],
                    corner_radii: [dot_r; 4],
                },
                TexKind::Dummy,
            ));
        }

        draws.truncate(MAX_QUADS_PER_WINDOW);
        let mut staging = [0u8; MAX_QUADS_PER_WINDOW * UNIFORM_STRIDE];
        let staging_len = draws.len() * UNIFORM_STRIDE;
        for (i, (u, _)) in draws.iter().enumerate() {
            let bytes = bytemuck::bytes_of(u);
            staging[i * UNIFORM_STRIDE..i * UNIFORM_STRIDE + bytes.len()].copy_from_slice(bytes);
        }
        ctx.queue
            .write_buffer(&self.uniform_buf, 0, &staging[..staging_len]);

        let output = self.surface.get_current_texture()?;
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mgo-window-frame-encoder"),
            });

        let pipeline = ctx
            .pipelines
            .get(&self.config.format)
            .expect("pipeline cached for configured surface format");

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mgo-window-render-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);

            for (i, (_, tex_kind)) in draws.iter().enumerate() {
                let offset = (i * UNIFORM_STRIDE) as u32;
                pass.set_bind_group(0, &self.uniform_bg, &[offset]);
                let bg = match tex_kind {
                    TexKind::Dummy => &ctx.dummy_tex_bg,
                    TexKind::Video => self
                        .video_texture
                        .as_ref()
                        .map(|e| &e.bind_group)
                        .unwrap_or(&ctx.dummy_tex_bg),
                    TexKind::ToastText => self
                        .toast_text_texture
                        .as_ref()
                        .map(|e| &e.bind_group)
                        .unwrap_or(&ctx.dummy_tex_bg),
                };
                pass.set_bind_group(1, bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        ctx.queue.submit(Some(encoder.finish()));
        output.present();
        Ok(())
    }
}

/// Returns `true` ONLY when `tile` holds an active (unexpired) pending high-risk approval.
/// Guarantees zero extra visual chrome in idle state (`pending_approval == None`) or after TTL expiry.
pub fn should_render_approval_pill(tile: &TileSnapshot, now: u64) -> bool {
    tile.pending_approval
        .as_ref()
        .is_some_and(|p| is_pending_approval_active(p, now))
}

/// Returns `true` ONLY when `tile` has an active (unexpired) daemon `input_error` notice and no
/// higher-priority pending approval pill is currently visible.
pub fn should_render_input_error_pill(tile: &TileSnapshot, now: u64) -> bool {
    !should_render_approval_pill(tile, now)
        && tile
            .last_input_error
            .as_ref()
            .is_some_and(|e| is_input_error_active(e, now))
}

/// Maps a decoded video frame's [`FramePixelFormat`] directly to its native hardware `wgpu`
/// texture format (`Bgra8UnormSrgb` for VideoToolbox 32BGRA -> zero CPU swizzle!).
pub fn wgpu_texture_format_for_frame(pixel_format: FramePixelFormat) -> wgpu::TextureFormat {
    match pixel_format {
        FramePixelFormat::Rgba8 => wgpu::TextureFormat::Rgba8UnormSrgb,
        FramePixelFormat::Bgra8 => wgpu::TextureFormat::Bgra8UnormSrgb,
    }
}

/// Computes smooth ease-out fade-in / ease-in-out fade-out opacity in `[0.0..=1.0]` for an
/// active [`InputErrorNotice`].
pub fn input_error_fade_alpha(err: &InputErrorNotice, now: u64) -> f32 {
    if now >= err.expires_at_ms {
        return 0.0;
    }
    let elapsed = now.saturating_sub(err.received_at_ms);
    let remaining = err.expires_at_ms.saturating_sub(now);
    let fade_in = if elapsed < INPUT_ERROR_FADE_IN_MS {
        let t = (elapsed as f32 / INPUT_ERROR_FADE_IN_MS as f32).clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    } else {
        1.0
    };
    let fade_out = if remaining < INPUT_ERROR_FADE_OUT_MS {
        let t = (remaining as f32 / INPUT_ERROR_FADE_OUT_MS as f32).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    } else {
        1.0
    };
    (fade_in * fade_out).clamp(0.0, 1.0)
}

fn input_error_pill_metrics(tile_layout: &TileLayout) -> (f32, f32, f32, f32) {
    let sr = tile_layout.screen_rect;
    let pill_h = ERROR_PILL_HEIGHT_PT.min((sr.h * 0.10).max(24.0));
    let badge_r = ERROR_PILL_BADGE_MAX_R_PT.min(pill_h * 0.5 * 0.54);
    let text_x_local = ERROR_PILL_LEFT_PAD_PT + badge_r * 2.0 + ERROR_PILL_BADGE_TEXT_GAP_PT;
    let max_pill_w = (sr.w - 20.0).max(84.0);
    (pill_h, badge_r, text_x_local, max_pill_w)
}

fn input_error_pill_max_text_width(tile_layout: &TileLayout) -> f32 {
    let (_pill_h, _badge_r, text_x_local, max_pill_w) = input_error_pill_metrics(tile_layout);
    (max_pill_w - text_x_local - ERROR_PILL_RIGHT_PAD_PT).max(24.0)
}

fn snap_to_physical_pixel(v: f32, scale_factor: f32) -> f32 {
    let sf = scale_factor.max(1.0);
    (v * sf).round() / sf
}

fn build_input_error_pill_uniform(
    logical_w: f32,
    logical_h: f32,
    tile_layout: &TileLayout,
    scale_factor: f32,
    surface_is_srgb: bool,
    fade_alpha: f32,
    text_dims: Option<(f32, f32)>,
) -> QuadUniform {
    let sr = tile_layout.screen_rect;
    let sf = scale_factor.max(1.0);
    let (pill_h, _badge_r, raw_text_x_local, max_pill_w) = input_error_pill_metrics(tile_layout);
    let max_text_w = (max_pill_w - raw_text_x_local - ERROR_PILL_RIGHT_PAD_PT).max(24.0);

    let (text_w, text_h) = text_dims
        .map(|(w, h)| (w.min(max_text_w).max(0.0), h.min(pill_h - 4.0).max(0.0)))
        .unwrap_or((0.0, 0.0));
    let desired_pill_w = if text_w > 0.5 {
        raw_text_x_local + text_w + ERROR_PILL_RIGHT_PAD_PT
    } else {
        (sr.w * 0.42).clamp(96.0, 148.0)
    };
    let pill_w = desired_pill_w.min(max_pill_w).max(64.0);
    let pill_x = snap_to_physical_pixel(sr.x + (sr.w - pill_w) * 0.5, sf).max(sr.x + 4.0);
    let pill_y = snap_to_physical_pixel((sr.bottom() - pill_h - 16.0).max(sr.y + 8.0), sf);
    let pill_r = pill_h * 0.5;
    let text_x_local = snap_to_physical_pixel(raw_text_x_local, sf);
    let text_y_local = snap_to_physical_pixel(((pill_h - text_h) * 0.5).max(0.0), sf);
    let srgb_flag = if surface_is_srgb { 1.0 } else { 0.0 };

    QuadUniform {
        rect: [pill_x, pill_y, pill_w, pill_h],
        viewport: [logical_w, logical_h, pill_r, sf],
        fill_color: srgb_rgba_for_surface([22, 22, 26], 0.90, surface_is_srgb),
        border_color: srgb_rgba_for_surface([239, 83, 80], 0.92, surface_is_srgb),
        params: [8.0, srgb_flag, fade_alpha.clamp(0.0, 1.0), 0.0],
        extra: [text_x_local, text_y_local, text_w, text_h],
        corner_radii: [pill_r; 4],
    }
}

/// Resolves THE ONE AND ONLY 1.0pt continuous hairline RGBA color and logical stroke width
/// traced around the single unified bloom-on-hover frame (`unified_bezel_at(p)`) across ALL
/// `hover_progress in [0.0..=1.0]`:
/// - Reconnecting: `rgba(245, 176, 65, 0.62)` (amber)
/// - AI-controlled (`ControlOwner::Ai`): `rgba(96, 184, 244, 0.58)` (AI blue)
/// - Human-focused (`ControlOwner::Human`): `rgba(52, 199, 138, 0.58)` (Human green)
/// - Idle (`ControlOwner::Idle`): whisper-subtle translucent white glass rim interpolating
///   smoothly from `rgba(255, 255, 255, 0.075)` at rest (`p == 0.0`) to `rgba(255, 255, 255, 0.10)`
///   when hover-expanded (`p == 1.0`).
///
/// At idle (`p == 0.0`) this single hairline hugs `screen_rect` tightly with exact hardware
/// `screen_radii`; on hover (`p: 0.0 -> 1.0`) the exact same hairline expands smoothly outward
/// along the dark frame perimeter while `screen_rect` NEVER draws an inner border of its own.
pub fn resolve_bezel_rim_style(
    owner: &ControlOwner,
    reconnecting: bool,
    surface_is_srgb: bool,
) -> ([f32; 4], f32) {
    resolve_bezel_rim_style_at_progress(owner, reconnecting, 0.0, surface_is_srgb)
}

/// Progress-aware variant of [`resolve_bezel_rim_style`] that interpolates the Idle white glass
/// hairline smoothly from [`HOVER_FRAME_BORDER_ALPHA`] (`0.075`) at rest to
/// [`HOVER_FRAME_EXPANDED_BORDER_ALPHA`] (`0.10`) when hover-expanded while keeping active
/// ownership status colors (Human / AI / Reconnecting) crisp and constant.
pub fn resolve_bezel_rim_style_at_progress(
    owner: &ControlOwner,
    reconnecting: bool,
    hover_progress: f32,
    surface_is_srgb: bool,
) -> ([f32; 4], f32) {
    let color = |r: u8, g: u8, b: u8, a: f32| -> [f32; 4] {
        srgb_rgba_for_surface([r, g, b], a, surface_is_srgb)
    };

    if reconnecting {
        return (color(245, 176, 65, 0.62), HOVER_FRAME_BORDER_WIDTH);
    }

    match owner {
        ControlOwner::Idle => {
            let p = hover_progress.clamp(0.0, 1.0);
            let alpha = HOVER_FRAME_BORDER_ALPHA
                + (HOVER_FRAME_EXPANDED_BORDER_ALPHA - HOVER_FRAME_BORDER_ALPHA) * p;
            (color(255, 255, 255, alpha), HOVER_FRAME_BORDER_WIDTH)
        }
        ControlOwner::Ai { .. } => (color(96, 184, 244, 0.58), HOVER_FRAME_BORDER_WIDTH),
        ControlOwner::Human { .. } => (color(52, 199, 138, 0.58), HOVER_FRAME_BORDER_WIDTH),
    }
}

/// Selects a transparent-capable composite alpha mode (`PreMultiplied` or `PostMultiplied`)
/// whenever supported by the GPU surface so pixels outside the rounded phone bezel composite
/// with true `alpha = 0` against the host desktop.
pub fn select_transparent_alpha_mode(
    modes: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
    if modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else if modes.contains(&wgpu::CompositeAlphaMode::PostMultiplied) {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else if modes.contains(&wgpu::CompositeAlphaMode::Auto) {
        wgpu::CompositeAlphaMode::Auto
    } else {
        modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Opaque)
    }
}

fn srgb_rgba_for_surface(rgb: [u8; 3], a: f32, surface_is_srgb: bool) -> [f32; 4] {
    if surface_is_srgb {
        [
            srgb_u8_to_linear(rgb[0]),
            srgb_u8_to_linear(rgb[1]),
            srgb_u8_to_linear(rgb[2]),
            a,
        ]
    } else {
        [
            rgb[0] as f32 / 255.0,
            rgb[1] as f32 / 255.0,
            rgb[2] as f32 / 255.0,
            a,
        ]
    }
}

fn build_top_hover_hit_floor_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
) -> QuadUniform {
    let c = chrome.layout;
    let top_r = c.top_corner_radius();
    QuadUniform {
        rect: rect_arr(c.header_rect),
        viewport: [logical_w, logical_h, top_r, chrome.scale_factor.max(1.0)],
        fill_color: [0.0; 4],
        border_color: [0.0; 4],
        params: [6.0, 0.0, IDLE_TOP_TRIGGER_ALPHA, 0.0],
        extra: [0.0; 4],
        // Match the extended cap's crisp top corners; square bottom flush with bezel_rect.y.
        corner_radii: [top_r, 0.0, top_r, 0.0],
    }
}

/// Builds the canonical Mode 3 single bloom-on-hover dark obsidian frame uniform for a live phone
/// window with ONE continuous 1.0pt state-colored hairline across ALL `p in [0.0..=1.0]`:
/// - `progress == 0.0`: `fill_color.a == 0.0` (ZERO black border!), `border_color` carries the
///   exact current ownership/status color (white Idle `0.16`, green Human `0.58`, blue AI `0.58`,
///   amber Reconnecting `0.62`), `rect == screen_rect`, `corner_radii == screen_radii`!
/// - `progress == 1.0`: `fill_color.a == 0.94`, `border_color` is THE EXACT SAME state-colored
///   hairline expanded outward, `rect == (0, 0, window_w, window_h)`, `top_r == 12.0`,
///   `bottom_r == screen_bottom_r + 6.0`.
fn build_hover_frame_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    owner: &ControlOwner,
    reconnecting: bool,
    surface_is_srgb: bool,
) -> QuadUniform {
    let progress = chrome.alpha.clamp(0.0, 1.0);
    let fill = srgb_rgba_for_surface(
        [22, 23, 28],
        HOVER_FRAME_FILL_ALPHA * progress,
        surface_is_srgb,
    );
    let (border, border_w) =
        resolve_bezel_rim_style_at_progress(owner, reconnecting, progress, surface_is_srgb);
    build_unified_bezel_uniform(
        logical_w,
        logical_h,
        chrome,
        fill,
        border,
        border_w,
        surface_is_srgb,
    )
}

/// Body-only pass of the single bloom-on-hover frame drawn behind `screen_rect` when `p > 0.0`
/// (with `border_color.a == 0.0` and `border_width == 0.0` so the single continuous state-colored
/// hairline is rendered cleanly once on top by [`build_hover_frame_hairline_uniform`]).
fn build_hover_frame_body_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    surface_is_srgb: bool,
) -> QuadUniform {
    let mut u = build_hover_frame_uniform(
        logical_w,
        logical_h,
        chrome,
        &ControlOwner::Idle,
        false,
        surface_is_srgb,
    );
    u.border_color = [0.0; 4];
    u.viewport[2] = 0.0;
    u
}

/// THE ONE AND ONLY continuous 1.0pt hairline carrying the current ownership/status color
/// (white Idle, green Human, blue AI, amber Reconnecting) tracing the exact outer edge of
/// `unified_bezel_at(p)` at ALL `p in [0.0..=1.0]` (`fill_color.a == 0.0`, zero traffic-light
/// overdraw). Drawn after the borderless video screen so at `p == 0.0` the hairline tightly hugs
/// `screen_rect` without being occluded and expands seamlessly outward with the dark bloom frame.
fn build_hover_frame_hairline_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    owner: &ControlOwner,
    reconnecting: bool,
    surface_is_srgb: bool,
) -> QuadUniform {
    let mut u = build_hover_frame_uniform(
        logical_w,
        logical_h,
        chrome,
        owner,
        reconnecting,
        surface_is_srgb,
    );
    u.fill_color = [0.0; 4];
    // Suppress duplicate traffic-light draw in the hairline pass (body pass draws traffic lights).
    u.params[2] = 0.0;
    u.params[3] = 0.0;
    u.extra[0] = 0.0;
    u
}

/// Stationary live phone video screen quad (Mode 1). ALWAYS emits `border_color = [0.0; 4]` and
/// `border_w = 0.0` so `screen_rect` NEVER draws an inner border of its own — ownership/status
/// color is carried exclusively by the single continuous hairline in
/// [`build_hover_frame_hairline_uniform`].
fn build_screen_quad_uniform(
    logical_w: f32,
    logical_h: f32,
    tile_layout: &TileLayout,
    scale_factor: f32,
) -> QuadUniform {
    QuadUniform {
        rect: rect_arr(tile_layout.screen_rect),
        viewport: [
            logical_w,
            logical_h,
            tile_layout.screen_radii.max_radius(),
            0.0,
        ],
        fill_color: [0.0, 0.0, 0.0, 1.0],
        border_color: [0.0; 4],
        params: [1.0, 0.0, 1.0, 0.0],
        extra: [scale_factor.max(1.0), 0.0, 0.0, 0.0],
        corner_radii: tile_layout.screen_radii.to_wgsl_vec4(),
    }
}

fn build_unified_bezel_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    fill_color: [f32; 4],
    border_color: [f32; 4],
    border_width: f32,
    surface_is_srgb: bool,
) -> QuadUniform {
    let c = chrome.layout;
    let progress = chrome.alpha.clamp(0.0, 1.0);
    let unified = c.unified_bezel_at(progress);
    let srgb_flag = if surface_is_srgb { 1.0 } else { 0.0 };
    let tl_flags = (if chrome.hovering_traffic_lights {
        1.0
    } else {
        0.0
    }) + (if chrome.pinned { 2.0 } else { 0.0 });
    let close_cx_local = c.close_button.cx - unified.rect.x;
    let close_cy_local = c.close_button.cy - unified.rect.y;
    QuadUniform {
        rect: rect_arr(unified.rect),
        viewport: [
            logical_w,
            logical_h,
            border_width.max(0.0),
            chrome.scale_factor.max(1.0),
        ],
        fill_color,
        border_color,
        params: [3.0, srgb_flag, progress, tl_flags],
        extra: [
            unified.extended_cap_h,
            close_cx_local,
            close_cy_local,
            TRAFFIC_LIGHT_SPACING,
        ],
        corner_radii: unified.radii.to_wgsl_vec4(),
    }
}

/// Builds the Mode 7 Retina analytical SDF uniform for the 3 top-right navigation buttons
/// (`Back`, `Home`, `AppSwitch`) strictly inside the revealed 36pt top hover header cap.
fn build_top_nav_buttons_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    surface_is_srgb: bool,
) -> Option<QuadUniform> {
    let c = chrome.layout;
    let progress = chrome.alpha.clamp(0.0, 1.0);
    if progress <= 0.001 || c.app_switch_button.w <= 0.0 || c.app_switch_button.h <= 0.0 {
        return None;
    }
    let unified = c.unified_bezel_at(progress);
    if unified.extended_cap_h <= 0.5 || unified.rect.w <= 1.0 {
        return None;
    }
    let srgb_flag = if surface_is_srgb { 1.0 } else { 0.0 };
    let hovered_idx = chrome
        .hovered_nav_button
        .map(TopNavButton::wgsl_index)
        .unwrap_or(0.0);
    let pressed_idx = chrome
        .pressed_nav_button
        .map(TopNavButton::wgsl_index)
        .unwrap_or(0.0);

    let back_cx_local = (c.back_button.x + c.back_button.w * 0.5) - unified.rect.x;
    let home_cx_local = (c.home_button.x + c.home_button.w * 0.5) - unified.rect.x;
    let app_cx_local = (c.app_switch_button.x + c.app_switch_button.w * 0.5) - unified.rect.x;
    let nav_cy_local = (c.app_switch_button.y + c.app_switch_button.h * 0.5) - unified.rect.y;

    Some(QuadUniform {
        rect: [
            unified.rect.x,
            unified.rect.y,
            unified.rect.w,
            unified.extended_cap_h,
        ],
        viewport: [logical_w, logical_h, 0.0, chrome.scale_factor.max(1.0)],
        fill_color: [
            c.app_switch_button.w,
            c.app_switch_button.h,
            pressed_idx,
            0.0,
        ],
        border_color: [0.0; 4],
        params: [7.0, srgb_flag, progress, hovered_idx],
        extra: [back_cx_local, home_cx_local, app_cx_local, nav_cy_local],
        corner_radii: [unified.radii.top_right, 0.0, unified.radii.top_left, 0.0],
    })
}

fn build_sdf_cursor_uniform(
    logical_w: f32,
    logical_h: f32,
    layout: &TileLayout,
    cursor: SdfTouchCursor,
    surface_is_srgb: bool,
) -> QuadUniform {
    QuadUniform {
        rect: rect_arr(layout.screen_rect),
        viewport: [
            logical_w,
            logical_h,
            layout.screen_radii.max_radius(),
            cursor.scale_factor,
        ],
        fill_color: srgb_rgba_for_surface(cursor.fill_srgb.0, cursor.fill_srgb.1, surface_is_srgb),
        border_color: srgb_rgba_for_surface(cursor.rim_srgb.0, cursor.rim_srgb.1, surface_is_srgb),
        params: [
            5.0,
            cursor.center_px[0],
            cursor.center_px[1],
            cursor.radius_px,
        ],
        extra: [
            cursor.rim_width_px,
            cursor.shadow_feather_px,
            cursor.shadow_max_alpha,
            1.0,
        ],
        corner_radii: layout.screen_radii.to_wgsl_vec4(),
    }
}

fn srgb_u8_to_linear(c: u8) -> f32 {
    let s = c as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn rect_arr(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.w, r.h]
}

#[allow(clippy::too_many_arguments)]
fn create_video_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    pixel_format: FramePixelFormat,
    pixels: &[u8],
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mgo-video-tex"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_texture_format_for_frame(pixel_format),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    upload_rgba(queue, &texture, width, height, pixels);
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mgo-rgba-bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

fn create_toast_text_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    img: &RasterizedToastText,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let width = img.width_px.max(1);
    let height = img.height_px.max(1);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mgo-toast-text-tex"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    upload_rgba(queue, &texture, width, height, &img.rgba);
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mgo-toast-text-bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

fn upload_rgba(queue: &wgpu::Queue, texture: &wgpu::Texture, width: u32, height: u32, rgba: &[u8]) {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() < expected {
        return;
    }
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba[..expected],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{
        HOVER_FRAME_BORDER_ALPHA, HOVER_FRAME_BORDER_WIDTH, HOVER_FRAME_EXPANDED_BORDER_ALPHA,
        HOVER_FRAME_FILL_ALPHA, IDLE_TOP_TRIGGER_ALPHA, INPUT_ERROR_FADE_IN_MS,
        INPUT_ERROR_FADE_OUT_MS, OuterChromeRenderState, QUAD_WGSL, QuadUniform, UNIFORM_STRIDE,
        build_hover_frame_body_uniform, build_hover_frame_hairline_uniform,
        build_hover_frame_uniform, build_input_error_pill_uniform, build_screen_quad_uniform,
        build_sdf_cursor_uniform, build_top_hover_hit_floor_uniform, build_top_nav_buttons_uniform,
        input_error_fade_alpha, resolve_bezel_rim_style, resolve_bezel_rim_style_at_progress,
        select_transparent_alpha_mode, should_render_approval_pill, should_render_input_error_pill,
        wgpu_texture_format_for_frame,
    };
    use crate::client::{InputErrorNotice, TileSnapshot};
    use crate::cursor::{SdfTouchCursor, TouchCursorStyle};
    use crate::decoder::FramePixelFormat;
    use crate::layout::{
        BEZEL_PAD, FRAME_PAD, OUTER_HEADER_HEIGHT, OUTER_SHELL_MARGIN, OUTER_SHELL_TOP_RADIUS,
        TRAFFIC_LIGHT_SPACING, TileSpec, TopNavButton, compute_ideal_window_size,
        compute_window_layout,
    };
    use mgo_core::{
        ConnectionState, ControlOwner, DeviceCapabilities, DeviceDescriptor, LatencyStats,
        PendingApproval, Platform, TargetKind,
    };
    use uuid::Uuid;

    fn sample_tile(pending_approval: Option<PendingApproval>) -> TileSnapshot {
        TileSnapshot {
            descriptor: DeviceDescriptor {
                id: "ios:test".to_string(),
                name: "iPhone".to_string(),
                platform: Platform::Ios,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: true,
                width: 1170,
                height: 2532,
                node_id: "node-test".to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities::default(),
                detail: None,
                display_corner_radii_px: Some([142.0; 4]),
            },
            session_id: Some(Uuid::new_v4()),
            owner: ControlOwner::Idle,
            fence_epoch: 1,
            reconnecting: false,
            latest_frame: None,
            frame_generation: 0,
            frames_decoded: 0,
            last_backend: None,
            latency: LatencyStats::default(),
            telemetry: crate::telemetry::DecodeTelemetrySnapshot::default(),
            pending_approval,
            last_input_error: None,
        }
    }

    #[test]
    fn approval_pill_renders_only_for_active_unexpired_pending_approval() {
        let now = 1_000_000u64;
        assert!(!should_render_approval_pill(&sample_tile(None), now));

        let active = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "ios:test".to_string(),
            app_id: Some("com.example.wallet".to_string()),
            action_kind: "text".to_string(),
            payload_digest: "0".repeat(64),
            created_at_ms: now - 5_000,
            expires_at_ms: now + 55_000,
        };
        assert!(should_render_approval_pill(&sample_tile(Some(active)), now));

        let expired = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "ios:test".to_string(),
            app_id: None,
            action_kind: "tap".to_string(),
            payload_digest: "1".repeat(64),
            created_at_ms: now - 60_000,
            expires_at_ms: now,
        };
        assert!(!should_render_approval_pill(
            &sample_tile(Some(expired)),
            now
        ));
    }

    #[test]
    fn prefers_transparent_composite_alpha_modes() {
        assert_eq!(
            select_transparent_alpha_mode(&[
                wgpu::CompositeAlphaMode::Opaque,
                wgpu::CompositeAlphaMode::PostMultiplied,
            ]),
            wgpu::CompositeAlphaMode::PostMultiplied
        );
        assert_eq!(
            select_transparent_alpha_mode(&[
                wgpu::CompositeAlphaMode::Opaque,
                wgpu::CompositeAlphaMode::PreMultiplied,
                wgpu::CompositeAlphaMode::PostMultiplied,
            ]),
            wgpu::CompositeAlphaMode::PreMultiplied
        );
        assert_eq!(
            select_transparent_alpha_mode(&[wgpu::CompositeAlphaMode::Opaque]),
            wgpu::CompositeAlphaMode::Opaque
        );
    }

    #[test]
    fn bezel_rim_style_distinguishes_idle_ai_human_and_reconnecting() {
        let idle = resolve_bezel_rim_style(&ControlOwner::Idle, false, false);
        let ai_owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: "agent".to_string(),
            acquired_at_ms: 1,
        };
        let human_owner = ControlOwner::Human {
            reason: "tap".to_string(),
            since_ms: 2,
        };
        let ai = resolve_bezel_rim_style(&ai_owner, false, false);
        let human = resolve_bezel_rim_style(&human_owner, false, false);
        let reconnecting_idle = resolve_bezel_rim_style(&ControlOwner::Idle, true, false);
        let reconnecting_human = resolve_bezel_rim_style(&human_owner, true, false);
        let reconnecting_ai = resolve_bezel_rim_style(&ai_owner, true, false);

        assert_eq!(idle.1, HOVER_FRAME_BORDER_WIDTH);
        assert_eq!(ai.1, HOVER_FRAME_BORDER_WIDTH);
        assert_eq!(human.1, HOVER_FRAME_BORDER_WIDTH);
        assert_eq!(reconnecting_idle.1, HOVER_FRAME_BORDER_WIDTH);

        // Idle: ultra-subtle translucent white glass hairline rgba(255, 255, 255, 0.075)
        assert!((idle.0[0] - 1.0).abs() < 1e-5);
        assert!((idle.0[1] - 1.0).abs() < 1e-5);
        assert!((idle.0[2] - 1.0).abs() < 1e-5);
        assert!((idle.0[3] - HOVER_FRAME_BORDER_ALPHA).abs() < 1e-5);
        assert!((idle.0[3] - 0.075).abs() < 1e-6);
        assert!(idle.0[3] <= 0.08);

        // Idle hover-expanded gently interpolates to rgba(255, 255, 255, 0.10)
        let idle_hovered =
            resolve_bezel_rim_style_at_progress(&ControlOwner::Idle, false, 1.0, false);
        assert!((idle_hovered.0[3] - HOVER_FRAME_EXPANDED_BORDER_ALPHA).abs() < 1e-5);
        assert!((idle_hovered.0[3] - 0.10).abs() < 1e-6);

        // AI: blue rgba(96, 184, 244, 0.58)
        assert!((ai.0[0] - 96.0 / 255.0).abs() < 1e-5);
        assert!((ai.0[1] - 184.0 / 255.0).abs() < 1e-5);
        assert!((ai.0[2] - 244.0 / 255.0).abs() < 1e-5);
        assert!((ai.0[3] - 0.58).abs() < 1e-5);

        // Human: green rgba(52, 199, 138, 0.58)
        assert!((human.0[0] - 52.0 / 255.0).abs() < 1e-5);
        assert!((human.0[1] - 199.0 / 255.0).abs() < 1e-5);
        assert!((human.0[2] - 138.0 / 255.0).abs() < 1e-5);
        assert!((human.0[3] - 0.58).abs() < 1e-5);

        // Reconnecting overrides owner: amber rgba(245, 176, 65, 0.62)
        assert!((reconnecting_idle.0[0] - 245.0 / 255.0).abs() < 1e-5);
        assert!((reconnecting_idle.0[1] - 176.0 / 255.0).abs() < 1e-5);
        assert!((reconnecting_idle.0[2] - 65.0 / 255.0).abs() < 1e-5);
        assert!((reconnecting_idle.0[3] - 0.62).abs() < 1e-5);
        assert_eq!(reconnecting_idle, reconnecting_human);
        assert_eq!(reconnecting_idle, reconnecting_ai);

        assert_ne!(idle.0, ai.0);
        assert_ne!(ai.0, human.0);
        assert_ne!(human.0, reconnecting_idle.0);
    }

    #[test]
    fn wgsl_shader_parses_and_validates_with_naga() {
        assert!(
            std::mem::size_of::<QuadUniform>() <= UNIFORM_STRIDE,
            "QuadUniform ({} bytes) must fit inside UNIFORM_STRIDE ({UNIFORM_STRIDE})",
            std::mem::size_of::<QuadUniform>()
        );
        assert_eq!(std::mem::size_of::<QuadUniform>(), 112);

        let module = wgpu::naga::front::wgsl::parse_str(QUAD_WGSL)
            .expect("QUAD_WGSL must parse without WGSL syntax errors");
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        let info = validator
            .validate(&module)
            .expect("QUAD_WGSL must pass full naga semantic validation");

        let fn_names: Vec<&str> = module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert!(
            fn_names.contains(&"sd_rounded_box_4r"),
            "QUAD_WGSL must define sd_rounded_box_4r"
        );

        let entry_names: Vec<&str> = module
            .entry_points
            .iter()
            .map(|ep| ep.name.as_str())
            .collect();
        assert!(
            entry_names.contains(&"vs_main"),
            "missing vs_main entry point"
        );
        assert!(
            entry_names.contains(&"fs_main"),
            "missing fs_main entry point"
        );
        assert!(
            info.get_entry_point(1).may_kill,
            "fs_main should allow discard"
        );
    }

    #[test]
    fn single_hover_frame_has_zero_dark_fill_and_continuous_white_hairline_from_idle_to_hover() {
        assert_eq!(BEZEL_PAD, 0.0);
        assert_eq!(FRAME_PAD, 6.0);
        assert_eq!(OUTER_SHELL_MARGIN, 6.0);
        assert!((HOVER_FRAME_BORDER_ALPHA - 0.075).abs() < 1e-6);
        const { assert!(HOVER_FRAME_BORDER_ALPHA <= 0.08) };
        assert!((HOVER_FRAME_EXPANDED_BORDER_ALPHA - 0.10).abs() < 1e-6);
        for (spec, expected_top_range) in [
            (
                TileSpec {
                    device_id: "ios:12pro".to_string(),
                    device_width: 1170,
                    device_height: 2532,
                    platform: Some(Platform::Ios),
                    is_desktop: false,
                    display_corner_radii_px: Some([142.0; 4]),
                },
                37.0_f32..=39.0_f32,
            ),
            (
                TileSpec {
                    device_id: "android:smartisan".to_string(),
                    device_width: 1080,
                    device_height: 2160,
                    platform: Some(Platform::Android),
                    is_desktop: false,
                    display_corner_radii_px: Some([0.0; 4]),
                },
                0.0_f32..=0.0_f32,
            ),
            (
                TileSpec {
                    device_id: "android:pixel".to_string(),
                    device_width: 1080,
                    device_height: 2400,
                    platform: Some(Platform::Android),
                    is_desktop: false,
                    display_corner_radii_px: Some([120.0, 120.0, 96.0, 96.0]),
                },
                30.0_f32..=36.0_f32,
            ),
        ] {
            let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
            let wl = compute_window_layout(vw, vh, Some(&spec));
            let tile = wl.tile.as_ref().expect("phone tile");
            assert!(
                expected_top_range.contains(&tile.screen_radii.top_left),
                "{}: unexpected top_left radius {}",
                spec.device_id,
                tile.screen_radii.top_left
            );
            assert!(!wl.chrome.header_rect.intersects(tile.screen_rect));
            assert!(
                !wl.chrome
                    .traffic_light_cluster_rect
                    .intersects(tile.screen_rect)
            );

            // Stationary live video screen quad: exact (6, 36, vw-12, vh-42), exact 4-corner WGSL radii,
            // ALWAYS borderless (`viewport[3] == 0.0`, `border_color == [0.0; 4]`)!
            let u_screen = build_screen_quad_uniform(vw, vh, tile, 2.0);
            assert_eq!(u_screen.params[0], 1.0);
            assert!((u_screen.rect[0] - FRAME_PAD).abs() < 1e-4);
            assert!((u_screen.rect[1] - OUTER_HEADER_HEIGHT).abs() < 1e-4);
            assert!((u_screen.rect[2] - (vw - FRAME_PAD * 2.0)).abs() < 1e-4);
            assert!((u_screen.rect[3] - (vh - OUTER_HEADER_HEIGHT - FRAME_PAD)).abs() < 1e-4);
            assert_eq!(u_screen.corner_radii, tile.screen_radii.to_wgsl_vec4());
            assert_eq!(u_screen.viewport[3], 0.0);
            assert_eq!(u_screen.border_color, [0.0; 4]);

            // 1. Idle (`progress == 0.0`): ZERO dark border (`fill_color.a == 0.0`), while ONE
            //    continuous subtle translucent white hairline (`rgba(255, 255, 255, 0.16)`) hugs
            //    `screen_rect` tightly with exact 4-corner `screen_radii`!
            let idle_state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 0.0,
                scale_factor: 2.0,
                hovering_traffic_lights: false,
                pinned: false,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };
            let u_idle =
                build_hover_frame_uniform(vw, vh, idle_state, &ControlOwner::Idle, false, false);
            assert_eq!(u_idle.params, [3.0, 0.0, 0.0, 0.0]);
            assert_eq!(u_idle.fill_color[3], 0.0);
            assert!((u_idle.border_color[0] - 1.0).abs() < 1e-5);
            assert!((u_idle.border_color[1] - 1.0).abs() < 1e-5);
            assert!((u_idle.border_color[2] - 1.0).abs() < 1e-5);
            assert!((u_idle.border_color[3] - HOVER_FRAME_BORDER_ALPHA).abs() < 1e-5);
            assert_eq!(u_idle.rect, u_screen.rect);
            assert_eq!(u_idle.extra[0], 0.0);
            assert_eq!(u_idle.corner_radii, tile.screen_radii.to_wgsl_vec4());
            assert_eq!(u_idle.viewport[2], HOVER_FRAME_BORDER_WIDTH);
            assert_eq!(u_idle.viewport[3], 2.0);

            let u_idle_hairline = build_hover_frame_hairline_uniform(
                vw,
                vh,
                idle_state,
                &ControlOwner::Idle,
                false,
                false,
            );
            assert_eq!(u_idle_hairline.fill_color[3], 0.0);
            assert!((u_idle_hairline.border_color[3] - HOVER_FRAME_BORDER_ALPHA).abs() < 1e-5);
            assert_eq!(u_idle_hairline.rect, u_screen.rect);
            assert_eq!(
                u_idle_hairline.corner_radii,
                tile.screen_radii.to_wgsl_vec4()
            );

            // 2. Mid-bloom (`progress == 0.5`): smoothly expands halfway outward (+3pt sides/bottom,
            //    +18pt top), top corners interpolate toward 12pt, bottom corners to screen_bottom + 3pt,
            //    fill alpha = 0.47, and the white glass hairline interpolates smoothly halfway
            //    between 0.075 and 0.10 (0.0875)!
            let mid_state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 0.5,
                scale_factor: 2.0,
                hovering_traffic_lights: false,
                pinned: false,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };
            let u_mid =
                build_hover_frame_uniform(vw, vh, mid_state, &ControlOwner::Idle, false, false);
            assert!((u_mid.fill_color[3] - HOVER_FRAME_FILL_ALPHA * 0.5).abs() < 1e-5);
            let expected_mid_border_a =
                (HOVER_FRAME_BORDER_ALPHA + HOVER_FRAME_EXPANDED_BORDER_ALPHA) * 0.5;
            assert!((u_mid.border_color[3] - expected_mid_border_a).abs() < 1e-5);
            assert!((u_mid.rect[0] - FRAME_PAD * 0.5).abs() < 1e-4);
            assert!((u_mid.rect[1] - OUTER_HEADER_HEIGHT * 0.5).abs() < 1e-4);
            assert!((u_mid.rect[2] - (vw - FRAME_PAD)).abs() < 1e-4);
            assert!(((u_mid.rect[1] + u_mid.rect[3]) - (vh - FRAME_PAD * 0.5)).abs() < 1e-4);
            assert!((u_mid.extra[0] - OUTER_HEADER_HEIGHT * 0.5).abs() < 1e-4);
            let expected_mid_tl = (tile.screen_radii.top_left + OUTER_SHELL_TOP_RADIUS) * 0.5;
            let expected_mid_tr = (tile.screen_radii.top_right + OUTER_SHELL_TOP_RADIUS) * 0.5;
            let expected_mid_bl = tile.screen_radii.bottom_left + FRAME_PAD * 0.5;
            let expected_mid_br = tile.screen_radii.bottom_right + FRAME_PAD * 0.5;
            let [mid_tr, mid_br, mid_tl, mid_bl] = u_mid.corner_radii;
            assert!((mid_tl - expected_mid_tl).abs() < 1e-4);
            assert!((mid_tr - expected_mid_tr).abs() < 1e-4);
            assert!((mid_bl - expected_mid_bl).abs() < 1e-4);
            assert!((mid_br - expected_mid_br).abs() < 1e-4);

            // Body-only pass suppresses border (zero double hairline); hairline pass suppresses fill & traffic lights.
            let u_mid_body = build_hover_frame_body_uniform(vw, vh, mid_state, false);
            assert_eq!(u_mid_body.border_color[3], 0.0);
            assert_eq!(u_mid_body.viewport[2], 0.0);
            assert!((u_mid_body.fill_color[3] - HOVER_FRAME_FILL_ALPHA * 0.5).abs() < 1e-5);

            // 3. Fully bloomed (`progress == 1.0`): ONE single unified frame spanning (0, 0, vw, vh)
            //    with crisp 12.0pt top corners, concentric `screen_bottom + 6.0pt` bottom corners,
            //    fill alpha = 0.94, gentle 1.0pt outer white hairline alpha = 0.10, and traffic lights
            //    centered at (19/39/59, 18) strictly above screen_rect!
            let full_state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 1.0,
                scale_factor: 2.0,
                hovering_traffic_lights: true,
                pinned: false,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };
            let u_full =
                build_hover_frame_uniform(vw, vh, full_state, &ControlOwner::Idle, false, false);
            assert_eq!(u_full.params, [3.0, 0.0, 1.0, 1.0]);
            assert!((u_full.fill_color[3] - HOVER_FRAME_FILL_ALPHA).abs() < 1e-5);
            assert!((u_full.border_color[3] - HOVER_FRAME_EXPANDED_BORDER_ALPHA).abs() < 1e-5);
            assert_eq!(u_full.rect[0], 0.0);
            assert_eq!(u_full.rect[1], 0.0);
            assert!((u_full.rect[2] - vw).abs() < 1e-4);
            assert!((u_full.rect[3] - vh).abs() < 1e-4);
            assert!((u_full.extra[0] - OUTER_HEADER_HEIGHT).abs() < 1e-4);
            assert!((18.0..=20.0).contains(&u_full.extra[1]));
            assert!((u_full.extra[2] - 18.0).abs() < 0.25);
            assert_eq!(u_full.extra[3], TRAFFIC_LIGHT_SPACING);
            let [tr, br, tl, bl] = u_full.corner_radii;
            assert!((tl - OUTER_SHELL_TOP_RADIUS).abs() < 1e-4);
            assert!((tr - OUTER_SHELL_TOP_RADIUS).abs() < 1e-4);
            assert!((bl - (tile.screen_radii.bottom_left + FRAME_PAD)).abs() < 1e-4);
            assert!((br - (tile.screen_radii.bottom_right + FRAME_PAD)).abs() < 1e-4);

            // 4. Invisible top hover hit floor (Mode 6) covers ONLY the top 36pt header strip
            //    (`y in [0.0, 36.0)`); strictly zero RGB and ~1/255 alpha!
            let u_floor = build_top_hover_hit_floor_uniform(vw, vh, idle_state);
            assert_eq!(u_floor.params, [6.0, 0.0, IDLE_TOP_TRIGGER_ALPHA, 0.0]);
            assert_eq!(u_floor.fill_color, [0.0; 4]);
            assert_eq!(u_floor.rect, [0.0, 0.0, vw, OUTER_HEADER_HEIGHT]);
            assert_eq!(
                u_floor.corner_radii,
                [OUTER_SHELL_TOP_RADIUS, 0.0, OUTER_SHELL_TOP_RADIUS, 0.0]
            );
        }
    }

    #[test]
    fn sdf_cursor_uniform_encodes_exact_physical_parameters_and_clips_to_phone_screen() {
        let spec = TileSpec {
            device_id: "android:2".to_string(),
            device_width: 1080,
            device_height: 2400,
            platform: Some(Platform::Android),
            is_desktop: false,
            display_corner_radii_px: Some([96.0, 96.0, 72.0, 72.0]),
        };
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));
        let tile = wl.tile.as_ref().expect("phone tile");
        let lx = tile.screen_rect.x + tile.screen_rect.w * 0.4;
        let ly = tile.screen_rect.y + tile.screen_rect.h * 0.6;

        let hover_2x = SdfTouchCursor::from_logical((lx, ly), 2.0, TouchCursorStyle::Hover);
        let u_hover = build_sdf_cursor_uniform(vw, vh, tile, hover_2x, true);
        assert_eq!(u_hover.params[0], 5.0);
        assert!((u_hover.params[1] - lx * 2.0).abs() < 1e-4);
        assert!((u_hover.params[2] - ly * 2.0).abs() < 1e-4);
        assert!((u_hover.params[3] - 20.0).abs() < 1e-5);
        assert!((u_hover.extra[0] - 2.0).abs() < 1e-5);
        assert!((u_hover.extra[1] - 5.0).abs() < 1e-5);
        assert!((u_hover.extra[2] - 0.24).abs() < 1e-6);
        assert_eq!(u_hover.extra[3], 1.0);
        assert_eq!(
            u_hover.rect,
            [
                tile.screen_rect.x,
                tile.screen_rect.y,
                tile.screen_rect.w,
                tile.screen_rect.h
            ]
        );
        assert_eq!(
            u_hover.viewport,
            [vw, vh, tile.screen_radii.max_radius(), 2.0]
        );
        assert_eq!(u_hover.corner_radii, tile.screen_radii.to_wgsl_vec4());

        let pressed_3x = SdfTouchCursor::from_logical((lx, ly), 3.0, TouchCursorStyle::Pressed);
        let u_pressed = build_sdf_cursor_uniform(vw, vh, tile, pressed_3x, true);
        assert!((u_pressed.params[3] - 24.0).abs() < 1e-5);
        assert!((u_pressed.extra[0] - 3.6).abs() < 1e-5);
        assert!((u_pressed.fill_color[3] - 0.38).abs() < 1e-6);
        assert!((u_pressed.border_color[3] - 0.95).abs() < 1e-6);

        let busy_2x = SdfTouchCursor::from_logical((lx, ly), 2.0, TouchCursorStyle::Busy);
        let u_busy = build_sdf_cursor_uniform(vw, vh, tile, busy_2x, false);
        assert!((u_busy.params[3] - 20.0).abs() < 1e-5);
        assert!((u_busy.border_color[0] - 1.0).abs() < 1e-5);
        assert!((u_busy.border_color[1] - 196.0 / 255.0).abs() < 1e-4);
        assert!((u_busy.border_color[2] - 61.0 / 255.0).abs() < 1e-4);
        assert!((u_busy.border_color[3] - 0.92).abs() < 1e-6);
        assert!((u_busy.fill_color[3] - 0.20).abs() < 1e-6);
    }

    #[test]
    fn pin_toggle_and_top_nav_buttons_uniforms_encode_exact_gpu_state() {
        let spec = TileSpec {
            device_id: "ios:12pro".to_string(),
            device_width: 1170,
            device_height: 2532,
            platform: Some(Platform::Ios),
            is_desktop: false,
            display_corner_radii_px: Some([142.0; 4]),
        };
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));

        // 1. Mode 3 encodes `(hover_tl, pinned)` cleanly in `params[3]` as bit flags (0, 1, 2, 3).
        for (hover_tl, pinned, expected_flag) in [
            (false, false, 0.0_f32),
            (true, false, 1.0_f32),
            (false, true, 2.0_f32),
            (true, true, 3.0_f32),
        ] {
            let state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 1.0,
                scale_factor: 2.0,
                hovering_traffic_lights: hover_tl,
                pinned,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };
            let u = build_hover_frame_uniform(vw, vh, state, &ControlOwner::Idle, false, true);
            assert_eq!(u.params[0], 3.0);
            assert_eq!(u.params[3], expected_flag);
        }

        // 2. Mode 7 top-right nav buttons: None at idle, Some strictly in `y < 36.0` on reveal.
        let idle = OuterChromeRenderState {
            layout: &wl.chrome,
            alpha: 0.0,
            scale_factor: 2.0,
            hovering_traffic_lights: false,
            pinned: false,
            hovered_nav_button: None,
            pressed_nav_button: None,
        };
        assert!(build_top_nav_buttons_uniform(vw, vh, idle, true).is_none());

        for (hovered, expected_idx) in [
            (None, 0.0_f32),
            (Some(TopNavButton::Back), 1.0_f32),
            (Some(TopNavButton::Home), 2.0_f32),
            (Some(TopNavButton::AppSwitch), 3.0_f32),
        ] {
            let state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 1.0,
                scale_factor: 2.0,
                hovering_traffic_lights: false,
                pinned: true,
                hovered_nav_button: hovered,
                pressed_nav_button: None,
            };
            let u_nav = build_top_nav_buttons_uniform(vw, vh, state, true)
                .expect("revealed phone header must emit Mode 7 top-right nav uniform");
            assert_eq!(u_nav.params, [7.0, 1.0, 1.0, expected_idx]);
            assert_eq!(u_nav.rect, [0.0, 0.0, vw, OUTER_HEADER_HEIGHT]);
            // Left-to-right local X order: Back < Home < AppSwitch, all vertically centered at 18pt.
            assert!(u_nav.extra[0] < u_nav.extra[1] && u_nav.extra[1] < u_nav.extra[2]);
            assert!((u_nav.extra[3] - 18.0).abs() < 1e-4);
        }

        // 3. Waiting placeholder (no connected phone) emits NO Mode 7 top-right nav draw.
        let placeholder = compute_window_layout(vw, vh, None);
        let placeholder_state = OuterChromeRenderState {
            layout: &placeholder.chrome,
            alpha: 1.0,
            scale_factor: 2.0,
            hovering_traffic_lights: false,
            pinned: false,
            hovered_nav_button: None,
            pressed_nav_button: None,
        };
        assert!(build_top_nav_buttons_uniform(vw, vh, placeholder_state, true).is_none());
    }

    #[test]
    fn unified_single_border_carries_ownership_color_with_zero_inner_screen_border() {
        let spec = TileSpec {
            device_id: "ios:12pro".to_string(),
            device_width: 1170,
            device_height: 2532,
            platform: Some(Platform::Ios),
            is_desktop: false,
            display_corner_radii_px: Some([142.0; 4]),
        };
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));
        let tile = wl.tile.as_ref().expect("phone tile");

        let cases = [
            (
                "idle",
                ControlOwner::Idle,
                false,
                [1.0, 1.0, 1.0, HOVER_FRAME_BORDER_ALPHA],
                [1.0, 1.0, 1.0, HOVER_FRAME_EXPANDED_BORDER_ALPHA],
            ),
            (
                "human",
                ControlOwner::Human {
                    reason: "tap".to_string(),
                    since_ms: 100,
                },
                false,
                [52.0 / 255.0, 199.0 / 255.0, 138.0 / 255.0, 0.58],
                [52.0 / 255.0, 199.0 / 255.0, 138.0 / 255.0, 0.58],
            ),
            (
                "ai",
                ControlOwner::Ai {
                    lease_id: Uuid::new_v4(),
                    actor: "agent".to_string(),
                    acquired_at_ms: 200,
                },
                false,
                [96.0 / 255.0, 184.0 / 255.0, 244.0 / 255.0, 0.58],
                [96.0 / 255.0, 184.0 / 255.0, 244.0 / 255.0, 0.58],
            ),
            (
                "reconnecting",
                ControlOwner::Human {
                    reason: "tap".to_string(),
                    since_ms: 300,
                },
                true,
                [245.0 / 255.0, 176.0 / 255.0, 65.0 / 255.0, 0.62],
                [245.0 / 255.0, 176.0 / 255.0, 65.0 / 255.0, 0.62],
            ),
        ];

        for (label, owner, reconnecting, expected_idle_rgba, expected_hover_rgba) in cases {
            // 1. Live video screen quad ALWAYS has zero border (no inner status rim ever!).
            let u_screen = build_screen_quad_uniform(vw, vh, tile, 2.0);
            assert_eq!(
                u_screen.viewport[3], 0.0,
                "{label}: screen quad must always have border_w == 0.0"
            );
            assert_eq!(
                u_screen.border_color, [0.0; 4],
                "{label}: screen quad must always have transparent border_color"
            );

            // 2. Single continuous hairline at idle (p == 0.0, hugging screen_rect) and expanded
            //    hover (p == 1.0, outer frame) carries the ownership/status color cleanly.
            let idle_chrome = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 0.0,
                scale_factor: 2.0,
                hovering_traffic_lights: false,
                pinned: false,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };
            let hover_chrome = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 1.0,
                scale_factor: 2.0,
                hovering_traffic_lights: true,
                pinned: false,
                hovered_nav_button: None,
                pressed_nav_button: None,
            };

            let u_body = build_hover_frame_body_uniform(vw, vh, hover_chrome, false);
            assert_eq!(
                u_body.viewport[2], 0.0,
                "{label}: frame body pass must suppress border width"
            );
            assert_eq!(
                u_body.border_color, [0.0; 4],
                "{label}: frame body pass must suppress border color"
            );

            let u_idle_hairline = build_hover_frame_hairline_uniform(
                vw,
                vh,
                idle_chrome,
                &owner,
                reconnecting,
                false,
            );
            let u_hover_hairline = build_hover_frame_hairline_uniform(
                vw,
                vh,
                hover_chrome,
                &owner,
                reconnecting,
                false,
            );

            for (phase, u, expected_rgba) in [
                ("p=0.0", u_idle_hairline, expected_idle_rgba),
                ("p=1.0", u_hover_hairline, expected_hover_rgba),
            ] {
                assert_eq!(
                    u.fill_color, [0.0; 4],
                    "{label} {phase}: hairline pass must have zero fill"
                );
                assert_eq!(
                    u.viewport[2], HOVER_FRAME_BORDER_WIDTH,
                    "{label} {phase}: hairline width must be 1.0pt"
                );
                for (ch, (&got, &expected)) in
                    u.border_color.iter().zip(expected_rgba.iter()).enumerate()
                {
                    assert!(
                        (got - expected).abs() < 1e-5,
                        "{label} {phase}: channel {ch} got {got} expected {expected}"
                    );
                }
            }

            // Geometry: hugs screen_rect at p == 0.0, expands to full outer frame at p == 1.0.
            assert_eq!(u_idle_hairline.rect, u_screen.rect);
            assert_eq!(
                u_idle_hairline.corner_radii,
                tile.screen_radii.to_wgsl_vec4()
            );
            assert_eq!(u_hover_hairline.rect, [0.0, 0.0, vw, vh]);
            assert_eq!(
                u_idle_hairline.border_color[..3],
                u_hover_hairline.border_color[..3]
            );
        }
    }

    #[test]
    fn nav_button_pressed_state_input_error_pill_and_bgra_texture_format_encode_cleanly() {
        let now = 2_000_000u64;
        let spec = TileSpec {
            device_id: "android:oppo".to_string(),
            device_width: 1080,
            device_height: 2400,
            platform: Some(Platform::Android),
            is_desktop: false,
            display_corner_radii_px: Some([0.0; 4]),
        };
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));
        let tile = wl.tile.as_ref().expect("phone tile");

        // 1. Hardware VideoToolbox BGRA maps directly to Bgra8UnormSrgb (zero CPU swizzle!).
        assert_eq!(
            wgpu_texture_format_for_frame(FramePixelFormat::Bgra8),
            wgpu::TextureFormat::Bgra8UnormSrgb
        );
        assert_eq!(
            wgpu_texture_format_for_frame(FramePixelFormat::Rgba8),
            wgpu::TextureFormat::Rgba8UnormSrgb
        );

        // 2. Mode 7 encodes `pressed_nav_button` cleanly in `fill_color[2]`.
        for (pressed, exp_idx) in [
            (None, 0.0_f32),
            (Some(TopNavButton::Back), 1.0_f32),
            (Some(TopNavButton::Home), 2.0_f32),
            (Some(TopNavButton::AppSwitch), 3.0_f32),
        ] {
            let state = OuterChromeRenderState {
                layout: &wl.chrome,
                alpha: 1.0,
                scale_factor: 2.0,
                hovering_traffic_lights: false,
                pinned: false,
                hovered_nav_button: pressed,
                pressed_nav_button: pressed,
            };
            let u = build_top_nav_buttons_uniform(vw, vh, state, true).expect("nav uniform");
            assert_eq!(u.params[3], exp_idx);
            assert_eq!(u.fill_color[2], exp_idx);
        }

        // 3. Mode 8 input-error pill renders ONLY when active, unexpired, and no approval pill active.
        let mut t = sample_tile(None);
        assert!(!should_render_input_error_pill(&t, now));
        t.last_input_error = Some(InputErrorNotice {
            code: "PERMISSION_DENIED".to_string(),
            message: "blocked".to_string(),
            hint: None,
            received_at_ms: now - 500,
            expires_at_ms: now + 3_500,
        });
        assert!(should_render_input_error_pill(&t, now));
        assert!(!should_render_input_error_pill(&t, now + 3_500));

        // Approval pill takes visual precedence over transient input-error pill.
        t.pending_approval = Some(PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "ios:test".to_string(),
            app_id: None,
            action_kind: "tap".to_string(),
            payload_digest: "f".repeat(64),
            created_at_ms: now - 100,
            expires_at_ms: now + 10_000,
        });
        assert!(!should_render_input_error_pill(&t, now));

        let err_notice = InputErrorNotice {
            code: "IOS_SIGNING".to_string(),
            message: "No Accounts".to_string(),
            hint: None,
            received_at_ms: now,
            expires_at_ms: now + 4_000,
        };
        assert_eq!(input_error_fade_alpha(&err_notice, now), 0.0);
        let mid_in = input_error_fade_alpha(&err_notice, now + INPUT_ERROR_FADE_IN_MS / 2);
        assert!(mid_in > 0.1 && mid_in < 1.0);
        assert!(
            (input_error_fade_alpha(&err_notice, now + INPUT_ERROR_FADE_IN_MS + 100) - 1.0).abs()
                < 1e-5
        );
        let mid_out =
            input_error_fade_alpha(&err_notice, now + 4_000 - INPUT_ERROR_FADE_OUT_MS / 2);
        assert!(mid_out > 0.1 && mid_out < 1.0);
        assert_eq!(input_error_fade_alpha(&err_notice, now + 4_000), 0.0);

        let u_err =
            build_input_error_pill_uniform(vw, vh, tile, 2.0, false, 0.85, Some((180.0, 16.0)));
        assert_eq!(u_err.params[0], 8.0);
        assert!((u_err.params[2] - 0.85).abs() < 1e-5);
        assert!((u_err.fill_color[3] - 0.90).abs() < 1e-5);
        assert!(u_err.extra[2] > 0.5 && u_err.extra[3] > 0.5);
        assert!(u_err.rect[0] >= tile.screen_rect.x);
        assert!(u_err.rect[0] + u_err.rect[2] <= tile.screen_rect.right());
        assert!(u_err.rect[1] + u_err.rect[3] <= tile.screen_rect.bottom());
    }
}
