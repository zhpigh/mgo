//! Pure-Rust `wgpu` minimalist frameless transparent macOS iPhone Mirroring GPU renderer.
//!
//! Automatic GPU backend fallback (`Metal` -> `DX12` -> `Vulkan` -> `GL` -> software fallback).
//! Renders authentic Apple macOS iPhone Mirroring visuals over a fully transparent
//! `(0.0, 0.0, 0.0, 0.0)` surface:
//! - Idle (`hover_chrome_alpha == 0.0`): 100% pure floating rounded dark titanium phone bezel(s)
//!   with ZERO visible outer wrapper shell, ZERO top bar, ZERO traffic lights, and ZERO floating
//!   in-screen pill. A microscopic invisible alpha floor (`0.004 ≈ 1/255`) is emitted ONLY inside
//!   the top outer header trigger band so macOS WindowServer reliably delivers `CursorMoved` when
//!   hovering above the phone, while left/right/bottom margins remain strictly `alpha = 0.0`.
//! - Hover-revealed (`hover_chrome_alpha > 0.0`): smoothly composites a native-Retina analytical
//!   WGSL SDF dark charcoal outer wrapper shell (`rgba(34, 34, 36, 0.94 * alpha)`), crisp `1.0pt`
//!   outer hairline (`rgba(255, 255, 255, 0.14 * alpha)`), subtle `1.0pt` inner bezel hairline
//!   (`rgba(255, 255, 255, 0.10 * alpha)`), and external macOS traffic lights (`#FF5F57` close,
//!   `#FEBC2E` minimize, `#4A4A4D` disabled-zoom) with crisp SDF `"x"` / `"-"` hover glyphs
//!   strictly inside the top 36pt outer header strip (NEVER overlapping any phone video pixel).
//! - On-demand high-risk approval pending on a tile: renders a sleek translucent rounded-glass
//!   bottom SDF vector pill with a crisp green check button (Approve) and subtle X button (Dismiss).

use crate::client::{TileSnapshot, is_pending_approval_active};
use crate::cursor::SdfTouchCursor;
use crate::layout::{
    BEZEL_PAD, OUTER_HEADER_HEIGHT, OUTER_SHELL_MARGIN, OuterChromeLayout, Rect,
    TRAFFIC_LIGHT_SPACING, TileCloseButton, TileLayout,
};
use bytemuck::{Pod, Zeroable};
use mgo_core::{ControlOwner, now_ms};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;
use winit::window::Window;

const MAX_QUADS: usize = 128;
const UNIFORM_STRIDE: usize = 256;

/// Microscopic invisible alpha floor (`~1/255`) emitted strictly inside the idle top outer header
/// trigger band so macOS WindowServer delivers `CursorMoved` over the transparent top gutter.
pub const IDLE_TOP_TRIGGER_ALPHA: f32 = 0.004;

const QUAD_WGSL: &str = r#"
struct QuadUniform {
    rect: vec4<f32>,         // x, y, w, h in logical px
    viewport: vec4<f32>,     // vw, vh, radius, border_width_or_scale
    fill_color: vec4<f32>,   // linear/srgb rgba
    border_color: vec4<f32>, // linear/srgb rgba (mode 4: amber alert; mode 5: cursor rim)
    params: vec4<f32>,       // mode (0=bezel, 1=textured, 2=backdrop, 3=outer_shell, 4=approval_pill, 5=sdf_cursor, 6=tile_close), ...
    extra: vec4<f32>,        // mode-specific parameters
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

fn sd_segment(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let h = clamp(dot(pa, ba) / max(dot(ba, ba), 0.0001), 0.0, 1.0);
    return length(pa - ba * h);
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

    if (mode > 5.5) {
        // Mode 6: Subtle analytical SDF per-tile close dot strictly inside the outer top header
        // (multi-device single-row grid mode). Evaluated at native Retina physical DPI.
        let chrome_a = clamp(u.params.z, 0.0, 1.0);
        if (chrome_a <= 0.001) {
            discard;
        }
        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let btn_r = u.viewport.z;
        let d_circle = length(local) - btn_r;
        let cov = 1.0 - smoothstep(-px_aa, px_aa, d_circle);
        if (cov <= 0.001) {
            discard;
        }

        let is_srgb = u.params.y > 0.5;
        let is_hovered = u.params.w > 0.5;
        let idle_bg = select(
            vec3<f32>(0.2902, 0.2902, 0.3059),
            vec3<f32>(0.0685, 0.0685, 0.0762),
            is_srgb
        );
        let hover_bg = select(
            vec3<f32>(1.0, 0.3725, 0.3412),
            vec3<f32>(1.0, 0.1144, 0.0953),
            is_srgb
        );
        var rgb = select(idle_bg, hover_bg, is_hovered);

        // Crisp subtle hairline border on circle
        let ring = smoothstep(-0.6 - px_aa, -0.6 + px_aa, d_circle);
        let hover_ring_col = select(
            vec3<f32>(0.8784, 0.2667, 0.2431),
            vec3<f32>(0.7454, 0.0578, 0.0482),
            is_srgb
        );
        let ring_col = select(vec3<f32>(1.0, 1.0, 1.0), hover_ring_col, is_hovered);
        rgb = mix(rgb, ring_col, ring * select(0.10, 0.45, is_hovered));

        // Analytical SDF "x" glyph inside per-tile close dot
        let arm = 2.55;
        let stroke = 0.62;
        let x_d = min(
            sd_segment(local, vec2<f32>(-arm, -arm), vec2<f32>(arm, arm)),
            sd_segment(local, vec2<f32>(arm, -arm), vec2<f32>(-arm, arm))
        ) - stroke;
        let x_cov = 1.0 - smoothstep(-px_aa, px_aa, x_d);
        let glyph_idle = select(
            vec3<f32>(0.76, 0.77, 0.80),
            vec3<f32>(0.539, 0.556, 0.604),
            is_srgb
        );
        let glyph_hover = select(
            vec3<f32>(0.30, 0.0, 0.0),
            vec3<f32>(0.074, 0.0, 0.0),
            is_srgb
        );
        rgb = mix(rgb, select(glyph_idle, glyph_hover, is_hovered), x_cov * 0.85);

        return vec4<f32>(rgb, cov * chrome_a);
    }

    let radius = min(u.viewport.z, min(half_size.x, half_size.y));
    let dist = sd_rounded_box(local, half_size, radius);

    if (mode > 2.5 && mode < 3.5) {
        // Mode 3: Authentic Apple macOS iPhone Mirroring dark translucent outer hover shell,
        // 1.0pt outer hairline border, and external top-left macOS traffic lights (Red #FF5F57,
        // Yellow #FEBC2E, Muted Grey #4A4A4D) with crisp Retina SDF "x" and "-" hover glyphs.
        let sf = max(u.viewport.w, 1.0);
        let px_aa = 0.5 / sf;
        let aa = 1.0 - smoothstep(-px_aa, px_aa, dist);
        if (aa <= 0.001) {
            discard;
        }

        let is_srgb = u.params.y > 0.5;
        let chrome_a = clamp(u.params.z, 0.0, 1.0);
        let hover_tl = u.params.w > 0.5;
        let header_h = u.extra.x;
        let in_header = pos.y <= header_h;

        // Idle state (`chrome_a == 0`): emit ONLY a microscopic invisible alpha floor (0.004 ~ 1/255)
        // inside the top outer header band so macOS WindowServer always delivers CursorMoved above
        // the phone; discard left/right/bottom margins so they stay strictly alpha = 0.0!
        if (chrome_a <= 0.001) {
            if (in_header) {
                return vec4<f32>(0.0, 0.0, 0.0, 0.004 * aa);
            }
            discard;
        }

        // Dark obsidian charcoal shell rgba(34, 34, 36, 0.94 * alpha) + crisp 1.0pt outer hairline
        // rgba(255, 255, 255, 0.14 * alpha).
        let border_cov = smoothstep(-1.0 - px_aa, -1.0 + px_aa, dist);
        var rgb = mix(u.fill_color.rgb, u.border_color.rgb, border_cov * u.border_color.a);
        var alpha = max(u.fill_color.a, border_cov * u.border_color.a) * chrome_a;
        if (in_header) {
            alpha = max(alpha, 0.004);
        }

        // External macOS traffic lights strictly inside the top 36pt outer header strip.
        if (in_header) {
            let tl_r = 6.0;
            let red_c = vec2<f32>(u.extra.y, u.extra.z);
            let yel_c = vec2<f32>(u.extra.y + u.extra.w, u.extra.z);
            let gry_c = vec2<f32>(u.extra.y + u.extra.w * 2.0, u.extra.z);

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
                rgb = mix(rgb, dot_rgb, red_cov);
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
                rgb = mix(rgb, dot_rgb, yel_cov);
                alpha = max(alpha, yel_cov * chrome_a);
            }

            // 3. Muted Grey disabled-zoom dot (#4A4A4D) — authentic Apple iPhone Mirroring look
            let p_gry = pos - gry_c;
            let d_gry = length(p_gry) - tl_r;
            let gry_cov = 1.0 - smoothstep(-px_aa, px_aa, d_gry);
            if (gry_cov > 0.001) {
                let gry_fill = select(
                    vec3<f32>(0.2902, 0.2902, 0.3020),
                    vec3<f32>(0.0685, 0.0685, 0.0742),
                    is_srgb
                );
                let rim_t = smoothstep(-0.65 - px_aa, -0.65 + px_aa, d_gry);
                let dot_rgb = mix(gry_fill, vec3<f32>(1.0, 1.0, 1.0), rim_t * 0.08);
                rgb = mix(rgb, dot_rgb, gry_cov);
                alpha = max(alpha, gry_cov * chrome_a);
            }
        }

        return vec4<f32>(rgb, alpha * aa);
    }

    let aa = 1.0 - smoothstep(-0.75, 0.75, dist);
    if (aa <= 0.001) {
        discard;
    }

    if (mode > 4.5) {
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
        return vec4<f32>(texel.rgb, texel.a * aa * u.params.z);
    }

    // Mode 0: Sleek dark metallic phone bezel with crisp anti-aliased hairline rim, plus a subtle
    // 1.0pt inner bezel hairline (`rgba(255, 255, 255, 0.10 * hover_chrome_alpha)`) around the
    // phone screen edge when the outer hover chrome shell is revealed.
    let border_w = max(u.viewport.w, 1.0);
    let border_mix = smoothstep(-border_w - 0.75, -border_w + 0.45, dist);
    let sheen = (1.0 - in.uv.y) * 0.004;
    let body_rgb = u.fill_color.rgb + vec3<f32>(sheen, sheen, sheen);
    var rgb = mix(body_rgb, u.border_color.rgb, border_mix * u.border_color.a);

    let bezel_pad = u.params.y;
    let chrome_a = clamp(u.params.w, 0.0, 1.0);
    if (chrome_a > 0.001 && bezel_pad > 0.5) {
        let sf = max(u.extra.x, 1.0);
        let px_aa = 0.5 / sf;
        let inner_half = max(half_size - vec2<f32>(bezel_pad, bezel_pad), vec2<f32>(1.0, 1.0));
        let inner_r = max(radius - bezel_pad, 0.0);
        let inner_d = sd_rounded_box(local, inner_half, inner_r);
        let inner_rim = 1.0 - smoothstep(-px_aa, px_aa, abs(inner_d - 0.5) - 0.5);
        rgb = mix(rgb, vec3<f32>(1.0, 1.0, 1.0), inner_rim * 0.10 * chrome_a);
    }

    let alpha = max(u.fill_color.a, border_mix * u.border_color.a) * aa * u.params.z;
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
}

/// Active GPU SDF touch-point cursor to composite over a specific phone tile's video viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveSdfCursor<'a> {
    pub device_id: &'a str,
    pub cursor: SdfTouchCursor,
}

/// Parameters controlling the external macOS iPhone Mirroring outer hover chrome shell rendering.
#[derive(Debug, Clone, Copy)]
pub struct OuterChromeRenderState<'a> {
    pub layout: &'a OuterChromeLayout,
    pub alpha: f32,
    pub scale_factor: f32,
    pub hovering_traffic_lights: bool,
    pub hovered_tile_close_idx: Option<usize>,
}

struct GpuTextureEntry {
    width: u32,
    height: u32,
    generation: u64,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

pub struct GpuRenderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    dummy_tex_bg: wgpu::BindGroup,
    tile_textures: HashMap<String, GpuTextureEntry>,
    adapter_name: String,
    surface_is_srgb: bool,
}

impl GpuRenderer {
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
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
        info!(adapter = %adapter_name, "initialized wgpu adapter");

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("mgo-desktop-device"),
            required_features: wgpu::Features::empty(),
            required_limits:
                wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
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
        info!(?alpha_mode, available = ?caps.alpha_modes, "configured wgpu surface alpha mode");

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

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

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mgo-quad-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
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
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quad-uniform-ring"),
            size: (MAX_QUADS * UNIFORM_STRIDE) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quad-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<QuadUniform>() as u64),
                }),
            }],
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("mgo-linear-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // Subtle dark slate placeholder until first frame arrives (never harsh neon or blue-grey).
        let (_dummy_tex, dummy_tex_bg) = create_rgba_texture(
            &device,
            &queue,
            &tex_bgl,
            &sampler,
            1,
            1,
            &[14, 15, 19, 255],
        );

        Ok(Self {
            surface,
            device,
            queue,
            config,
            pipeline,
            uniform_buf,
            uniform_bg,
            tex_bgl,
            sampler,
            dummy_tex_bg,
            tile_textures: HashMap::new(),
            adapter_name,
            surface_is_srgb,
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn color(&self, r: u8, g: u8, b: u8, a: f32) -> [f32; 4] {
        srgb_rgba_for_surface([r, g, b], a, self.surface_is_srgb)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        logical_w: f32,
        logical_h: f32,
        tiles: &[TileSnapshot],
        layouts: &[TileLayout],
        focused_device: Option<&str>,
        chrome: OuterChromeRenderState<'_>,
        daemon_connected: bool,
        sdf_cursor: Option<ActiveSdfCursor<'_>>,
    ) -> Result<(), wgpu::SurfaceError> {
        // Upload any newly decoded video frames to per-device GPU textures.
        for tile in tiles {
            if let Some(frame) = &tile.latest_frame {
                let needs_recreate = match self.tile_textures.get(&tile.descriptor.id) {
                    Some(e) => e.width != frame.width || e.height != frame.height,
                    None => true,
                };
                if needs_recreate {
                    let (tex, bg) = create_rgba_texture(
                        &self.device,
                        &self.queue,
                        &self.tex_bgl,
                        &self.sampler,
                        frame.width.max(1),
                        frame.height.max(1),
                        &frame.rgba,
                    );
                    self.tile_textures.insert(
                        tile.descriptor.id.clone(),
                        GpuTextureEntry {
                            width: frame.width,
                            height: frame.height,
                            generation: tile.frame_generation,
                            texture: tex,
                            bind_group: bg,
                        },
                    );
                } else if let Some(entry) = self.tile_textures.get_mut(&tile.descriptor.id)
                    && entry.generation != tile.frame_generation
                {
                    upload_rgba(
                        &self.queue,
                        &entry.texture,
                        frame.width,
                        frame.height,
                        &frame.rgba,
                    );
                    entry.generation = tile.frame_generation;
                }
            }
        }

        // Prune removed devices from GPU texture cache.
        let active_ids: std::collections::HashSet<&str> =
            tiles.iter().map(|t| t.descriptor.id.as_str()).collect();
        self.tile_textures
            .retain(|k, _| active_ids.contains(k.as_str()));

        enum TexKind {
            Dummy,
            Tile(String),
        }
        let mut draws: Vec<(QuadUniform, TexKind)> = Vec::with_capacity(tiles.len() * 5 + 6);
        let chrome_alpha = chrome.alpha.clamp(0.0, 1.0);
        let srgb_flag = if self.surface_is_srgb { 1.0 } else { 0.0 };
        let now = now_ms();

        // Surface clears to transparent (0, 0, 0, 0) — ZERO opaque rectangular backdrop!
        // 0. Authentic macOS iPhone Mirroring outer hover shell + external traffic-light header.
        //    When `chrome_alpha == 0.0`, Mode 3 discards left/right/bottom margins (strictly alpha=0)
        //    and emits only the microscopic 0.004 (~1/255) macOS hit-target floor inside the top
        //    header strip so hovering above the phone always delivers CursorMoved cleanly.
        if chrome.layout.shell_rect.w > 1.0 && chrome.layout.shell_rect.h > 1.0 {
            draws.push((
                build_outer_chrome_uniform(logical_w, logical_h, chrome, self.surface_is_srgb),
                TexKind::Dummy,
            ));

            // Optional multi-device per-tile close dots strictly inside the external top header.
            if chrome_alpha > 0.001 {
                for (idx, tile_btn) in chrome.layout.tile_close_buttons.iter().enumerate() {
                    let hovered = chrome.hovered_tile_close_idx == Some(idx);
                    draws.push((
                        build_tile_close_uniform(
                            logical_w,
                            logical_h,
                            tile_btn,
                            chrome.scale_factor,
                            chrome_alpha,
                            hovered,
                            self.surface_is_srgb,
                        ),
                        TexKind::Dummy,
                    ));
                }
            }
        }

        // 1. Floating rounded dark metallic bezels + completely unobstructed live video displays.
        //    ZERO floating in-screen top hover pill, close button, or drag handle!
        for (tile, layout) in tiles.iter().zip(layouts.iter()) {
            let is_focused = focused_device == Some(tile.descriptor.id.as_str());
            let (rim, border_w) = resolve_bezel_rim_style(
                &tile.owner,
                tile.reconnecting,
                is_focused,
                tiles.len() > 1,
                self.surface_is_srgb,
            );

            // Outer metallic titanium bezel (#16171c) + subtle 1.0pt inner bezel hairline
            // rgba(255, 255, 255, 0.10 * chrome_alpha) around the phone screen when revealed.
            draws.push((
                QuadUniform {
                    rect: rect_arr(layout.bezel_rect),
                    viewport: [logical_w, logical_h, layout.bezel_radius, border_w],
                    fill_color: self.color(22, 23, 28, 1.0),
                    border_color: rim,
                    params: [0.0, BEZEL_PAD, 1.0, chrome_alpha],
                    extra: [chrome.scale_factor.max(1.0), 0.0, 0.0, 0.0],
                },
                TexKind::Dummy,
            ));

            // Inner 100% unobstructed live video screen with concentric rounded corners
            let screen_tex = if self.tile_textures.contains_key(&tile.descriptor.id) {
                TexKind::Tile(tile.descriptor.id.clone())
            } else {
                TexKind::Dummy
            };
            draws.push((
                QuadUniform {
                    rect: rect_arr(layout.screen_rect),
                    viewport: [logical_w, logical_h, layout.screen_radius, 0.0],
                    fill_color: [0.0, 0.0, 0.0, 1.0],
                    border_color: [0.0, 0.0, 0.0, 0.0],
                    params: [1.0, 0.0, 1.0, 0.0],
                    extra: [0.0; 4],
                },
                screen_tex,
            ));

            // Native Retina analytical SDF touch-point circle composited strictly inside this
            // tile's rounded phone video viewport (ZERO draw call when cursor is in outer chrome).
            if let Some(active) = sdf_cursor
                && active.device_id == tile.descriptor.id
            {
                draws.push((
                    build_sdf_cursor_uniform(
                        logical_w,
                        logical_h,
                        layout,
                        active.cursor,
                        self.surface_is_srgb,
                    ),
                    TexKind::Dummy,
                ));
            }

            // Sleek on-demand translucent rounded-glass bottom approval pill ONLY when this tile
            // has an active unexpired pending high-risk approval (ZERO chrome when None!).
            if should_render_approval_pill(tile, now) {
                draws.push((
                    QuadUniform {
                        rect: rect_arr(layout.approval_pill_rect),
                        viewport: [logical_w, logical_h, layout.approval_pill_rect.h * 0.5, 1.0],
                        fill_color: self.color(18, 20, 26, 0.90),
                        border_color: self.color(245, 158, 11, 1.0),
                        params: [4.0, srgb_flag, 1.0, 0.0],
                        extra: [0.0; 4],
                    },
                    TexKind::Dummy,
                ));
            }
        }

        // 2. Minimalist empty-state floating rounded phone silhouette positioned cleanly beneath
        //    the external 36pt outer header gutter (transparent outside!).
        if tiles.is_empty() {
            let header_h = OUTER_HEADER_HEIGHT.min((logical_h * 0.25).max(0.0));
            let bx = OUTER_SHELL_MARGIN;
            let by = header_h;
            let bw = (logical_w - OUTER_SHELL_MARGIN * 2.0).max(48.0);
            let bh = (logical_h - header_h - OUTER_SHELL_MARGIN).max(80.0);
            let br = (bw.min(bh) * 0.13).clamp(14.0, 44.0);
            draws.push((
                QuadUniform {
                    rect: [bx, by, bw, bh],
                    viewport: [logical_w, logical_h, br, 1.3],
                    fill_color: self.color(16, 17, 21, 1.0),
                    border_color: self.color(54, 58, 68, 0.55),
                    params: [0.0, 0.0, 1.0, 0.0],
                    extra: [chrome.scale_factor.max(1.0), 0.0, 0.0, 0.0],
                },
                TexKind::Dummy,
            ));

            let dot_sz = 8.0f32;
            let dot_col = if daemon_connected {
                self.color(16, 185, 129, 0.85)
            } else {
                self.color(245, 158, 11, 0.85)
            };
            draws.push((
                QuadUniform {
                    rect: [
                        bx + (bw - dot_sz) * 0.5,
                        by + (bh - dot_sz) * 0.5,
                        dot_sz,
                        dot_sz,
                    ],
                    viewport: [logical_w, logical_h, dot_sz * 0.5, 0.0],
                    fill_color: dot_col,
                    border_color: dot_col,
                    params: [0.0, 0.0, 1.0, 0.0],
                    extra: [0.0; 4],
                },
                TexKind::Dummy,
            ));
        }

        draws.truncate(MAX_QUADS);
        let mut staging = vec![0u8; draws.len() * UNIFORM_STRIDE];
        for (i, (u, _)) in draws.iter().enumerate() {
            let bytes = bytemuck::bytes_of(u);
            staging[i * UNIFORM_STRIDE..i * UNIFORM_STRIDE + bytes.len()].copy_from_slice(bytes);
        }
        self.queue.write_buffer(&self.uniform_buf, 0, &staging);

        let output = self.surface.get_current_texture()?;
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mgo-frame-encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mgo-render-pass"),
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
            pass.set_pipeline(&self.pipeline);

            for (i, (_, tex_kind)) in draws.iter().enumerate() {
                let offset = (i * UNIFORM_STRIDE) as u32;
                pass.set_bind_group(0, &self.uniform_bg, &[offset]);
                let bg = match tex_kind {
                    TexKind::Dummy => &self.dummy_tex_bg,
                    TexKind::Tile(id) => self
                        .tile_textures
                        .get(id)
                        .map(|e| &e.bind_group)
                        .unwrap_or(&self.dummy_tex_bg),
                };
                pass.set_bind_group(1, bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        self.queue.submit(Some(encoder.finish()));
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

/// Resolves the bezel rim RGBA color and logical stroke width for a phone tile.
///
/// Single-device mode (`multi_device == false`) keeps an ultra-clean Apple iPhone Mirroring
/// metallic hairline rim with zero extra focus chrome; multi-device mode (`multi_device == true`)
/// renders a clean subtle accent border ONLY on the currently focused phone tile.
pub fn resolve_bezel_rim_style(
    owner: &ControlOwner,
    reconnecting: bool,
    focused: bool,
    multi_device: bool,
    surface_is_srgb: bool,
) -> ([f32; 4], f32) {
    let color = |r: u8, g: u8, b: u8, a: f32| -> [f32; 4] {
        srgb_rgba_for_surface([r, g, b], a, surface_is_srgb)
    };

    if reconnecting {
        let w = if focused && multi_device { 2.2 } else { 2.0 };
        return (color(245, 158, 11, 0.88), w);
    }

    match owner {
        ControlOwner::Idle => {
            if focused && multi_device {
                // Clean subtle cool-sky focus accent border strictly in multi-device grid mode.
                (color(96, 165, 250, 0.82), 1.9)
            } else {
                // Ultra-clean neutral dark titanium hairline bezel.
                (color(68, 72, 82, 0.58), 1.2)
            }
        }
        ControlOwner::Ai { .. } => {
            let w = if focused && multi_device { 2.2 } else { 2.0 };
            (color(56, 189, 248, 0.92), w)
        }
        ControlOwner::Human { .. } => {
            let w = if focused && multi_device { 2.2 } else { 2.0 };
            (color(16, 185, 129, 0.92), w)
        }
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

fn build_outer_chrome_uniform(
    logical_w: f32,
    logical_h: f32,
    chrome: OuterChromeRenderState<'_>,
    surface_is_srgb: bool,
) -> QuadUniform {
    let c = chrome.layout;
    let srgb_flag = if surface_is_srgb { 1.0 } else { 0.0 };
    let hover_tl_flag = if chrome.hovering_traffic_lights {
        1.0
    } else {
        0.0
    };
    let close_cx_local = c.close_button.cx - c.shell_rect.x;
    let close_cy_local = c.close_button.cy - c.shell_rect.y;
    QuadUniform {
        rect: rect_arr(c.shell_rect),
        viewport: [
            logical_w,
            logical_h,
            c.shell_radius,
            chrome.scale_factor.max(1.0),
        ],
        // Dark obsidian charcoal rgba(34, 34, 36, 0.94 * alpha)
        fill_color: srgb_rgba_for_surface([34, 34, 36], 0.94, surface_is_srgb),
        // Subtle 1.0pt outer hairline border rgba(255, 255, 255, 0.14 * alpha)
        border_color: srgb_rgba_for_surface([255, 255, 255], 0.14, surface_is_srgb),
        params: [3.0, srgb_flag, chrome.alpha.clamp(0.0, 1.0), hover_tl_flag],
        extra: [
            c.header_rect.h,
            close_cx_local,
            close_cy_local,
            TRAFFIC_LIGHT_SPACING,
        ],
    }
}

fn build_tile_close_uniform(
    logical_w: f32,
    logical_h: f32,
    tile_btn: &TileCloseButton,
    scale_factor: f32,
    chrome_alpha: f32,
    hovered: bool,
    surface_is_srgb: bool,
) -> QuadUniform {
    let b = tile_btn.button;
    let pad = 1.5;
    let srgb_flag = if surface_is_srgb { 1.0 } else { 0.0 };
    QuadUniform {
        rect: [
            b.cx - b.radius - pad,
            b.cy - b.radius - pad,
            (b.radius + pad) * 2.0,
            (b.radius + pad) * 2.0,
        ],
        viewport: [logical_w, logical_h, b.radius, scale_factor.max(1.0)],
        fill_color: [0.0; 4],
        border_color: [0.0; 4],
        params: [
            6.0,
            srgb_flag,
            chrome_alpha.clamp(0.0, 1.0),
            if hovered { 1.0 } else { 0.0 },
        ],
        extra: [0.0; 4],
    }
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
            layout.screen_radius,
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

fn create_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("mgo-rgba-tex"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    upload_rgba(queue, &texture, width, height, rgba);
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
        OuterChromeRenderState, QUAD_WGSL, QuadUniform, UNIFORM_STRIDE, build_outer_chrome_uniform,
        build_sdf_cursor_uniform, build_tile_close_uniform, resolve_bezel_rim_style,
        select_transparent_alpha_mode, should_render_approval_pill,
    };
    use crate::client::TileSnapshot;
    use crate::cursor::{SdfTouchCursor, TouchCursorStyle};
    use crate::layout::{
        OUTER_HEADER_HEIGHT, TRAFFIC_LIGHT_SPACING, TileSpec, compute_grid_layout,
        compute_ideal_window_size, compute_window_layout,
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
        }
    }

    #[test]
    fn approval_pill_renders_only_for_active_unexpired_pending_approval() {
        let now = 1_000_000u64;
        // Idle state: ZERO extra chrome.
        assert!(!should_render_approval_pill(&sample_tile(None), now));

        // Active pending approval: renders pill.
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

        // Expired pending approval: hidden immediately.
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
    fn focus_accent_border_renders_only_in_multi_device_mode() {
        let single_focused = resolve_bezel_rim_style(&ControlOwner::Idle, false, true, false, true);
        let single_unfocused =
            resolve_bezel_rim_style(&ControlOwner::Idle, false, false, false, true);
        assert_eq!(single_focused, single_unfocused);
        assert_eq!(single_focused.1, 1.2);

        let multi_focused = resolve_bezel_rim_style(&ControlOwner::Idle, false, true, true, true);
        let multi_unfocused =
            resolve_bezel_rim_style(&ControlOwner::Idle, false, false, true, true);
        assert_ne!(multi_focused.0, multi_unfocused.0);
        assert!(multi_focused.1 > multi_unfocused.1);
        assert_eq!(multi_unfocused, single_unfocused);
    }

    #[test]
    fn wgsl_shader_parses_and_validates_with_naga() {
        assert!(
            std::mem::size_of::<QuadUniform>() <= UNIFORM_STRIDE,
            "QuadUniform ({} bytes) must fit inside UNIFORM_STRIDE ({UNIFORM_STRIDE})",
            std::mem::size_of::<QuadUniform>()
        );
        assert_eq!(std::mem::size_of::<QuadUniform>(), 96);

        let module = wgpu::naga::front::wgsl::parse_str(QUAD_WGSL)
            .expect("QUAD_WGSL must parse without WGSL syntax errors");
        let mut validator = wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::empty(),
        );
        let info = validator
            .validate(&module)
            .expect("QUAD_WGSL must pass full naga semantic validation");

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
    fn outer_chrome_and_tile_close_uniforms_encode_authentic_palette_and_geometry() {
        let specs = vec![
            TileSpec {
                device_id: "ios:1".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "android:2".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
        ];
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, &specs);
        let state = OuterChromeRenderState {
            layout: &wl.chrome,
            alpha: 0.75,
            scale_factor: 2.0,
            hovering_traffic_lights: true,
            hovered_tile_close_idx: Some(1),
        };
        let u = build_outer_chrome_uniform(vw, vh, state, false);
        assert_eq!(u.params[0], 3.0);
        assert_eq!(u.params[1], 0.0);
        assert!((u.params[2] - 0.75).abs() < 1e-6);
        assert_eq!(u.params[3], 1.0);
        assert!((u.fill_color[0] - 34.0 / 255.0).abs() < 1e-5);
        assert!((u.fill_color[1] - 34.0 / 255.0).abs() < 1e-5);
        assert!((u.fill_color[2] - 36.0 / 255.0).abs() < 1e-5);
        assert!((u.fill_color[3] - 0.94).abs() < 1e-6);
        assert!((u.border_color[3] - 0.14).abs() < 1e-6);
        assert!((u.extra[0] - OUTER_HEADER_HEIGHT).abs() < 0.5);
        assert_eq!(u.extra[3], TRAFFIC_LIGHT_SPACING);
        assert_eq!(u.viewport[3], 2.0);

        assert_eq!(wl.chrome.tile_close_buttons.len(), 2);
        let u_close = build_tile_close_uniform(
            vw,
            vh,
            &wl.chrome.tile_close_buttons[1],
            2.0,
            0.75,
            true,
            true,
        );
        assert_eq!(u_close.params, [6.0, 1.0, 0.75, 1.0]);
        assert_eq!(u_close.viewport[3], 2.0);
    }

    #[test]
    fn sdf_cursor_uniform_encodes_exact_physical_parameters_and_clips_to_tile_screen() {
        let specs = vec![
            TileSpec {
                device_id: "ios:1".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "android:2".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
        ];
        let layouts = compute_grid_layout(720.0, 720.0, &specs);
        let tile = &layouts[1];
        let lx = tile.screen_rect.x + tile.screen_rect.w * 0.4;
        let ly = tile.screen_rect.y + tile.screen_rect.h * 0.6;

        let hover_2x = SdfTouchCursor::from_logical((lx, ly), 2.0, TouchCursorStyle::Hover);
        let u_hover = build_sdf_cursor_uniform(720.0, 720.0, tile, hover_2x, true);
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
        assert_eq!(u_hover.viewport, [720.0, 720.0, tile.screen_radius, 2.0]);

        let pressed_3x = SdfTouchCursor::from_logical((lx, ly), 3.0, TouchCursorStyle::Pressed);
        let u_pressed = build_sdf_cursor_uniform(720.0, 720.0, tile, pressed_3x, true);
        assert!((u_pressed.params[3] - 24.0).abs() < 1e-5);
        assert!((u_pressed.extra[0] - 3.6).abs() < 1e-5);
        assert!((u_pressed.fill_color[3] - 0.38).abs() < 1e-6);
        assert!((u_pressed.border_color[3] - 0.95).abs() < 1e-6);

        let busy_2x = SdfTouchCursor::from_logical((lx, ly), 2.0, TouchCursorStyle::Busy);
        let u_busy = build_sdf_cursor_uniform(720.0, 720.0, tile, busy_2x, false);
        assert!((u_busy.params[3] - 20.0).abs() < 1e-5);
        assert!((u_busy.border_color[0] - 1.0).abs() < 1e-5);
        assert!((u_busy.border_color[1] - 196.0 / 255.0).abs() < 1e-4);
        assert!((u_busy.border_color[2] - 61.0 / 255.0).abs() < 1e-4);
        assert!((u_busy.border_color[3] - 0.92).abs() < 1e-6);
        assert!((u_busy.fill_color[3] - 0.20).abs() < 1e-6);
    }
}
