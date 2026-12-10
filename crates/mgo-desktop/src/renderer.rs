//! Pure-Rust `wgpu` minimalist macOS iPhone Mirroring GPU renderer.
//!
//! Automatic GPU backend fallback (`Metal` -> `DX12` -> `Vulkan` -> `GL` -> software fallback).
//! Renders sleek dark rounded-bezel phone/desktop frames, live hardware/software-decoded
//! video textures, crisp colored status indicator dots, and subtle frosted top overlay pills
//! with zero external font-shaping dependencies.

use crate::client::TileSnapshot;
use crate::layout::{Rect, TileLayout};
use bytemuck::{Pod, Zeroable};
use mgo_core::ControlOwner;
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;
use winit::window::Window;

const MAX_QUADS: usize = 128;
const UNIFORM_STRIDE: usize = 256;

const QUAD_WGSL: &str = r#"
struct QuadUniform {
    rect: vec4<f32>,         // x, y, w, h in logical px
    viewport: vec4<f32>,     // vw, vh, radius, border_width
    fill_color: vec4<f32>,   // rgba
    border_color: vec4<f32>, // rgba
    params: vec4<f32>,       // mode (0=bezel, 1=textured, 2=backdrop), pad, opacity, unused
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

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let mode = u.params.x;
    if (mode > 1.5) {
        // Minimalist deep midnight-slate ambient backdrop
        let base = vec3<f32>(0.024, 0.035, 0.067);
        let d1 = length(in.uv - vec2<f32>(0.18, 0.14));
        let d2 = length(in.uv - vec2<f32>(0.82, 0.86));
        let g1 = exp(-d1 * d1 * 6.0) * vec3<f32>(0.025, 0.085, 0.135);
        let g2 = exp(-d2 * d2 * 6.0) * vec3<f32>(0.015, 0.085, 0.055);
        return vec4<f32>(base + g1 + g2, 1.0);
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

    if (mode > 0.5) {
        let texel = textureSample(t_diffuse, s_diffuse, in.uv);
        let border_w = u.viewport.w;
        if (border_w > 0.0) {
            let b_alpha = smoothstep(-border_w - 0.75, -border_w + 0.75, dist);
            let col = mix(texel.rgb, u.border_color.rgb, b_alpha * u.border_color.a);
            return vec4<f32>(col, texel.a * aa * u.params.z);
        }
        return vec4<f32>(texel.rgb, texel.a * aa * u.params.z);
    }

    // Rounded bezel with crisp anti-aliased status rim
    let border_w = max(u.viewport.w, 1.0);
    let border_mix = smoothstep(-border_w - 0.75, -border_w + 0.5, dist);
    let rgb = mix(u.fill_color.rgb, u.border_color.rgb, border_mix * u.border_color.a);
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
}

struct GpuTextureEntry {
    width: u32,
    height: u32,
    generation: u64,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct CachedPill {
    key: String,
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
    tile_pills: HashMap<String, CachedPill>,
    hud_pill: Option<CachedPill>,
    empty_pill: Option<CachedPill>,
    adapter_name: String,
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
        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            caps.present_modes[0]
        };

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            alpha_mode: caps.alpha_modes[0],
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

        let (_dummy_tex, dummy_tex_bg) = create_rgba_texture(
            &device,
            &queue,
            &tex_bgl,
            &sampler,
            1,
            1,
            &[12, 16, 26, 255],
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
            tile_pills: HashMap::new(),
            hud_pill: None,
            empty_pill: None,
            adapter_name,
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

    pub fn render(
        &mut self,
        logical_w: f32,
        logical_h: f32,
        tiles: &[TileSnapshot],
        layouts: &[TileLayout],
        focused_device: Option<&str>,
        daemon_connected: bool,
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

        // Prune removed devices from GPU texture caches.
        let active_ids: std::collections::HashSet<&str> =
            tiles.iter().map(|t| t.descriptor.id.as_str()).collect();
        self.tile_textures
            .retain(|k, _| active_ids.contains(k.as_str()));
        self.tile_pills
            .retain(|k, _| active_ids.contains(k.as_str()));

        // Refresh cached top overlay pill textures when state changes.
        for (tile, layout) in tiles.iter().zip(layouts.iter()) {
            let (status_tag, dot_rgba) = status_badge(&tile.owner, tile.reconnecting);
            let short_name = truncate_ascii(&tile.descriptor.name, 16);
            let mock_tag = if tile.descriptor.is_mock { " MOCK" } else { "" };
            let label = format!("{short_name}  {status_tag} F{}{mock_tag}", tile.fence_epoch);
            let pw = (layout.pill_rect.w.round() as u32 * 2).clamp(120, 520);
            let ph = (layout.pill_rect.h.round() as u32 * 2).clamp(32, 64);
            let key = format!("{label}|{dot_rgba:?}|{pw}x{ph}");
            let needs_update = self
                .tile_pills
                .get(&tile.descriptor.id)
                .is_none_or(|p| p.key != key);
            if needs_update {
                let rgba = rasterize_pill_rgba(pw, ph, dot_rgba, &label);
                let (_texture, bind_group) = create_rgba_texture(
                    &self.device,
                    &self.queue,
                    &self.tex_bgl,
                    &self.sampler,
                    pw,
                    ph,
                    &rgba,
                );
                self.tile_pills
                    .insert(tile.descriptor.id.clone(), CachedPill { key, bind_group });
            }
        }

        // Refresh window HUD strip pill.
        let hud_text = format!(
            "MGO V2 | {} DEV | CMD+T TAKEOVER | CMD+R RELEASE | CMD+H HOME | ESC BACK",
            tiles.len()
        );
        let hud_dot = if daemon_connected {
            [16, 185, 129, 255]
        } else {
            [245, 158, 11, 255]
        };
        let hud_w = 560u32;
        let hud_h = 36u32;
        let hud_key = format!("{hud_text}|{hud_dot:?}");
        if self.hud_pill.as_ref().is_none_or(|p| p.key != hud_key) {
            let rgba = rasterize_pill_rgba(hud_w, hud_h, hud_dot, &hud_text);
            let (_texture, bind_group) = create_rgba_texture(
                &self.device,
                &self.queue,
                &self.tex_bgl,
                &self.sampler,
                hud_w,
                hud_h,
                &rgba,
            );
            self.hud_pill = Some(CachedPill {
                key: hud_key,
                bind_group,
            });
        }

        if tiles.is_empty() {
            let empty_text = if daemon_connected {
                "WAITING FOR CONNECTED DEVICES..."
            } else {
                "CONNECTING TO MGO-DAEMON..."
            };
            if self.empty_pill.as_ref().is_none_or(|p| p.key != empty_text) {
                let rgba = rasterize_pill_rgba(440, 48, hud_dot, empty_text);
                let (_texture, bind_group) = create_rgba_texture(
                    &self.device,
                    &self.queue,
                    &self.tex_bgl,
                    &self.sampler,
                    440,
                    48,
                    &rgba,
                );
                self.empty_pill = Some(CachedPill {
                    key: empty_text.to_string(),
                    bind_group,
                });
            }
        }

        // Build quad draw list for this frame.
        enum TexKind {
            Dummy,
            Tile(String),
            TilePill(String),
            Hud,
            Empty,
        }
        let mut draws: Vec<(QuadUniform, TexKind)> = Vec::with_capacity(tiles.len() * 3 + 3);

        // 1. Ambient dark backdrop
        draws.push((
            QuadUniform {
                rect: [0.0, 0.0, logical_w, logical_h],
                viewport: [logical_w, logical_h, 0.0, 0.0],
                fill_color: [0.0, 0.0, 0.0, 1.0],
                border_color: [0.0, 0.0, 0.0, 0.0],
                params: [2.0, 0.0, 1.0, 0.0],
            },
            TexKind::Dummy,
        ));

        // 2. Phone / Desktop floating rounded bezels + video screens + top overlay pills
        for (tile, layout) in tiles.iter().zip(layouts.iter()) {
            let is_focused = focused_device == Some(tile.descriptor.id.as_str());
            let rim = bezel_rim_color(&tile.owner, tile.reconnecting, is_focused);

            // Outer bezel frame
            draws.push((
                QuadUniform {
                    rect: rect_arr(layout.bezel_rect),
                    viewport: [
                        logical_w,
                        logical_h,
                        layout.bezel_radius,
                        if is_focused { 2.0 } else { 1.3 },
                    ],
                    fill_color: [0.051, 0.067, 0.102, 0.98],
                    border_color: rim,
                    params: [0.0, 0.0, 1.0, 0.0],
                },
                TexKind::Dummy,
            ));

            // Inner live video screen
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
                },
                screen_tex,
            ));

            // Subtle thin top overlay pill inside the tile
            if self.tile_pills.contains_key(&tile.descriptor.id) {
                draws.push((
                    QuadUniform {
                        rect: rect_arr(layout.pill_rect),
                        viewport: [logical_w, logical_h, layout.pill_rect.h * 0.5, 1.0],
                        fill_color: [0.04, 0.06, 0.11, 0.84],
                        border_color: [1.0, 1.0, 1.0, 0.16],
                        params: [1.0, 0.0, 0.94, 0.0],
                    },
                    TexKind::TilePill(tile.descriptor.id.clone()),
                ));
            }
        }

        // 3. Minimalist top-right window HUD pill
        if self.hud_pill.is_some() {
            let hw = (logical_w - 28.0).min(470.0);
            let hh = 24.0;
            draws.push((
                QuadUniform {
                    rect: [logical_w - hw - 14.0, 10.0, hw, hh],
                    viewport: [logical_w, logical_h, hh * 0.5, 1.0],
                    fill_color: [0.05, 0.08, 0.14, 0.8],
                    border_color: [0.58, 0.64, 0.72, 0.2],
                    params: [1.0, 0.0, 0.92, 0.0],
                },
                TexKind::Hud,
            ));
        }

        // 4. Centered empty-state pill when 0 devices connected
        if tiles.is_empty() && self.empty_pill.is_some() {
            let ew = 320.0;
            let eh = 34.0;
            draws.push((
                QuadUniform {
                    rect: [(logical_w - ew) * 0.5, (logical_h - eh) * 0.5, ew, eh],
                    viewport: [logical_w, logical_h, eh * 0.5, 1.0],
                    fill_color: [0.05, 0.08, 0.14, 0.85],
                    border_color: [0.58, 0.64, 0.72, 0.22],
                    params: [1.0, 0.0, 0.95, 0.0],
                },
                TexKind::Empty,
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
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.024,
                            g: 0.035,
                            b: 0.067,
                            a: 1.0,
                        }),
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
                    TexKind::TilePill(id) => self
                        .tile_pills
                        .get(id)
                        .map(|p| &p.bind_group)
                        .unwrap_or(&self.dummy_tex_bg),
                    TexKind::Hud => self
                        .hud_pill
                        .as_ref()
                        .map(|p| &p.bind_group)
                        .unwrap_or(&self.dummy_tex_bg),
                    TexKind::Empty => self
                        .empty_pill
                        .as_ref()
                        .map(|p| &p.bind_group)
                        .unwrap_or(&self.dummy_tex_bg),
                };
                pass.set_bind_group(1, bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        self.queue.submit(Some(encoder.finish()));
        output.present();
        let _ = &self.tile_pills;
        let _ = &self.hud_pill;
        let _ = &self.empty_pill;
        Ok(())
    }
}

fn rect_arr(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.w, r.h]
}

fn status_badge(owner: &ControlOwner, reconnecting: bool) -> (&'static str, [u8; 4]) {
    if reconnecting {
        return ("RECONNECT", [245, 158, 11, 255]);
    }
    match owner {
        ControlOwner::Idle => ("IDLE", [100, 116, 139, 255]),
        ControlOwner::Ai { .. } => ("AI", [56, 189, 248, 255]),
        ControlOwner::Human { .. } => ("HUMAN", [16, 185, 129, 255]),
    }
}

fn bezel_rim_color(owner: &ControlOwner, reconnecting: bool, focused: bool) -> [f32; 4] {
    let alpha = if focused { 0.92 } else { 0.55 };
    if reconnecting {
        return [0.96, 0.62, 0.04, alpha];
    }
    match owner {
        ControlOwner::Idle => [0.85, 0.90, 0.98, if focused { 0.36 } else { 0.14 }],
        ControlOwner::Ai { .. } => [0.22, 0.74, 0.97, alpha],
        ControlOwner::Human { .. } => [0.06, 0.73, 0.51, alpha],
    }
}

fn truncate_ascii(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() >= max_chars {
            break;
        }
        if ch.is_ascii() {
            out.push(ch.to_ascii_uppercase());
        }
    }
    if out.is_empty() {
        "DEVICE".to_string()
    } else {
        out
    }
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

/// Rasterizes a frosted translucent pill containing a crisp colored status dot + 5x7 ASCII text.
fn rasterize_pill_rgba(w: u32, h: u32, dot_rgba: [u8; 4], text: &str) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 10;
        px[1] = 15;
        px[2] = 28;
        px[3] = 220;
    }

    // Draw crisp anti-aliased status dot on the left.
    let dot_r = ((h as f32) * 0.19).clamp(3.0, 7.0);
    let dot_cx = dot_r + 12.0;
    let dot_cy = h as f32 * 0.5;
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 + 0.5 - dot_cx;
            let dy = y as f32 + 0.5 - dot_cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= dot_r + 1.2 {
                let cov = (dot_r + 0.7 - dist).clamp(0.0, 1.0);
                let idx = (y * w + x) * 4;
                for c in 0..3 {
                    let bg = buf[idx + c] as f32;
                    let fg = dot_rgba[c] as f32;
                    buf[idx + c] = (bg + (fg - bg) * cov).round() as u8;
                }
                buf[idx + 3] = 255;
            }
        }
    }

    // Draw 2x scaled crisp 5x7 ASCII glyphs.
    let scale = if h >= 36 { 2usize } else { 1usize };
    let glyph_step = 6 * scale;
    let mut cursor_x = (dot_cx + dot_r + 10.0) as usize;
    let origin_y = h.saturating_sub(7 * scale) / 2;

    for ch in text.chars() {
        if cursor_x + 5 * scale >= w.saturating_sub(8) {
            break;
        }
        let rows = glyph_5x7(ch.to_ascii_uppercase());
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits & (1 << (4 - rx))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cursor_x + rx * scale + sx;
                            let py = origin_y + ry * scale + sy;
                            if px < w && py < h {
                                let idx = (py * w + px) * 4;
                                buf[idx] = 226;
                                buf[idx + 1] = 232;
                                buf[idx + 2] = 240;
                                buf[idx + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
        cursor_x += glyph_step;
    }

    buf
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        _ => [0x00; 7],
    }
}
