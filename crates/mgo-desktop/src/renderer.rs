//! Pure-Rust `wgpu` minimalist frameless transparent macOS iPhone Mirroring GPU renderer.
//!
//! Automatic GPU backend fallback (`Metal` -> `DX12` -> `Vulkan` -> `GL` -> software fallback).
//! Renders ONLY sleek dark titanium rounded-bezel phone silhouettes over a fully transparent
//! `(0.0, 0.0, 0.0, 0.0)` surface so the rounded iPhone floats natively on the desktop with
//! zero rectangular outer border, zero dark corner wedges, and zero permanent traffic lights:
//! - Default (not hovering top 28pt zone, no pending approval): 100% pure floating iPhone with zero overlays.
//! - Hovering the top 28pt bezel zone: smoothly fades in a minimal translucent SDF vector
//!   control pill (red close dot, device control status dot, drag handle, and Home icon).
//! - On-demand high-risk approval pending on a tile: renders a sleek translucent rounded-glass
//!   bottom SDF vector pill with a crisp green check button (Approve) and subtle X button (Dismiss).

use crate::client::{TileSnapshot, is_pending_approval_active};
use crate::cursor::SdfTouchCursor;
use crate::layout::{Rect, TileLayout};
use bytemuck::{Pod, Zeroable};
use mgo_core::{ControlOwner, now_ms};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;
use winit::window::Window;

const MAX_QUADS: usize = 128;
const UNIFORM_STRIDE: usize = 256;

const QUAD_WGSL: &str = r#"
struct QuadUniform {
    rect: vec4<f32>,         // x, y, w, h in logical px
    viewport: vec4<f32>,     // vw, vh, radius, border_width (mode 5: scale_factor)
    fill_color: vec4<f32>,   // linear rgba
    border_color: vec4<f32>, // linear rgba (mode 3: status dot rgb; mode 4: amber alert rgb; mode 5: cursor rim rgba)
    params: vec4<f32>,       // mode (0=bezel, 1=textured, 2=backdrop, 3=hover_pill, 4=approval_pill, 5=sdf_cursor), ...
    extra: vec4<f32>,        // mode 5: rim_width_px, shadow_feather_px, shadow_max_alpha, opacity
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
        // Clean flat obsidian backdrop (#0b0c0f in sRGB) matching the metallic phone bezel.
        return vec4<f32>(u.fill_color.rgb, 1.0);
    }

    let size = u.rect.zw;
    let half_size = size * 0.5;
    let local = in.uv * size - half_size;
    let radius = min(u.viewport.z, min(half_size.x, half_size.y));
    let dist = sd_rounded_box(local, half_size, radius);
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

    if (mode > 2.5) {
        // Mode 3: Apple-style translucent frosted hover pill with crisp anti-aliased SDF vector icons:
        // [red close dot] [status dot] [subtle drag handle] [Home rounded-square icon]
        let pill_border = smoothstep(-1.25, -0.15, dist);
        let rim_rgb = vec3<f32>(0.78, 0.81, 0.88);
        var rgb = mix(u.fill_color.rgb, rim_rgb, pill_border * 0.24);
        var alpha = u.fill_color.a;

        // 1. Left red macOS-style close dot (#FF5F57 in linear/sRGB via params.y)
        let close_center = vec2<f32>(-half_size.x + half_size.y, 0.0);
        let close_d = length(local - close_center) - 4.4;
        let close_cov = 1.0 - smoothstep(-0.6, 0.6, close_d);
        let close_rgb = select(
            vec3<f32>(1.0, 0.372, 0.341),
            vec3<f32>(1.0, 0.114, 0.095),
            u.params.y > 0.5
        );
        rgb = mix(rgb, close_rgb, close_cov);
        alpha = max(alpha, close_cov);

        // 2. Subtle device status dot next to close dot
        let status_center = vec2<f32>(-half_size.x + half_size.y + 16.0, 0.0);
        let status_d = length(local - status_center) - 3.1;
        let status_cov = 1.0 - smoothstep(-0.6, 0.6, status_d);
        rgb = mix(rgb, u.border_color.rgb, status_cov);
        alpha = max(alpha, status_cov);

        // 3. Center-right subtle pill drag handle bar
        let bar_center = vec2<f32>(6.0, 0.0);
        let bar_d = sd_rounded_box(local - bar_center, vec2<f32>(max(half_size.x * 0.19, 9.0), 1.5), 1.5);
        let bar_cov = (1.0 - smoothstep(-0.6, 0.6, bar_d)) * 0.44;
        rgb = mix(rgb, vec3<f32>(0.85, 0.88, 0.92), bar_cov);

        // 4. Right minimal Home icon (crisp rounded-square outline)
        let home_center = vec2<f32>(half_size.x - half_size.y, 0.0);
        let home_box = abs(sd_rounded_box(local - home_center, vec2<f32>(4.6, 4.6), 1.8)) - 0.75;
        let home_cov = (1.0 - smoothstep(-0.55, 0.55, home_box)) * 0.82;
        rgb = mix(rgb, vec3<f32>(0.90, 0.92, 0.96), home_cov);
        alpha = max(alpha, home_cov * 0.92);

        return vec4<f32>(rgb, alpha * aa * u.params.z);
    }

    if (mode > 0.5) {
        let texel = textureSample(t_diffuse, s_diffuse, in.uv);
        return vec4<f32>(texel.rgb, texel.a * aa * u.params.z);
    }

    // Mode 0: Sleek dark metallic phone bezel with crisp anti-aliased hairline rim.
    let border_w = max(u.viewport.w, 1.0);
    let border_mix = smoothstep(-border_w - 0.75, -border_w + 0.45, dist);
    // Subtle vertical titanium sheen along the bezel frame
    let sheen = (1.0 - in.uv.y) * 0.004;
    let body_rgb = u.fill_color.rgb + vec3<f32>(sheen, sheen, sheen);
    let rgb = mix(body_rgb, u.border_color.rgb, border_mix * u.border_color.a);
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
        if self.surface_is_srgb {
            [
                srgb_u8_to_linear(r),
                srgb_u8_to_linear(g),
                srgb_u8_to_linear(b),
                a,
            ]
        } else {
            [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a]
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        logical_w: f32,
        logical_h: f32,
        tiles: &[TileSnapshot],
        layouts: &[TileLayout],
        focused_device: Option<&str>,
        hovered_top_device: Option<&str>,
        pill_opacity: f32,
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
        let mut draws: Vec<(QuadUniform, TexKind)> = Vec::with_capacity(tiles.len() * 6 + 3);
        let pill_alpha = pill_opacity.clamp(0.0, 1.0);
        let srgb_flag = if self.surface_is_srgb { 1.0 } else { 0.0 };
        let now = now_ms();

        // Surface clears to transparent (0, 0, 0, 0) — ZERO opaque rectangular backdrop quad!
        // 1. Floating rounded dark metallic bezels + unobstructed live video displays
        for (tile, layout) in tiles.iter().zip(layouts.iter()) {
            let is_focused = focused_device == Some(tile.descriptor.id.as_str());
            let is_hovered = hovered_top_device == Some(tile.descriptor.id.as_str());
            let (rim, border_w) = resolve_bezel_rim_style(
                &tile.owner,
                tile.reconnecting,
                is_focused,
                tiles.len() > 1,
                self.surface_is_srgb,
            );
            let active_control = tile.reconnecting || !matches!(tile.owner, ControlOwner::Idle);

            // Outer metallic titanium bezel (#16171c)
            draws.push((
                QuadUniform {
                    rect: rect_arr(layout.bezel_rect),
                    viewport: [logical_w, logical_h, layout.bezel_radius, border_w],
                    fill_color: self.color(22, 23, 28, 1.0),
                    border_color: rim,
                    params: [0.0, 0.0, 1.0, 0.0],
                    extra: [0.0; 4],
                },
                TexKind::Dummy,
            ));

            // Inner unobstructed live video screen with concentric rounded corners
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
            // tile's rounded phone video viewport (ZERO draw call when cursor is outside or hidden).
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

            // Subtle 4px colored bezel indicator dot ONLY when AI/Human/Reconnecting is active
            // and the hover pill is completely hidden.
            if active_control && (!is_hovered || pill_alpha <= 0.02) {
                let dot_sz = 4.5f32;
                let dot_x = layout.bezel_rect.x + (layout.bezel_rect.w - dot_sz) * 0.5;
                let dot_y = layout.bezel_rect.y + 1.0;
                let dot_col = self.status_dot_color(&tile.owner, tile.reconnecting);
                draws.push((
                    QuadUniform {
                        rect: [dot_x, dot_y, dot_sz, dot_sz],
                        viewport: [logical_w, logical_h, dot_sz * 0.5, 0.0],
                        fill_color: dot_col,
                        border_color: dot_col,
                        params: [0.0, 0.0, 0.95, 0.0],
                        extra: [0.0; 4],
                    },
                    TexKind::Dummy,
                ));
            }

            // Minimal translucent Apple-style SDF vector hover pill ONLY while hovering top 28pt zone
            // (smoothly faded via `pill_alpha`).
            if is_hovered && pill_alpha > 0.01 {
                let dot_col = self.status_dot_color(&tile.owner, tile.reconnecting);
                draws.push((
                    QuadUniform {
                        rect: rect_arr(layout.pill_rect),
                        viewport: [logical_w, logical_h, layout.pill_rect.h * 0.5, 1.0],
                        fill_color: self.color(18, 20, 25, 0.86),
                        border_color: dot_col,
                        params: [3.0, srgb_flag, pill_alpha, 0.0],
                        extra: [0.0; 4],
                    },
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

        // 2. Minimalist empty-state floating rounded phone silhouette (transparent outside!).
        if tiles.is_empty() {
            let pad = 2.0f32;
            let bw = (logical_w - pad * 2.0).max(48.0);
            let bh = (logical_h - pad * 2.0).max(80.0);
            let br = (bw.min(bh) * 0.13).clamp(14.0, 44.0);
            draws.push((
                QuadUniform {
                    rect: [pad, pad, bw, bh],
                    viewport: [logical_w, logical_h, br, 1.3],
                    fill_color: self.color(16, 17, 21, 1.0),
                    border_color: self.color(54, 58, 68, 0.55),
                    params: [0.0, 0.0, 1.0, 0.0],
                    extra: [0.0; 4],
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
                        (logical_w - dot_sz) * 0.5,
                        (logical_h - dot_sz) * 0.5,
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

    fn status_dot_color(&self, owner: &ControlOwner, reconnecting: bool) -> [f32; 4] {
        if reconnecting {
            return self.color(245, 158, 11, 1.0);
        }
        match owner {
            ControlOwner::Idle => self.color(148, 163, 184, 0.85),
            ControlOwner::Ai { .. } => self.color(56, 189, 248, 1.0),
            ControlOwner::Human { .. } => self.color(16, 185, 129, 1.0),
        }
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
        if surface_is_srgb {
            [
                srgb_u8_to_linear(r),
                srgb_u8_to_linear(g),
                srgb_u8_to_linear(b),
                a,
            ]
        } else {
            [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a]
        }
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
        QUAD_WGSL, QuadUniform, UNIFORM_STRIDE, build_sdf_cursor_uniform, resolve_bezel_rim_style,
        select_transparent_alpha_mode, should_render_approval_pill,
    };
    use crate::client::TileSnapshot;
    use crate::cursor::{SdfTouchCursor, TouchCursorStyle};
    use crate::layout::{TileSpec, compute_grid_layout};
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
        // Single-device mode must stay identical regardless of focus (ultra-clean bezel).
        let single_focused = resolve_bezel_rim_style(&ControlOwner::Idle, false, true, false, true);
        let single_unfocused =
            resolve_bezel_rim_style(&ControlOwner::Idle, false, false, false, true);
        assert_eq!(single_focused, single_unfocused);
        assert_eq!(single_focused.1, 1.2);

        // Multi-device mode gives the focused tile a crisp subtle accent rim while unfocused stays neutral.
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
        assert!((u_hover.params[3] - 20.0).abs() < 1e-5); // 20px physical radius = 40px Retina diameter
        assert!((u_hover.extra[0] - 2.0).abs() < 1e-5); // 1.0pt rim = 2.0px physical
        assert!((u_hover.extra[1] - 5.0).abs() < 1e-5); // 2.5pt shadow = 5.0px physical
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
        assert!((u_pressed.params[3] - 24.0).abs() < 1e-5); // 8.0pt * 3x = 24px physical radius (48px diameter)
        assert!((u_pressed.extra[0] - 3.6).abs() < 1e-5); // 1.2pt * 3x = 3.6px physical rim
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
