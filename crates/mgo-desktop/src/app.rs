//! Native `winit` desktop window & input event loop.
//!
//! Renders a tight Apple macOS iPhone Mirroring-style floating window that dynamically
//! fits connected phones edge-to-edge, reveals a minimal vector hover pill ONLY when
//! hovering the top bezel, forwards HiDPI-accurate 0ms human preemption pointer/drag/key
//! events over each device's WebSocket, supports `Cmd/Ctrl+T` (Take Over), `Cmd/Ctrl+R`
//! (Release), `Cmd/Ctrl+H` (Home), `Escape` (Back), `Tab` (cycle focus), and cleanly
//! tears down daemon sessions on window exit.

use crate::client::{DaemonClientHandle, TileSnapshot};
use crate::layout::{
    TileLayout, TileSpec, compute_grid_layout, compute_ideal_window_size, hit_test_physical,
    map_logical_to_device, physical_to_logical,
};
use crate::renderer::GpuRenderer;
use mgo_core::{ControlOwner, HumanInputEvent};
use std::sync::Arc;
use tokio::time::Duration;
use tracing::{error, info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, Modifiers, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;
use winit::window::{Window, WindowAttributes, WindowId};

#[derive(Debug, Clone, Copy)]
pub enum UserWakeEvent {
    Redraw,
}

pub struct DesktopAppConfig {
    pub daemon_url: String,
    pub window_title: String,
    pub poll_interval_ms: u64,
    pub include_local_desktop: bool,
}

fn should_skip_redraw(width: u32, height: u32) -> bool {
    width == 0 || height == 0
}

pub fn run_native_window(rt: tokio::runtime::Handle, cfg: DesktopAppConfig) -> Result<(), String> {
    let event_loop = EventLoop::<UserWakeEvent>::with_user_event()
        .build()
        .map_err(|e| format!("failed to create winit event loop: {e}"))?;
    let proxy = event_loop.create_proxy();

    let wake = Arc::new(move || {
        let _ = proxy.send_event(UserWakeEvent::Redraw);
    });
    let client = DaemonClientHandle::spawn_with_options(
        &rt,
        cfg.daemon_url.clone(),
        Duration::from_millis(cfg.poll_interval_ms.max(200)),
        cfg.include_local_desktop,
        wake,
    );

    let mut app = MirrorApp {
        rt,
        client,
        title: cfg.window_title,
        window: None,
        renderer: None,
        tiles: Vec::new(),
        layouts: Vec::new(),
        focused_device: None,
        hovered_top_device: None,
        dragging_device: None,
        cursor_phys: (0.0, 0.0),
        modifiers: Modifiers::default(),
        last_window_sig: Vec::new(),
        cleaned_up: false,
    };

    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("winit event loop error: {e}"))?;

    app.ensure_cleanup();
    Ok(())
}

struct MirrorApp {
    rt: tokio::runtime::Handle,
    client: DaemonClientHandle,
    title: String,
    window: Option<Arc<Window>>,
    renderer: Option<GpuRenderer>,
    tiles: Vec<TileSnapshot>,
    layouts: Vec<TileLayout>,
    focused_device: Option<String>,
    hovered_top_device: Option<String>,
    dragging_device: Option<String>,
    cursor_phys: (f64, f64),
    modifiers: Modifiers,
    last_window_sig: Vec<(String, u32, u32)>,
    cleaned_up: bool,
}

impl MirrorApp {
    fn request_redraw_if_visible(&self) {
        if let Some(win) = &self.window {
            let sz = win.inner_size();
            if !should_skip_redraw(sz.width, sz.height) {
                win.request_redraw();
            }
        }
    }

    fn logical_viewport(&self) -> (f32, f32, f64) {
        let Some(win) = &self.window else {
            return (346.0, 720.0, 1.0);
        };
        let sf = win.scale_factor().max(0.5);
        let size = win.inner_size();
        (
            (size.width as f64 / sf) as f32,
            (size.height as f64 / sf) as f32,
            sf,
        )
    }

    fn monitor_logical_size(&self) -> (f32, f32) {
        if let Some(win) = &self.window
            && let Some(mon) = win.current_monitor().or_else(|| win.primary_monitor())
        {
            let sf = mon.scale_factor().max(0.5);
            let sz = mon.size();
            return (
                (sz.width as f64 / sf) as f32,
                (sz.height as f64 / sf) as f32,
            );
        }
        (1440.0, 900.0)
    }

    fn build_specs(tiles: &[TileSnapshot]) -> Vec<TileSpec> {
        tiles
            .iter()
            .map(|t| {
                let raw_w = t
                    .latest_frame
                    .as_ref()
                    .map(|f| f.width)
                    .filter(|&w| w > 0)
                    .unwrap_or(t.descriptor.width);
                let raw_h = t
                    .latest_frame
                    .as_ref()
                    .map(|f| f.height)
                    .filter(|&h| h > 0)
                    .unwrap_or(t.descriptor.height);
                // Fall back to modern iPhone portrait ratio until first frame / descriptor dims arrive.
                let (device_width, device_height) = if raw_w > 0 && raw_h > 0 {
                    (raw_w, raw_h)
                } else if t.is_desktop() {
                    (1440, 900)
                } else {
                    (1170, 2532)
                };
                TileSpec {
                    device_id: t.descriptor.id.clone(),
                    device_width,
                    device_height,
                    is_desktop: t.is_desktop(),
                }
            })
            .collect()
    }

    fn refresh_layout(&mut self) {
        self.tiles = self.client.snapshots();
        let specs = Self::build_specs(&self.tiles);

        // Auto-resize the floating window tightly whenever the connected device set or
        // aspect ratios change (without fighting subsequent manual user resizes).
        let sig: Vec<(String, u32, u32)> = specs
            .iter()
            .map(|s| (s.device_id.clone(), s.device_width, s.device_height))
            .collect();
        if sig != self.last_window_sig {
            self.last_window_sig = sig;
            let (mon_w, mon_h) = self.monitor_logical_size();
            let (ideal_w, ideal_h) = compute_ideal_window_size(&specs, mon_w, mon_h);
            if let Some(win) = &self.window {
                let _ = win.request_inner_size(LogicalSize::new(ideal_w as f64, ideal_h as f64));
            }
        }

        let (vw, vh, _) = self.logical_viewport();
        self.layouts = compute_grid_layout(vw, vh, &specs);

        // Keep focused_device valid or default to first tile.
        if let Some(ref cur) = self.focused_device {
            if !self.tiles.iter().any(|t| t.descriptor.id == *cur) {
                self.focused_device = self.tiles.first().map(|t| t.descriptor.id.clone());
            }
        } else if let Some(first) = self.tiles.first() {
            self.focused_device = Some(first.descriptor.id.clone());
        }

        // Clear hover if hovered device disappeared.
        if let Some(ref hov) = self.hovered_top_device
            && !self.tiles.iter().any(|t| t.descriptor.id == *hov)
        {
            self.hovered_top_device = None;
        }
    }

    fn handle_pointer_button(&mut self, state: ElementState) {
        let (_, _, sf) = self.logical_viewport();
        match state {
            ElementState::Pressed => {
                let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);

                // If hovering the top control pill and clicking inside it, handle pill actions:
                // right half -> Home; left half -> toggle Take Over / Release.
                if let Some(ref hov_id) = self.hovered_top_device.clone()
                    && let Some(tile_layout) = self.layouts.iter().find(|l| l.device_id == *hov_id)
                    && tile_layout.pill_rect.contains(lx, ly)
                {
                    self.focused_device = Some(hov_id.clone());
                    let mid_x = tile_layout.pill_rect.x + tile_layout.pill_rect.w * 0.5;
                    if lx >= mid_x {
                        let _ = self.client.send_input(
                            hov_id,
                            HumanInputEvent::KeyPress {
                                key: "Home".to_string(),
                            },
                        );
                    } else {
                        let is_human = self
                            .tiles
                            .iter()
                            .find(|t| t.descriptor.id == *hov_id)
                            .is_some_and(|t| matches!(t.owner, ControlOwner::Human { .. }));
                        if is_human {
                            self.client.release(hov_id);
                        } else {
                            self.client.takeover(hov_id, "desktop_pill_takeover");
                        }
                    }
                    self.request_redraw_if_visible();
                    return;
                }

                if let Some(hit) =
                    hit_test_physical(&self.layouts, self.cursor_phys.0, self.cursor_phys.1, sf)
                {
                    self.focused_device = Some(hit.device_id.clone());
                    if hit.in_screen {
                        self.dragging_device = Some(hit.device_id.clone());
                        let _ = self.client.send_input(
                            &hit.device_id,
                            HumanInputEvent::PointerDown {
                                x: hit.device_x,
                                y: hit.device_y,
                            },
                        );
                    } else if let Some(win) = &self.window {
                        // Dragging on the outer metallic bezel repositions the floating window cleanly.
                        let _ = win.drag_window();
                    }
                    self.request_redraw_if_visible();
                } else if let Some(win) = &self.window {
                    let _ = win.drag_window();
                }
            }
            ElementState::Released => {
                if let Some(dev_id) = self.dragging_device.take()
                    && let Some(tile) = self.layouts.iter().find(|l| l.device_id == dev_id)
                {
                    let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);
                    let (dx, dy) = map_logical_to_device(tile, lx, ly);
                    let _ = self
                        .client
                        .send_input(&dev_id, HumanInputEvent::PointerUp { x: dx, y: dy });
                }
            }
        }
    }

    fn handle_pointer_move(&mut self, phys_x: f64, phys_y: f64) {
        self.cursor_phys = (phys_x, phys_y);
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(phys_x, phys_y, sf);

        // Update top-bezel hover state (pill only shows while hovering the top ~34pt).
        let new_hover = if self.dragging_device.is_none() {
            self.layouts
                .iter()
                .find(|l| l.hover_zone.contains(lx, ly))
                .map(|l| l.device_id.clone())
        } else {
            None
        };
        if new_hover != self.hovered_top_device {
            self.hovered_top_device = new_hover;
            self.request_redraw_if_visible();
        }

        if let Some(dev_id) = &self.dragging_device
            && let Some(tile) = self.layouts.iter().find(|l| l.device_id == *dev_id)
        {
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            let _ = self
                .client
                .send_input(dev_id, HumanInputEvent::PointerMove { x: dx, y: dy });
        }
    }

    fn handle_key(&mut self, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let mods = self.modifiers.state();
        let primary_mod = mods.super_key() || mods.control_key();

        if matches!(event.logical_key, Key::Named(NamedKey::Tab)) && !self.tiles.is_empty() {
            let idx = self
                .focused_device
                .as_deref()
                .and_then(|id| self.tiles.iter().position(|t| t.descriptor.id == id))
                .map(|i| (i + 1) % self.tiles.len())
                .unwrap_or(0);
            self.focused_device = Some(self.tiles[idx].descriptor.id.clone());
            self.request_redraw_if_visible();
            return;
        }

        let Some(target) = self.focused_device.clone() else {
            return;
        };

        if primary_mod && let Key::Character(ref ch) = event.logical_key {
            match ch.to_ascii_lowercase().as_str() {
                "t" => {
                    self.client.takeover(&target, "desktop_shortcut_takeover");
                    return;
                }
                "r" => {
                    self.client.release(&target);
                    return;
                }
                "h" => {
                    let _ = self.client.send_input(
                        &target,
                        HumanInputEvent::KeyPress {
                            key: "Home".to_string(),
                        },
                    );
                    return;
                }
                _ => {}
            }
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                let _ = self.client.send_input(
                    &target,
                    HumanInputEvent::KeyPress {
                        key: "Back".to_string(),
                    },
                );
            }
            Key::Named(NamedKey::Enter) => {
                let _ = self.client.send_input(
                    &target,
                    HumanInputEvent::KeyPress {
                        key: "Enter".to_string(),
                    },
                );
            }
            Key::Named(NamedKey::Backspace) => {
                let _ = self.client.send_input(
                    &target,
                    HumanInputEvent::KeyPress {
                        key: "Backspace".to_string(),
                    },
                );
            }
            Key::Character(s) if !primary_mod => {
                let _ = self
                    .client
                    .send_input(&target, HumanInputEvent::KeyPress { key: s.to_string() });
            }
            _ => {}
        }
    }

    fn ensure_cleanup(&mut self) {
        if !self.cleaned_up {
            self.cleaned_up = true;
            let closed = self.client.shutdown_blocking(&self.rt);
            info!(closed_sessions = closed, "cleaned up mgo-desktop sessions");
        }
    }
}

impl ApplicationHandler<UserWakeEvent> for MirrorApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let (mon_w, mon_h) = event_loop
            .primary_monitor()
            .map(|m| {
                let sf = m.scale_factor().max(0.5);
                let sz = m.size();
                (
                    (sz.width as f64 / sf) as f32,
                    (sz.height as f64 / sf) as f32,
                )
            })
            .unwrap_or((1440.0, 900.0));
        let (init_w, init_h) = compute_ideal_window_size(&[], mon_w, mon_h);

        #[allow(unused_mut)]
        let mut attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(init_w as f64, init_h as f64))
            .with_min_inner_size(LogicalSize::new(240.0_f64, 420.0_f64));

        #[cfg(target_os = "macos")]
        {
            attrs = attrs
                .with_titlebar_transparent(true)
                .with_fullsize_content_view(true)
                .with_title_hidden(true);
        }

        match event_loop.create_window(attrs) {
            Ok(win) => {
                let win = Arc::new(win);
                match GpuRenderer::new(Arc::clone(&win)) {
                    Ok(renderer) => {
                        info!(adapter = %renderer.adapter_name(), "mgo-desktop window ready");
                        self.renderer = Some(renderer);
                        self.window = Some(win);
                        self.refresh_layout();
                        self.request_redraw_if_visible();
                    }
                    Err(err) => {
                        error!(error = %err, "failed to initialize GPU renderer");
                        event_loop.exit();
                    }
                }
            }
            Err(err) => {
                error!(error = %err, "failed to create window");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: UserWakeEvent) {
        self.request_redraw_if_visible();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                self.ensure_cleanup();
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                if !should_skip_redraw(new_size.width, new_size.height) {
                    if let Some(renderer) = &mut self.renderer {
                        renderer.resize(new_size.width, new_size.height);
                    }
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.request_redraw_if_visible();
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods;
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_pointer_move(position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                if self.hovered_top_device.take().is_some() {
                    self.request_redraw_if_visible();
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.handle_pointer_button(state);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_key(&event);
            }
            WindowEvent::RedrawRequested => {
                if let Some(win) = &self.window {
                    let sz = win.inner_size();
                    if should_skip_redraw(sz.width, sz.height) {
                        return;
                    }
                }
                self.refresh_layout();
                let (vw, vh, _) = self.logical_viewport();
                let connected = self.client.daemon_connected();
                let focused = self.focused_device.as_deref();
                let hovered = self.hovered_top_device.as_deref();
                if let Some(renderer) = &mut self.renderer {
                    match renderer.render(
                        vw,
                        vh,
                        &self.tiles,
                        &self.layouts,
                        focused,
                        hovered,
                        connected,
                    ) {
                        Ok(()) => {}
                        Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                            if let Some(win) = &self.window {
                                let sz = win.inner_size();
                                if !should_skip_redraw(sz.width, sz.height) {
                                    renderer.resize(sz.width, sz.height);
                                    win.request_redraw();
                                }
                            }
                        }
                        Err(err) => {
                            warn!(error = ?err, "wgpu render error");
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.ensure_cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::should_skip_redraw;

    #[test]
    fn skips_redraw_when_minimized_zero_size() {
        assert!(should_skip_redraw(0, 0));
        assert!(should_skip_redraw(0, 760));
        assert!(should_skip_redraw(1120, 0));
        assert!(!should_skip_redraw(1120, 760));
    }
}
